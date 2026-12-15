//! Audio capture through WASAPI, in shared mode with automatic conversion to 48 kHz stereo f32.

use std::collections::VecDeque;
use std::error::Error;
use std::thread;
use std::time::{Duration, Instant};

use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

use crate::audio::{CHANNELS, InputKind, InputShared, SAMPLE_RATE};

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

/// Captures until stopped. When `device_id` is `None`, follows the Windows default device if
/// unplugged or changed.
pub fn capture(kind: InputKind, device_id: Option<&str>, shared: &InputShared) -> Result<(), Box<dyn Error>> {
    wasapi::initialize_mta().ok()?;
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

fn stream(kind: InputKind, device_id: Option<&str>, shared: &InputShared, follows_default: bool, opened: &mut bool) -> Result<(), Box<dyn Error>> {
    let format = WaveFormat::new(32, 32, SampleType::Float, SAMPLE_RATE as usize, CHANNELS, None);
    let enumerator = DeviceEnumerator::new()?;
    let device = match device_id {
        Some(id) => enumerator.get_device(id)?,
        None => enumerator.get_default_device(direction(kind))?,
    };
    let device_in_use = device.get_id()?;
    let mut client = device.get_iaudioclient()?;
    let mode = StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: 1_000_000 };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;
    *opened = true;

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
        if follows_default && checked.elapsed() >= Duration::from_secs(1) {
            checked = Instant::now();
            if let Ok(default) = enumerator.get_default_device(direction(kind)).and_then(|d| d.get_id())
                && default != device_in_use
            {
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    client.stop_stream()?;
    Ok(())
}
