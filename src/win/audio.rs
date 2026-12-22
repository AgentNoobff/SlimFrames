//! Audio capture through WASAPI, in shared mode with automatic conversion to 48 kHz stereo f32.

use std::collections::VecDeque;
use std::error::Error;
use std::thread;
use std::time::{Duration, Instant};

use wasapi::{AudioCaptureClient, AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

use crate::audio::{CHANNELS, InputKind, InputShared, SAMPLE_RATE};
pub use super::sounds::sounds_suppressed;

pub const FOLLOW_DEFAULT: &str = "windows_default";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Lists active audio endpoints for `kind`, with the Windows default device placed first.
pub fn list_devices(kind: InputKind) -> Vec<AudioDeviceInfo> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    let _com = ComGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());

    let Ok(enumerator) = DeviceEnumerator::new() else {
        return Vec::new();
    };
    let dir = direction(kind);
    let default_id = enumerator.get_default_device(dir).and_then(|d| d.get_id()).ok();
    let Ok(collection) = enumerator.get_device_collection(dir) else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    for item in &collection {
        let Ok(dev) = item else { continue };
        let Ok(id) = dev.get_id() else { continue };
        let name = dev.get_friendlyname().unwrap_or_else(|_| "Audio Device".to_owned());
        let is_default = default_id.as_deref() == Some(id.as_str());
        devices.push(AudioDeviceInfo { id, name, is_default });
    }
    devices.sort_by(|a, b| b.is_default.cmp(&a.is_default).then_with(|| a.name.cmp(&b.name)));
    devices
}

fn direction(kind: InputKind) -> Direction {
    match kind {
        InputKind::System => Direction::Render,
        InputKind::Microphone => Direction::Capture,
    }
}

/// Desktop capture normally spans all outputs except SlimFrames. Pinned devices and
/// systems without process loopback use ordinary endpoint capture with cues suppressed.
pub fn capture(kind: InputKind, device_id: Option<&str>, shared: &InputShared) -> Result<(), Box<dyn Error>> {
    wasapi::initialize_mta().ok()?;
    let _com = ComGuard(true);
    if kind == InputKind::System && device_id.is_none()
        && let Ok((client, capture)) = isolated_desktop()
    {
        let result = pump(&capture, shared, None);
        let _ = client.stop_stream();
        if result.is_ok() || shared.stopped() {
            return Ok(());
        }
        // If Windows invalidates process loopback, recover on the default endpoint.
    }
    let _quiet = (kind == InputKind::System).then(super::sounds::suppress_for_endpoint);
    let device_id = device_id.filter(|id| kind != InputKind::System || *id != FOLLOW_DEFAULT);
    let follows_default = device_id.is_none();
    let mut opened = false;
    while !shared.stopped() {
        match stream(kind, device_id, shared, follows_default, &mut opened) {
            Ok(()) => {}
            Err(_) if follows_default && opened => {
                for _ in 0..20 {
                    if shared.stopped() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn isolated_desktop() -> Result<(AudioClient, AudioCaptureClient), Box<dyn Error>> {
    // false maps to PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE.
    start_capture(AudioClient::new_application_loopback_client(std::process::id(), false)?)
}

fn start_capture(mut client: AudioClient) -> Result<(AudioClient, AudioCaptureClient), Box<dyn Error>> {
    let format = WaveFormat::new(32, 32, SampleType::Float, SAMPLE_RATE as usize, CHANNELS, None);
    let mode = StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: 1_000_000 };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;
    Ok((client, capture))
}

fn stream(kind: InputKind, device_id: Option<&str>, shared: &InputShared, follows_default: bool, opened: &mut bool) -> Result<(), Box<dyn Error>> {
    let enumerator = DeviceEnumerator::new()?;
    let device = match device_id {
        Some(id) => enumerator.get_device(id)?,
        None => enumerator.get_default_device(direction(kind))?,
    };
    let device_in_use = device.get_id()?;
    let (client, capture) = start_capture(device.get_iaudioclient()?)?;
    *opened = true;
    pump(&capture, shared, follows_default.then_some((&enumerator, direction(kind), &device_in_use)))?;
    client.stop_stream()?;
    Ok(())
}

fn pump(
    capture: &AudioCaptureClient,
    shared: &InputShared,
    follow: Option<(&DeviceEnumerator, Direction, &str)>,
) -> Result<(), Box<dyn Error>> {
    let mut raw: VecDeque<u8> = VecDeque::new();
    let mut scratch: Vec<f32> = Vec::new();
    let mut checked = Instant::now();
    while !shared.stopped() {
        loop {
            let before = raw.len();
            let info = capture.read_from_device_to_deque(&mut raw)?;
            if raw.len() == before {
                break;
            }
            if info.flags.silent {
                raw.range_mut(before..).for_each(|b| *b = 0);
            }
        }
        let usable = raw.len() / 4 * 4;
        if usable > 0 {
            scratch.clear();
            let bytes = &raw.make_contiguous()[..usable];
            scratch.extend(bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])));
            raw.drain(..usable);
            shared.deliver(&scratch);
        }
        if let Some((enumerator, direction, device_in_use)) = follow
            && checked.elapsed() >= Duration::from_secs(1)
        {
            checked = Instant::now();
            if let Ok(default) = enumerator.get_default_device(direction).and_then(|d| d.get_id())
                && default != device_in_use
            {
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
#[ignore = "Needs Windows process loopback, a quiet desktop and an active playback device. Plays a cue at 1%."]
fn check_process_exclusion_live() {
    wasapi::initialize_mta().ok().unwrap();
    let _com = ComGuard(true);
    let (_desktop, excluded) = isolated_desktop().unwrap();
    let (_positive, included) = start_capture(AudioClient::new_application_loopback_client(std::process::id(), true).unwrap()).unwrap();
    let mut positive = VecDeque::new();
    let mut negative = VecDeque::new();
    let cues = crate::config::HotkeySounds { volume: 1, ..Default::default() };
    cues.play(crate::config::Sound::RecordingStarted);
    for _ in 0..42 {
        thread::sleep(Duration::from_millis(20));
        for (cap, buf) in [(&included, &mut positive), (&excluded, &mut negative)] {
            while cap.get_next_packet_size().unwrap().unwrap_or(0) > 0 {
                cap.read_from_device_to_deque(buf).unwrap();
            }
        }
    }
    fn peak(q: &mut VecDeque<u8>) -> f32 {
        q.make_contiguous().chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()).abs()).fold(0.0, f32::max)
    }
    assert!(!negative.is_empty());
    let (cue, desktop) = (peak(&mut positive), peak(&mut negative));
    assert!(cue > 0.0001, "Missing reference sound");
    assert!(desktop < cue * 0.01, "Desktop peak {desktop}, cue peak {cue}");
}
