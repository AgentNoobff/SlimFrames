//! Audio inputs and a clock-driven mixer.
//!
//! Each input runs on its own thread. The platform code (`platform::audio`) captures 48 kHz
//! stereo f32 and hands it over with `InputShared::deliver`. Loopback capture delivers nothing
//! while the system is silent, so the mixer is driven by the recording clock and pads gaps
//! with silence, keeping the audio track aligned with the video timestamps. A limiter keeps
//! the sum of the inputs from clipping.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::media::Clock;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Upper bound on buffered samples per input, so idle inputs never grow unbounded.
const MAX_BUFFERED: usize = SAMPLE_RATE as usize * CHANNELS / 2; // 500 ms
/// Latency above which the mixer drops the oldest input samples.
const MAX_LATENCY: usize = SAMPLE_RATE as usize * CHANNELS / 10; // 100 ms
/// What an input keeps buffered beyond the least it needed in the last second, against jitter.
const CUSHION: usize = SAMPLE_RATE as usize * CHANNELS / 100; // 10 ms
const HOLD: f32 = 0.05;
const RELEASE: f32 = 0.2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputKind {
    System,
    Microphone,
}

/// State shared between an input's capture thread and the mixer.
pub struct InputShared {
    gain: AtomicU32,
    stop: AtomicBool,
    buffer: Mutex<VecDeque<f32>>,
    error: Mutex<Option<String>>,
}

impl InputShared {
    fn new(gain: f32) -> Self {
        Self {
            gain: AtomicU32::new(gain.to_bits()),
            stop: AtomicBool::new(false),
            buffer: Mutex::new(VecDeque::with_capacity(MAX_BUFFERED)),
            error: Mutex::new(None),
        }
    }

    pub(crate) fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Captured interleaved stereo samples for the mixer.
    pub(crate) fn deliver(&self, samples: &[f32]) {
        let mut buf = self.buffer.lock().unwrap();
        buf.extend(samples.iter().copied());
        let excess = buf.len().saturating_sub(MAX_BUFFERED);
        buf.drain(..excess);
    }
}

pub struct Input {
    pub shared: Arc<InputShared>,
    thread: Option<JoinHandle<()>>,
}

impl Input {
    /// Starts capturing from `device_id`, or the system default device when `None`.
    pub fn start(kind: InputKind, device_id: Option<String>, gain: f32) -> Self {
        Self::start_with(kind, gain, move |shared| {
            crate::platform::audio::capture(kind, device_id.as_deref(), shared).map_err(|e| e.to_string())
        })
    }

