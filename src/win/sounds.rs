//! Short, independent hotkey sounds. Only custom files need a decoder.

use std::path::Path;
use std::sync::{RwLock, RwLockWriteGuard};
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{HSTRING, PCWSTR, Result};

use crate::config::{HotkeySounds, Sound};

// All built-ins are PCM16 WAV with a standard 44-byte header.
const HEADER: usize = 44;

// An endpoint loopback cannot filter individual processes. Serialize its lifetime
// against actual playback, including a preview begun just before capture starts.
static PLAYBACK: RwLock<()> = RwLock::new(());

pub(super) fn suppress_for_endpoint() -> RwLockWriteGuard<'static, ()> {
    if let Ok(guard) = PLAYBACK.try_write() {
        return guard;
    }
    // Interrupt any previous sound before opening an unfiltered capture device.
    let _ = unsafe { PlaySoundW(PCWSTR::null(), None, SND_SYNC) };
    PLAYBACK.write().unwrap_or_else(|e| e.into_inner())
}

pub fn sounds_suppressed() -> bool {
    PLAYBACK.try_read().is_err()
}

fn builtin(sound: Sound) -> &'static [u8] {
    match sound {
        Sound::ReplaySaved => include_bytes!("../../assets/sounds/replay-saved.wav"),
        Sound::RecordingStarted => include_bytes!("../../assets/sounds/recording-started.wav"),
        Sound::RecordingStopped => include_bytes!("../../assets/sounds/recording-stopped.wav"),
        Sound::BufferStarted => include_bytes!("../../assets/sounds/buffer-started.wav"),
        Sound::BufferStopped => include_bytes!("../../assets/sounds/buffer-stopped.wav"),
    }
}

impl HotkeySounds {
    pub fn play(&self, sound: Sound) {
        self.play_inner(sound, false);
    }

    pub fn preview(&self, sound: Sound) {
        self.play_inner(sound, true);
    }

    fn play_inner(&self, sound: Sound, preview: bool) {
        static LATEST: AtomicU64 = AtomicU64::new(0);
        let volume = self.volume.min(100);
        if volume == 0 {
            return;
        }
        if sounds_suppressed() {
            if preview {
                super::sys::flash("Sound previews are muted during device capture", false);
            }
            return;
        }
        let path = self.custom.get(&sound).cloned();
        let request = LATEST.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = std::thread::Builder::new().name("hotkey-sound".into()).spawn(move || {
            let mut wav = match path {
                Some(path) => match decode(&path) {
                    Ok(wav) => wav,
                    Err(_) => {
                        if preview {
                            super::sys::flash("Can't play this file. Using the built-in sound.", false);
                        }
                        builtin(sound).to_vec()
                    }
                },
                None => builtin(sound).to_vec(),
            };
            // Scale our samples only, leaving the Windows mixer and capture gain alone.
            for sample in wav[HEADER..].chunks_exact_mut(2) {
                let value = i16::from_le_bytes([sample[0], sample[1]]);
                sample.copy_from_slice(&((i32::from(value) * i32::from(volume) / 100) as i16).to_le_bytes());
            }
            // A slow file must not override a newer notification. Synchronous playback
            // on this worker keeps the backing bytes alive without blocking capture.
            if let Ok(_playing) = PLAYBACK.try_read()
                && LATEST.load(Ordering::Relaxed) == request
            {
                let _ = unsafe { PlaySoundW(PCWSTR(wav.as_ptr().cast()), None, SND_MEMORY | SND_SYNC | SND_NODEFAULT) };
            }
        });
    }
}

fn decode(path: &Path) -> Result<Vec<u8>> {
    if !path.is_file() {
        return Err(E_INVALIDARG.into());
    }
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let result = read_audio(path);
    unsafe { CoUninitialize() };
    result
}

fn read_audio(path: &Path) -> Result<Vec<u8>> {
    let _media = super::mf::Media::start()?;
    let audio = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    unsafe {
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(audio, true)?;
        let pcm = MFCreateMediaType()?;
        pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        pcm.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        reader.SetCurrentMediaType(audio, None, &pcm)?;
        let format = reader.GetCurrentMediaType(audio)?;
        let rate = format.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
        let channels = format.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?;
        if !(1..=2).contains(&channels) || !(8000..=192000).contains(&rate) || format.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)? != 16 {
            return Err(E_INVALIDARG.into());
        }

        // Bound memory and duration even if the user picks a full recording.
        let frame = channels * 2;
        let bytes_per_sec = rate * frame;
        let limit = HEADER + 5 * bytes_per_sec as usize;
        let mut wav = vec![0; HEADER];
        while wav.len() < limit {
            let mut flags = 0;
            let mut sample = None;
            reader.ReadSample(audio, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) as u32 != 0 {
                return Err(E_INVALIDARG.into());
            }
            if let Some(sample) = sample {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut data = std::ptr::null_mut();
                let mut len = 0;
                buffer.Lock(&mut data, None, Some(&mut len))?;
                if len > 0 {
                    let count = (len as usize).min(limit - wav.len());
                    wav.extend_from_slice(std::slice::from_raw_parts(data, count));
                }
                buffer.Unlock()?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        let size = (wav.len() - HEADER) as u32;
        if size == 0 || !size.is_multiple_of(frame) {
            return Err(E_INVALIDARG.into());
        }
        wav[..4].copy_from_slice(b"RIFF");
        wav[4..8].copy_from_slice(&(size + 36).to_le_bytes());
        wav[8..16].copy_from_slice(b"WAVEfmt ");
        wav[16..20].copy_from_slice(&16u32.to_le_bytes());
        wav[20..22].copy_from_slice(&1u16.to_le_bytes());
        wav[22..24].copy_from_slice(&(channels as u16).to_le_bytes());
        wav[24..28].copy_from_slice(&rate.to_le_bytes());
        wav[28..32].copy_from_slice(&bytes_per_sec.to_le_bytes());
        wav[32..34].copy_from_slice(&(frame as u16).to_le_bytes());
        wav[34..36].copy_from_slice(&16u16.to_le_bytes());
        wav[36..40].copy_from_slice(b"data");
        wav[40..44].copy_from_slice(&size.to_le_bytes());
        Ok(wav)
    }
}

#[test]
fn builtin_sounds_have_pcm16_headers() {
    for sound in [Sound::ReplaySaved, Sound::RecordingStarted, Sound::RecordingStopped, Sound::BufferStarted, Sound::BufferStopped] {
        let wav = builtin(sound);
        assert_eq!(&wav[20..22], &1u16.to_le_bytes());
        assert_eq!(&wav[34..36], &16u16.to_le_bytes());
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(&wav[40..44], &((wav.len() - HEADER) as u32).to_le_bytes());
    }
}