    fn start_with(
        kind: InputKind,
        gain: f32,
        capture: impl FnOnce(&InputShared) -> Result<(), String> + Send + 'static,
    ) -> Self {
        let shared = Arc::new(InputShared::new(gain));
        let thread = thread::Builder::new()
            .name(format!("audio-{kind:?}"))
            .spawn({
                let shared = shared.clone();
                move || {
                    let result = capture(&shared);
                    if !shared.stopped() {
                        let why = result.err().unwrap_or_else(|| "the audio input stopped sending sound".to_owned());
                        *shared.error.lock().unwrap() = Some(why);
                    }
                }
            })
            .expect("spawn audio thread");
        Self { shared, thread: Some(thread) }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Mixes the given inputs into 16-bit PCM following the recording clock.
pub struct Mixer {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Mixer {
    /// Starts mixing once `ready` becomes true (after the encoder restarts `clock`),
    /// pulling each physical input once per ~21 ms tick and emitting PCM blocks for each
    /// logical track (`tracks[i]` lists indices into `inputs`).
    pub fn start(
        inputs: Vec<Arc<InputShared>>,
        tracks: Vec<Vec<usize>>,
        ready: Arc<AtomicBool>,
        clock: Arc<Clock>,
        mut sink: impl FnMut(usize, &[u8]) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new()
            .name("audio-mixer".into())
            .spawn({
                let stop = stop.clone();
                move || {
                    #[cfg(windows)]
                    let _com = ComMtaGuard::enter();
                    while !ready.load(Ordering::Acquire) {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                    inputs.iter().for_each(|i| i.buffer.lock().unwrap().clear());
                    let mut produced: u64 = 0;
                    let mut pulled = vec![Vec::new(); inputs.len()];
                    let mut mix = Vec::new();
                    let mut pcm = Vec::new();
                    let mut backlogs = vec![Backlog::default(); inputs.len()];
                    let mut limiters: Vec<Limiter> = (0..tracks.len()).map(|_| Limiter::new()).collect();
                    while !stop.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(21));
                        let due = (clock.elapsed().as_secs_f64() * SAMPLE_RATE as f64) as u64;
                        let frames = due.saturating_sub(produced) as usize;
                        if frames == 0 {
                            continue;
                        }
                        produced += frames as u64;
                        let samples = frames * CHANNELS;
                        pull_inputs(&inputs, samples, &mut pulled, &mut backlogs);
                        for (track_idx, sources) in tracks.iter().enumerate() {
                            combine_track(&pulled, sources, samples, &mut mix);
                            limiters[track_idx].process(&mut mix);
                            pcm.clear();
                            pcm.reserve(mix.len() * 2);
                            for s in &mix {
                                let sample = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                                pcm.extend_from_slice(&sample.to_le_bytes());
                            }
                            sink(track_idx, &pcm);
                        }
                    }
                }
            })
            .expect("spawn mixer thread");
        Self { stop, thread: Some(thread) }
    }
}

#[cfg(windows)]
struct ComMtaGuard(bool);

#[cfg(windows)]
impl ComMtaGuard {
    fn enter() -> Self {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

#[cfg(windows)]
impl Drop for ComMtaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Limiter {
    gain: f32,
    hold: u32,
    release: f32,
}

impl Limiter {
    fn new() -> Self {
        Self { gain: 1.0, hold: 0, release: 1.0 - (-1.0 / (RELEASE * SAMPLE_RATE as f32)).exp() }
    }

    fn process(&mut self, mix: &mut [f32]) -> bool {
        let mut over = false;
        for frame in mix.as_chunks_mut::<CHANNELS>().0 {
            let peak = frame.iter().fold(0f32, |p, s| p.max(s.abs()));
            let fit = if peak > 1.0 { 1.0 / peak } else { 1.0 };
            over |= peak > 1.0;
            if fit <= self.gain {
                if fit < 1.0 {
                    self.hold = (HOLD * SAMPLE_RATE as f32) as u32;
                }
                self.gain = fit;
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.gain += (fit - self.gain) * self.release;
            }
            if self.gain < 1.0 {
                frame.iter_mut().for_each(|s| *s *= self.gain);
            }
        }
        over
    }
}

#[derive(Clone)]
struct Backlog {
    least: usize,
    mixed: usize,
}

impl Default for Backlog {
    fn default() -> Self {
        Self { least: usize::MAX, mixed: 0 }
    }
}

fn pull_inputs(
    inputs: &[Arc<InputShared>],
    samples: usize,
    pulled: &mut [Vec<f32>],
    backlogs: &mut [Backlog],
) {
    for ((input, out), backlog) in inputs.iter().zip(pulled.iter_mut()).zip(backlogs.iter_mut()) {
        out.clear();
        let gain = input.gain();
        let mut buf = input.buffer.lock().unwrap();
        let excess = buf.len().saturating_sub(samples + MAX_LATENCY);
        buf.drain(..excess);
        let take = buf.len().min(samples);
        out.extend(buf.drain(..take).map(|s| s * gain));
        out.resize(samples, 0.0);
        backlog.least = backlog.least.min(buf.len());
        backlog.mixed += samples;
        if backlog.mixed >= SAMPLE_RATE as usize * CHANNELS {
            let extra = backlog.least.saturating_sub(CUSHION);
            buf.drain(..extra - extra % CHANNELS);
            *backlog = Backlog::default();
        }
    }
}

fn combine_track(pulled: &[Vec<f32>], sources: &[usize], samples: usize, out: &mut Vec<f32>) {
    out.clear();
    let Some((&first, rest)) = sources.split_first() else {
        out.resize(samples, 0.0);
        return;
    };
    out.extend_from_slice(&pulled[first][..samples]);
    for &src in rest {
        for (o, &s) in out.iter_mut().zip(&pulled[src][..samples]) {
            *o += s;
        }
    }
}

#[cfg(test)]
fn mix_block(inputs: &[Arc<InputShared>], samples: usize, out: &mut Vec<f32>, backlogs: &mut [Backlog]) {
    let mut pulled = vec![Vec::new(); inputs.len()];
    pull_inputs(inputs, samples, &mut pulled, backlogs);
    let sources: Vec<usize> = (0..inputs.len()).collect();
    combine_track(&pulled, &sources, samples, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input_with(samples: &[f32], gain: f32) -> Arc<InputShared> {
        let input = InputShared::new(gain);
        input.buffer.lock().unwrap().extend(samples);
        Arc::new(input)
    }

    #[test]
    fn an_unexpected_clean_audio_exit_is_reported() {
        let mut input = Input::start_with(InputKind::Microphone, 1.0, |_| Ok(()));
        input.thread.take().unwrap().join().unwrap();
        assert!(input.shared.error().is_some());
    }

    #[test]
    fn stopping_an_audio_input_does_not_report_a_failure() {
        for fails in [false, true] {
            let input = Input::start_with(InputKind::Microphone, 1.0, move |shared| {
                while !shared.stopped() {
                    thread::sleep(Duration::from_millis(1));
                }
                if fails { Err("device closed".into()) } else { Ok(()) }
            });
            let shared = input.shared.clone();
            drop(input);
            assert!(shared.error().is_none());
        }
    }

    #[test]
    fn a_sleep_of_the_computer_is_not_mixed_as_one_block() {
        let clock = Arc::new(Clock::new());
        let blocks = Arc::new(Mutex::new(Vec::new()));
        let mixer = Mixer::start(
            vec![input_with(&[], 1.0)],
            vec![vec![0]],
            Arc::new(AtomicBool::new(true)),
            clock.clone(),
            {
                let blocks = blocks.clone();
                move |_, pcm| blocks.lock().unwrap().push(pcm.len())
            },
        );
        thread::sleep(Duration::from_millis(50));
        clock.move_on(Duration::from_secs(600));
        thread::sleep(Duration::from_millis(100));
        drop(mixer);
        let largest = blocks.lock().unwrap().iter().copied().max().unwrap();
        assert!(largest <= SAMPLE_RATE as usize * CHANNELS * 2, "a block of {largest} bytes");
    }

    #[test]
    fn mixes_with_gain_and_pads_silence() {
        let a = input_with(&[0.5, 0.5], 1.0);
        let b = input_with(&[0.2, 0.2, 0.2, 0.2], 0.5);
        let mut out = Vec::new();
        mix_block(&[a.clone(), b], 4, &mut out, &mut [Backlog::default(), Backlog::default()]);
        assert_eq!(out, vec![0.6, 0.6, 0.1, 0.1]);
        assert!(a.buffer.lock().unwrap().is_empty());
    }

    fn sine(amplitude: f32, seconds: f32) -> Vec<f32> {
        let frames = (SAMPLE_RATE as f32 * seconds) as usize;
        (0..frames)
            .flat_map(|i| [amplitude * (i as f32 * 50.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin(); 2])
            .collect()
    }

    #[test]
    fn inputs_adding_up_past_full_scale_are_limited_not_clipped() {
        let samples = sine(0.7, 0.5).len();
        let inputs = [input_with(&sine(0.7, 0.5), 1.0), input_with(&sine(0.7, 0.5), 1.0)];
        let mut mix = Vec::new();
        mix_block(&inputs, samples, &mut mix, &mut [Backlog::default(), Backlog::default()]);
        let limited = Limiter::new().process(&mut mix);
        assert!(mix.iter().all(|s| s.abs() <= 1.0));
        assert!(limited);
    }

    #[test]
    fn a_mix_within_full_scale_is_untouched() {
        let mut mix = [sine(0.6, 0.1), sine(-0.4, 0.1)].concat();
        let before = mix.clone();
        assert!(!Limiter::new().process(&mut mix));
        assert_eq!(mix, before);
    }

    #[test]
    fn a_stall_does_not_leave_the_input_late_for_good() {
        let input = input_with(&[], 1.0);
        let (mut out, mut backlog) = (Vec::new(), [Backlog::default()]);
        let block = SAMPLE_RATE as usize * CHANNELS / 100;
        let deliver = |blocks: usize| input.buffer.lock().unwrap().extend(vec![0.5f32; block * blocks]);
        for tick in 0..300 {
            match tick {
                100..105 => {}
                105 => deliver(6),
                _ => deliver(1),
            }
            mix_block(std::slice::from_ref(&input), block, &mut out, &mut backlog);
        }
        assert!(input.buffer.lock().unwrap().len() <= CUSHION);
    }

    #[test]
    fn multi_track_pull_shares_inputs_without_draining_other_tracks() {
        let sys = input_with(&[0.5, 0.5, 0.5, 0.5], 1.0);
        let mic = input_with(&[0.2, 0.2], 0.5);
        let inputs = [sys, mic];
        let mut pulled = vec![Vec::new(); 2];
        let mut backlogs = [Backlog::default(), Backlog::default()];
        pull_inputs(&inputs, 4, &mut pulled, &mut backlogs);

        let mut mixed = Vec::new();
        let mut isolated_sys = Vec::new();
        let mut isolated_mic = Vec::new();
        combine_track(&pulled, &[0, 1], 4, &mut mixed);
        combine_track(&pulled, &[0], 4, &mut isolated_sys);
        combine_track(&pulled, &[1], 4, &mut isolated_mic);

        assert_eq!(mixed, vec![0.6, 0.6, 0.5, 0.5]);
        assert_eq!(isolated_sys, vec![0.5, 0.5, 0.5, 0.5]);
        assert_eq!(isolated_mic, vec![0.1, 0.1, 0.0, 0.0]);
    }

    #[test]
    fn drops_oldest_samples_beyond_latency_bound() {
        let data: Vec<f32> = (0..(MAX_LATENCY + 10)).map(|i| i as f32).collect();
        let a = input_with(&data, 1.0);
        let mut out = Vec::new();
        mix_block(std::slice::from_ref(&a), 4, &mut out, &mut [Backlog::default()]);
        assert_eq!(out[0], 6.0);
        assert_eq!(a.buffer.lock().unwrap().len(), MAX_LATENCY);
    }
}
