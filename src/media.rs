//! Shared encoder state including the recording clock, encoded packets, and output routing
//! (recording file and replay buffer). Platform code supplies the `Muxer` that writes MP4 files.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Packet times are in 100 ns units, like Media Foundation's.
pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// One encoded video frame or block of audio.
#[derive(Clone, Debug)]
pub struct Packet {
    /// Shared, so the replay buffer is copied without copying what was encoded.
    pub data: Arc<[u8]>,
    /// 100 ns units since the recording clock started.
    pub time: i64,
    pub duration: i64,
    /// True for a video keyframe (where playback can start) and always true for audio.
    pub key: bool,
}

/// Identifies which stream inside an MP4 container a packet belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stream {
    Video,
    Audio(usize),
}

/// Writes already encoded packets into an MP4 file.
pub trait Muxer: Sized + Send {
    /// How an encoded stream is described to the muxer (codec, size, codec data...).
    type Format: Clone + Send;

    /// Creates the file, shifting packet times so it starts at `start` (a video keyframe).
    fn create(path: &Path, video: &Self::Format, audio: &[Self::Format], start: i64) -> Result<Self, String>;
    /// Creates a file for a complete in-RAM replay clip (can skip crash-safety fragmentation).
    fn create_replay(path: &Path, video: &Self::Format, audio: &[Self::Format], start: i64) -> Result<Self, String> {
        Self::create(path, video, audio, start)
    }
    /// Writes a packet, skipping audio from before the file's start.
    fn write(&self, stream: Stream, packet: &Packet) -> Result<(), String>;
    fn finish(self) -> Result<(), String>;
    fn finish_replay(self) -> Result<(), String> {
        self.finish()
    }
}

/// The encoding clock used for video and audio timestamps. It never pauses, because pausing a
/// recording only subtracts the paused span from the file (`Outputs::set_file_paused`) while the
/// replay buffer keeps running.
pub struct Clock(Mutex<ClockState>);

struct ClockState {
    start: Instant,
    /// The time last read, and the time the computer slept since the start.
    last: Duration,
    asleep: Duration,
    /// Synthetic offset added by tests (`Instant` cannot step ahead directly).
    #[cfg(test)]
    ahead: Duration,
}

impl ClockState {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            last: Duration::ZERO,
            asleep: Duration::ZERO,
            #[cfg(test)]
            ahead: Duration::ZERO,
        }
    }

    fn now(&self) -> Duration {
        let now = self.start.elapsed();
        #[cfg(test)]
        let now = now + self.ahead;
        now.saturating_sub(self.asleep)
    }
}

/// Any clock jump at least this long means the computer slept and is subtracted, since the encoder
/// and mixer sample the clock every few milliseconds while awake. Windows' monotonic clock
/// includes sleep duration, and catching up all at once would pad hours of silence.
const SLEEP_GAP: Duration = Duration::from_secs(5);

impl Clock {
    pub fn new() -> Self {
        Self(Mutex::new(ClockState::new()))
    }

    pub fn restart(&self) {
        *self.0.lock().unwrap() = ClockState::new();
    }

    /// Time since the last restart, sleeps of the computer left out.
    pub fn elapsed(&self) -> Duration {
        let mut clock = self.0.lock().unwrap();
        let now = clock.now();
        if now >= clock.last + SLEEP_GAP {
            let asleep = now - clock.last;
            clock.asleep += asleep;
        } else {
            clock.last = clock.last.max(now);
        }
        clock.last
    }

    /// Moves the clock on by `by`, as time passing (or the computer sleeping) would.
    #[cfg(test)]
    pub fn move_on(&self, by: Duration) {
        self.0.lock().unwrap().ahead += by;
    }
}

/// Routes encoded packets to the recording file and replay buffer (each optional), shared with the
/// app so either can be toggled while the encoder runs.
pub struct Outputs<M: Muxer> {
    /// The recording asked for, and its file once a keyframe has arrived.
    path: Option<PathBuf>,
    file: Option<Paced<M>>,
    /// Audio not yet in the file per track (either from the last second or since recording was requested).
    pending_audio: Vec<VecDeque<Packet>>,
    replay: Option<Ring>,
    video_format: Option<M::Format>,
    audio_formats: Vec<M::Format>,
    /// The encoder should make its next frame a keyframe, for a recording to start on.
    keyframe_wanted: bool,
    /// Why the recording failed, and why the encoder did (which outlives the recording).
    error: Option<String>,
    encoder_error: Option<String>,
    /// When paused, nothing reaches the file until the first keyframe after resuming, with
    /// timestamps shifted back by the pause duration. The replay buffer keeps everything.
    paused: bool,
    resuming: bool,
    /// Time taken out of the file by pauses, where the last pause began and ended (its video), the
    /// file's first time and the end of its last video packet (encoder times).
    skipped: i64,
    paused_from: i64,
    resumed_at: i64,
    file_start: i64,
    file_end: i64,
}

impl<M: Muxer> Default for Outputs<M> {
    fn default() -> Self {
        Self {
            path: None,
            file: None,
            pending_audio: Vec::new(),
            replay: None,
            video_format: None,
            audio_formats: Vec::new(),
            keyframe_wanted: false,
            error: None,
            encoder_error: None,
            paused: false,
            resuming: false,
            skipped: 0,
            paused_from: 0,
            resumed_at: 0,
            file_start: 0,
            file_end: 0,
        }
    }
}

impl<M: Muxer> Outputs<M> {
    /// Starts recording to `path` at the next keyframe, which is asked for right away.
    pub fn start_file(&mut self, path: PathBuf) {
        (self.path, self.file, self.keyframe_wanted) = (Some(path), None, true);
        // A failed encoder makes no frame for it.
        self.error = self.encoder_error.clone();
        (self.paused, self.resuming, self.skipped, self.paused_from, self.resumed_at) = (false, false, 0, 0, 0);
    }

    /// Pauses or resumes the recording (not the replay buffer).
    pub fn set_file_paused(&mut self, paused: bool) {
        if self.path.is_none() || paused == self.paused {
            return;
        }
        self.paused = paused;
        if paused {
            // Paused again before the file resumed, so cancel the pending resume rather than
            // subtracting the first pause twice at the next keyframe.
            self.paused_from = self.file_end;
            self.resuming = false;
            self.pending_audio.iter_mut().for_each(VecDeque::clear);
        } else {
            // File resumes at the next keyframe, holding newer audio until then.
            (self.resuming, self.keyframe_wanted) = (true, true);
            self.pending_audio.iter_mut().for_each(VecDeque::clear);
        }
    }

    pub fn file_paused(&self) -> bool {
        self.paused
    }

    /// How long the file is so far, pauses left out.
    pub fn recorded(&self) -> Duration {
        let ticks = if self.file.is_some() { self.file_end - self.file_start - self.skipped } else { 0 };
        Duration::from_nanos(ticks.max(0) as u64 * 100)
    }

    /// True when the requested recording failed (file creation/write error or encoder failure).
    /// Stop the session and call finish to get the error message.
    pub fn failed(&self) -> bool {
        self.path.is_some() && self.error.is_some()
    }

    /// Stops recording and returns the pending file, which still needs to be finalized.
    pub fn take_file(&mut self) -> Option<PendingFile<M>> {
        let path = self.path.take()?;
        (self.paused, self.resuming) = (false, false);
        Some(PendingFile { path, file: self.file.take(), error: self.error.take() })
    }

    /// Keeps the last `seconds` of encoded video and audio in memory, or stops doing so.
    pub fn set_replay(&mut self, seconds: Option<u32>) {
        self.replay = seconds.map(|s| Ring::new(s as i64 * TICKS_PER_SECOND));
    }

    /// A copy of the replay buffer, to be saved.
    pub fn replay(&self) -> Result<Replay<M>, String> {
        let empty = || "the replay buffer is still empty".to_owned();
        let ring = self.replay.as_ref().filter(|r| !r.video.is_empty()).ok_or_else(empty)?;
        let video_format = self.video_format.clone().ok_or_else(empty)?;
        Ok(Replay {
            video_format,
            audio_formats: self.audio_formats.clone(),
            video: ring.video.iter().cloned().collect(),
            audio: ring.audio.iter().map(|q| q.iter().cloned().collect()).collect(),
        })
    }

    /// Set by the encoder before any audio packet.
    pub fn set_audio_formats(&mut self, formats: Vec<M::Format>) {
        if self.pending_audio.len() < formats.len() {
            self.pending_audio.resize_with(formats.len(), VecDeque::new);
        }
        self.audio_formats = formats;
    }

    pub fn take_keyframe_request(&mut self) -> bool {
        std::mem::take(&mut self.keyframe_wanted)
    }

    /// Handles a video packet from the encoder. `video_format` is queried at the first keyframe
    /// once codec parameters are known.
    pub fn video(&mut self, packet: Packet, video_format: impl FnOnce() -> Result<M::Format, String>) {
        if packet.key && self.video_format.is_none() {
            match video_format() {
                Ok(format) => self.video_format = Some(format),
                Err(e) => {
                    self.error.get_or_insert(e);
                }
            }
        }
        // A file that could not be created is not tried again at every keyframe.
        if let (Some(path), None, None, true, false, Some(video)) =
            (&self.path, &self.file, &self.error, packet.key, self.paused, &self.video_format)
        {
            match Paced::create(path, video, &self.audio_formats, packet.time) {
                Ok(file) => {
                    for (track, queue) in self.pending_audio.iter_mut().enumerate() {
                        for audio in queue.drain(..) {
                            if let Err(e) = file.write(Stream::Audio(track), &audio) {
                                self.error.get_or_insert(e);
                            }
                        }
                    }
                    (self.file, self.file_start, self.file_end, self.resuming) = (Some(file), packet.time, packet.time, false);
                }
                Err(e) => {
                    self.error.get_or_insert(e);
                }
            }
        }
        if self.resuming && packet.key && self.file.is_some() {
            // Skip the paused interval so the file continues smoothly from where it left off.
            self.skipped += packet.time - self.file_end;
            (self.resuming, self.resumed_at) = (false, packet.time);
            let pending = self.pending_audio.iter_mut().map(std::mem::take).collect::<Vec<_>>();
            for (track, queue) in pending.into_iter().enumerate() {
                for audio in queue {
                    self.write_file(Stream::Audio(track), &audio);
                }
            }
        }
        if !self.paused && !self.resuming {
            self.write_file(Stream::Video, &packet);
            self.file_end = self.file_end.max(packet.time + packet.duration);
        }
        if let Some(ring) = &mut self.replay
            && ring.push_video(packet)
        {
            self.keyframe_wanted = true;
        }
    }

    pub fn audio(&mut self, track: usize, packets: Vec<Packet>) {
        if self.pending_audio.len() <= track {
            self.pending_audio.resize_with(track + 1, VecDeque::new);
        }
        for packet in packets {
            // Audio arrives slightly after video, so audio captured before a pause is kept even if
            // delivered right after pausing.
            let paused = (self.paused || self.resuming) && packet.time >= self.paused_from;
            match &self.file {
                // Sound made while paused is not recorded.
                _ if self.paused && paused => {}
                Some(_) if !paused => self.write_file(Stream::Audio(track), &packet),
                // Held while resuming until the next keyframe starts the file again.
                Some(_) => self.pending_audio[track].push_back(packet.clone()),
                None => {
                    let queue = &mut self.pending_audio[track];
                    queue.push_back(packet.clone());
                    // Without a recording waiting for its keyframe, a second is plenty.
                    if self.path.is_none() || self.error.is_some() {
                        while queue.front().is_some_and(|p| p.time < packet.time - TICKS_PER_SECOND) {
                            queue.pop_front();
                        }
                    }
                }
            }
            if let Some(ring) = &mut self.replay {
                ring.push_audio(track, packet);
            }
        }
    }

    /// Marks the encoder as failed for this recording and any subsequent ones.
    pub fn record_error(&mut self, error: String) {
        self.error.get_or_insert_with(|| error.clone());
        self.encoder_error.get_or_insert(error);
    }

    /// Returns the encoder failure reason when the whole session needs to stop.
    pub fn encoder_error(&self) -> Option<&str> {
        self.encoder_error.as_deref()
    }

    /// Writes `packet` to the file if open, subtracting paused time and dropping late audio from
    /// the last pause so it does not overlap subsequent audio.
    fn write_file(&mut self, stream: Stream, packet: &Packet) {
        let Some(file) = &self.file else { return };
        if !matches!(stream, Stream::Video) && (self.paused_from..self.resumed_at).contains(&packet.time) {
            return;
        }
        let time = packet.time - self.skipped;
        let result = if self.skipped == 0 {
            file.write(stream, packet)
        } else {
            file.write(stream, &Packet { time, ..packet.clone() })
        };
        if let Err(e) = result {
            self.error.get_or_insert(e);
        }
    }
}

/// Holds each video packet until the next one arrives so its duration matches how long it stayed
/// on screen. When frames are dropped, fixed per-frame durations lose that elapsed time (because
/// fragmented MP4 does not store frame start times) and video drifts ahead of audio.
struct Paced<M: Muxer> {
    muxer: M,
    held: Mutex<Option<Packet>>,
}

impl<M: Muxer> Paced<M> {
    fn create(path: &Path, video: &M::Format, audio: &[M::Format], start: i64) -> Result<Self, String> {
        Ok(Self { muxer: M::create(path, video, audio, start)?, held: Mutex::new(None) })
    }

    fn write(&self, stream: Stream, packet: &Packet) -> Result<(), String> {
        if !matches!(stream, Stream::Video) {
            return self.muxer.write(stream, packet);
        }
        let Some(previous) = self.held.lock().unwrap().replace(packet.clone()) else { return Ok(()) };
        let gap = packet.time - previous.time;
        let duration = if gap > 0 { gap } else { previous.duration };
        self.muxer.write(Stream::Video, &Packet { duration, ..previous })
    }

    /// Writes the last video packet, with its own duration (unless writing has failed already),
    /// and finishes the file.
    fn finish(self, failed: bool) -> Result<(), String> {
        let last = self.held.into_inner().unwrap().filter(|_| !failed);
        let written = last.map_or(Ok(()), |last| self.muxer.write(Stream::Video, &last));
        let finished = self.muxer.finish();
        written.and(finished)
    }
}

/// A recording that was stopped, still to be written out.
pub struct PendingFile<M: Muxer> {
    path: PathBuf,
    file: Option<Paced<M>>,
    error: Option<String>,
}

impl<M: Muxer> PendingFile<M> {
    /// Finishes the file. After an error the file is finished too, so it keeps what was
    /// recorded until then, and the error says where it is.
    pub fn finish(self) -> Result<PathBuf, String> {
        let failed = self.error.is_some();
        let finished = self.file.map(|file| file.finish(failed));
        match (self.error, finished) {
            (None, Some(result)) => result.map(|()| self.path),
            (None, None) => Err("no frame was encoded".to_owned()),
            (Some(e), Some(Ok(()))) => Err(format!(
                "{e} (what was recorded until then is in '{}')",
                self.path.display()
            )),
            (Some(e), _) => Err(e),
        }
    }
}

/// The last seconds of encoded packets, starting at a video keyframe so they play on their own.
struct Ring {
    /// 100 ns units.
    length: i64,
    video: VecDeque<Packet>,
    audio: Vec<VecDeque<Packet>>,
    /// Absolute packet indices let eviction skip entire GOPs without scanning every frame.
    keyframes: VecDeque<(u64, i64)>,
    head: u64,
    /// A keyframe was asked for and has not come yet.
    asked: bool,
}

impl Ring {
    fn new(length: i64) -> Self {
        Self { length, video: VecDeque::new(), audio: Vec::new(), keyframes: VecDeque::new(), head: 0, asked: false }
    }

    /// Keeps `packet` and returns true if a keyframe should be requested. Old video is trimmed one
    /// keyframe interval at a time, so if an encoder stops emitting keyframes a fallback request is
    /// sent once the ring reaches twice its configured length.
    fn push_video(&mut self, packet: Packet) -> bool {
        if self.video.is_empty() && !packet.key {
            return false;
        }
        let oldest_needed = packet.time - self.length;
        if packet.key {
            self.asked = false;
            self.keyframes.push_back((self.head + self.video.len() as u64, packet.time));
        }
        self.video.push_back(packet);
        while let Some(&(index, _)) = self.keyframes.get(1).filter(|(_, t)| *t <= oldest_needed) {
            self.video.drain(..(index - self.head) as usize);
            self.head = index;
            self.keyframes.pop_front();
        }
        self.trim_audio();
        let too_long = self.keyframes.len() == 1
            && self.video.front().is_some_and(|first| first.time < oldest_needed - self.length);
        let ask = too_long && !self.asked;
        self.asked |= ask;
        ask
    }

    fn push_audio(&mut self, track: usize, packet: Packet) {
        if self.audio.len() <= track {
            self.audio.resize_with(track + 1, VecDeque::new);
        }
        self.audio[track].push_back(packet);
        self.trim_audio_track(track);
    }

    /// Audio from before the first video frame is of no use, nor is audio older than `length`.
    fn trim_audio(&mut self) {
        for track in 0..self.audio.len() {
            self.trim_audio_track(track);
        }
    }

    fn trim_audio_track(&mut self, track: usize) {
        let queue = &mut self.audio[track];
        let start = match (self.video.front(), queue.back()) {
            (Some(video), _) => video.time,
            (None, Some(audio)) => audio.time - self.length,
            (None, None) => return,
        };
        while queue.front().is_some_and(|p| p.time < start) {
            queue.pop_front();
        }
    }
}

/// A copy of the replay buffer.
pub struct Replay<M: Muxer> {
    video_format: M::Format,
    audio_formats: Vec<M::Format>,
    video: Vec<Packet>,
    audio: Vec<Vec<Packet>>,
}

impl<M: Muxer> Replay<M> {
    pub fn save(mut self, path: PathBuf) -> Result<PathBuf, String> {
        let start = self.video[0].time;
        // Each frame lasts until the next, as `Paced` does for a recording.
        for i in 1..self.video.len() {
            let gap = self.video[i].time - self.video[i - 1].time;
            if gap > 0 {
                self.video[i - 1].duration = gap;
            }
        }
        let file = M::create_replay(&path, &self.video_format, &self.audio_formats, start)?;
        // K-way chronological merge across video and every audio track.
        let mut video_pos = 0usize;
        let mut audio_pos = vec![0usize; self.audio.len()];
        loop {
            let mut next_video = self.video.get(video_pos).map(|p| (Stream::Video, p.time, p));
            for (track, track_packets) in self.audio.iter().enumerate() {
                if let Some(pkt) = track_packets.get(audio_pos[track]) {
                    let take_audio = match next_video {
                        None => true,
                        Some((_, best_time, _)) => pkt.time < best_time,
                    };
                    if take_audio {
                        next_video = Some((Stream::Audio(track), pkt.time, pkt));
                    }
                }
            }
            let Some((stream, _, packet)) = next_video else { break };
            match stream {
                Stream::Video => video_pos += 1,
                Stream::Audio(track) => audio_pos[track] += 1,
            }
            if let Err(e) = file.write(stream, packet) {
                // Still finished, so the file is not left half written.
                let _ = file.finish_replay();
                return Err(e);
            }
        }
        file.finish_replay()?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    fn packet(time: i64, key: bool) -> Packet {
        Packet { data: vec![0; 4].into(), time, duration: 0, key }
    }

    /// 30 fps video with a keyframe every 2 s, and audio every 1024 samples, for `seconds`.
    fn fill(ring: &mut Ring, seconds: i64) {
        let audio_step = 1024 * TICKS_PER_SECOND / 48_000;
        let mut audio = 0;
        for n in 0..seconds * 30 {
            let time = n * TICKS_PER_SECOND / 30;
            while audio <= time {
                ring.push_audio(0, packet(audio, true));
                audio += audio_step;
            }
            ring.push_video(packet(time, n % 60 == 0));
        }
    }

    /// Records the video packets written, as (time, duration).
    struct Timing(Arc<Mutex<Vec<(i64, i64)>>>);

    impl Muxer for Timing {
        type Format = Arc<Mutex<Vec<(i64, i64)>>>;

        fn create(_: &Path, video: &Self::Format, _: &[Self::Format], _: i64) -> Result<Self, String> {
            Ok(Self(video.clone()))
        }

        fn write(&self, stream: Stream, packet: &Packet) -> Result<(), String> {
            if matches!(stream, Stream::Video) {
                self.0.lock().unwrap().push((packet.time, packet.duration));
            }
            Ok(())
        }

        fn finish(self) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn a_frame_lasts_until_the_next_one_when_frames_were_skipped() {
        // At 30 fps with frames 3 and 4 dropped, frame 2 stays on screen until frame 5. Fixed 1/30 s
        // durations would drop that gap and let video run ahead of audio.
        let step = TICKS_PER_SECOND / 30;
        let frames = [0, 1, 2, 5, 6];
        let expected = vec![(0, step), (step, step), (2 * step, 3 * step), (5 * step, step), (6 * step, step)];
        let video = |outputs: &mut Outputs<Timing>, written: &Arc<Mutex<Vec<(i64, i64)>>>| {
            for n in frames {
                outputs.video(Packet { duration: step, ..packet(n * step, n == 0) }, || Ok(written.clone()));
            }
        };
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<Timing>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        video(&mut outputs, &written);
        outputs.take_file().unwrap().finish().unwrap();
        assert_eq!(*written.lock().unwrap(), expected, "recording");

        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<Timing>::default();
        outputs.set_replay(Some(20));
        video(&mut outputs, &written);
        outputs.replay().unwrap().save(PathBuf::from("replay.mp4")).unwrap();
        assert_eq!(*written.lock().unwrap(), expected, "replay");
    }

    #[test]
    fn the_clock_leaves_out_a_sleep_of_the_computer() {
        let clock = Clock::new();
        let _ = clock.elapsed();
        // Windows' clock includes sleep time and jumps forward on wake.
        clock.move_on(Duration::from_secs(600));
        assert!(clock.elapsed() < Duration::from_secs(1), "{:?}", clock.elapsed());
        // Time goes on from there.
        clock.move_on(Duration::from_millis(500));
        let after = clock.elapsed();
        assert!(after >= Duration::from_millis(500) && after < Duration::from_secs(1), "{after:?}");
    }

    #[test]
    fn replay_keeps_the_last_seconds_from_a_keyframe() {
        let mut ring = Ring::new(20 * TICKS_PER_SECOND);
        fill(&mut ring, 60);
        let (first, newest) = (&ring.video[0], ring.video.back().unwrap());
        assert!(first.key, "the replay must start on a keyframe");
        let covered = newest.time - first.time;
        assert!(covered >= 20 * TICKS_PER_SECOND, "only {covered} covered");
        assert!(covered < 22 * TICKS_PER_SECOND, "{covered} kept: more than one keyframe interval too many");
        assert!(ring.audio[0][0].time >= first.time, "audio from before the first frame was kept");
        assert!(ring.audio[0][0].time - first.time < TICKS_PER_SECOND / 40, "audio at the start is missing");
    }

    #[test]
    fn replay_shorter_than_its_length_keeps_everything() {
        let mut ring = Ring::new(20 * TICKS_PER_SECOND);
        fill(&mut ring, 5);
        assert_eq!(ring.video.len(), 150);
        assert_eq!(ring.video[0].time, 0);
    }

    #[test]
    fn replay_asks_for_a_keyframe_when_none_comes() {
        // Simulate an encoder that emits no keyframes after the first so the buffer would grow
        // without bound.
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.set_replay(Some(20));
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut asked = Vec::new();
        for n in 0..60 * 30 {
            outputs.video(packet(n * TICKS_PER_SECOND / 30, n == 0), || Ok(written.clone()));
            if outputs.take_keyframe_request() {
                asked.push(n);
            }
        }
        // Keyframe requested once the buffer reaches twice its length.
        assert_eq!(asked, [40 * 30 + 1]);
        // Once that keyframe arrives and enough time passes, the buffer shrinks back to length.
        for n in 60 * 30..81 * 30 {
            outputs.video(packet(n * TICKS_PER_SECOND / 30, n == 60 * 30), || unreachable!());
        }
        let ring = outputs.replay.as_ref().unwrap();
        assert_eq!(ring.video[0].time, 60 * TICKS_PER_SECOND);
        assert!(!outputs.take_keyframe_request());
    }

    #[test]
    fn replay_starts_at_the_first_keyframe() {
        let mut ring = Ring::new(20 * TICKS_PER_SECOND);
        ring.push_video(packet(0, false));
        ring.push_video(packet(1, false));
        assert!(ring.video.is_empty());
        ring.push_video(packet(2, true));
        assert_eq!(ring.video.len(), 1);
    }

    /// Records what would be written, as (is_video, time relative to the file's start).
    struct FakeMuxer {
        start: i64,
        written: Arc<Mutex<Vec<(bool, i64)>>>,
    }

    impl Muxer for FakeMuxer {
        type Format = Arc<Mutex<Vec<(bool, i64)>>>;

        fn create(_: &Path, video: &Self::Format, _: &[Self::Format], start: i64) -> Result<Self, String> {
            Ok(Self { start, written: video.clone() })
        }

        fn write(&self, stream: Stream, packet: &Packet) -> Result<(), String> {
            let time = packet.time - self.start;
            if time >= 0 {
                self.written.lock().unwrap().push((matches!(stream, Stream::Video), time));
            }
            Ok(())
        }

        fn finish(self) -> Result<(), String> {
            Ok(())
        }
    }

    /// What a `Broken` muxer was asked to do, and what fails.
    #[derive(Default)]
    struct Calls {
        creates: usize,
        finished: bool,
        fail_create: bool,
        fail_write: bool,
    }

    /// A muxer whose file cannot be created or written, as set in its `Calls`.
    struct Broken(Arc<Mutex<Calls>>);

    impl Muxer for Broken {
        type Format = Arc<Mutex<Calls>>;

        fn create(_: &Path, calls: &Self::Format, _: &[Self::Format], _: i64) -> Result<Self, String> {
            let mut c = calls.lock().unwrap();
            c.creates += 1;
            if c.fail_create { Err("cannot create".into()) } else { Ok(Self(calls.clone())) }
        }

        fn write(&self, _: Stream, _: &Packet) -> Result<(), String> {
            if self.0.lock().unwrap().fail_write { Err("disk full".into()) } else { Ok(()) }
        }

        fn finish(self) -> Result<(), String> {
            self.0.lock().unwrap().finished = true;
            Ok(())
        }
    }

    #[test]
    fn a_file_that_cannot_be_created_fails_the_recording_once() {
        let calls = Arc::new(Mutex::new(Calls { fail_create: true, ..Calls::default() }));
        let mut outputs = Outputs::<Broken>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.video(packet(0, true), || Ok(calls.clone()));
        assert!(outputs.failed(), "the app must hear of it while recording");
        // 10 s of packets every 0.1 s with a keyframe every second.
        for n in 1..100 {
            outputs.audio(0, vec![packet(n * TICKS_PER_SECOND / 10, true)]);
            outputs.video(packet(n * TICKS_PER_SECOND / 10, n % 10 == 0), || unreachable!());
        }
        assert_eq!(calls.lock().unwrap().creates, 1, "not tried again at every keyframe");
        assert!(outputs.pending_audio[0].len() < 20, "audio is not kept for a file that will not come");
        assert!(outputs.take_file().unwrap().finish().is_err());
    }

    #[test]
    fn a_recording_that_fails_is_still_finished() {
        let calls = Arc::new(Mutex::new(Calls::default()));
        let mut outputs = Outputs::<Broken>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.video(packet(0, true), || Ok(calls.clone()));
        assert!(!outputs.failed());
        calls.lock().unwrap().fail_write = true;
        outputs.video(packet(10, false), || unreachable!());
        assert!(outputs.failed());
        let error = outputs.take_file().unwrap().finish().unwrap_err();
        assert!(calls.lock().unwrap().finished, "the file keeps what was recorded until then");
        assert!(error.contains("disk full") && error.contains("rec.mp4"), "{error}");
    }

    #[test]
    fn audio_waiting_for_the_first_keyframe_reports_a_write_failure() {
        let calls = Arc::new(Mutex::new(Calls { fail_write: true, ..Calls::default() }));
        let mut outputs = Outputs::<Broken>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.audio(0, vec![packet(0, true)]);
        outputs.video(packet(0, true), || Ok(calls.clone()));
        // The first video packet is held until the next frame. Only the buffered audio has
        // reached the muxer, and its error must already stop the recording.
        assert!(outputs.failed(), "the buffered audio write failed without telling the app");
        // Even a transient failure must not be reported as a successful save later.
        calls.lock().unwrap().fail_write = false;
        let error = outputs.take_file().unwrap().finish().unwrap_err();
        assert!(error.contains("disk full") && error.contains("rec.mp4"), "{error}");
        assert!(calls.lock().unwrap().finished, "the partial file is still finalized");
    }

    #[test]
    fn a_replay_that_fails_to_write_is_still_finished() {
        let calls = Arc::new(Mutex::new(Calls::default()));
        let mut outputs = Outputs::<Broken>::default();
        outputs.set_replay(Some(20));
        outputs.video(packet(0, true), || Ok(calls.clone()));
        calls.lock().unwrap().fail_write = true;
        assert!(outputs.replay().unwrap().save(PathBuf::from("replay.mp4")).is_err());
        assert!(calls.lock().unwrap().finished);
    }

    #[test]
    fn a_recording_starts_at_the_next_keyframe_with_the_audio_since_then() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        // Running for the replay buffer before the recording is asked for.
        outputs.video(packet(0, true), || Ok(written.clone()));
        outputs.audio(0, vec![packet(5, true)]);
        outputs.start_file(PathBuf::from("rec.mp4"));
        assert!(outputs.take_keyframe_request(), "a new recording must ask for a keyframe");
        assert!(!outputs.take_keyframe_request(), "the request is taken once");
        outputs.audio(0, vec![packet(15, true)]);
        outputs.video(packet(10, false), || unreachable!());
        outputs.video(packet(20, true), || unreachable!());
        outputs.audio(0, vec![packet(25, true)]);
        let file = outputs.take_file().expect("a recording was started");
        assert_eq!(file.finish().unwrap(), PathBuf::from("rec.mp4"));
        // Everything before the keyframe at 20 is discarded (including audio at 5 and 15), and
        // remaining packets are written relative to it once the next frame arrives or the file ends.
        assert_eq!(*written.lock().unwrap(), vec![(false, 5), (true, 0)]);
    }

    #[test]
    fn a_recording_without_frames_is_an_error() {
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        assert!(outputs.take_file().unwrap().finish().is_err());
        assert!(outputs.take_file().is_none(), "the file is handed out once");
    }

    #[test]
    fn a_saved_replay_is_interleaved_by_time() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.set_replay(Some(20));
        assert!(outputs.replay().is_err(), "nothing to save yet");
        outputs.video(packet(100, true), || Ok(written.clone()));
        outputs.audio(0, vec![packet(90, true), packet(110, true)]);
        outputs.video(packet(120, false), || unreachable!());
        let replay = outputs.replay().unwrap();
        thread::spawn(move || replay.save(PathBuf::from("replay.mp4")).unwrap()).join().unwrap();
        assert_eq!(*written.lock().unwrap(), vec![(true, 0), (false, 10), (true, 20)]);
    }

    #[test]
    fn multi_track_replay_interleaves_all_audio_tracks_by_time() {
        struct StreamLog(Arc<Mutex<Vec<(Stream, i64)>>>);
        impl Muxer for StreamLog {
            type Format = Arc<Mutex<Vec<(Stream, i64)>>>;
            fn create(_: &Path, video: &Self::Format, _: &[Self::Format], _: i64) -> Result<Self, String> {
                Ok(Self(video.clone()))
            }
            fn write(&self, stream: Stream, packet: &Packet) -> Result<(), String> {
                if packet.time >= 100 {
                    self.0.lock().unwrap().push((stream, packet.time - 100));
                }
                Ok(())
            }
            fn finish(self) -> Result<(), String> {
                Ok(())
            }
        }

        let log = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<StreamLog>::default();
        outputs.set_replay(Some(20));
        outputs.set_audio_formats(vec![log.clone(), log.clone()]);
        outputs.video(packet(100, true), || Ok(log.clone()));
        outputs.audio(0, vec![packet(105, true), packet(115, true)]);
        outputs.audio(1, vec![packet(110, true)]);
        outputs.video(packet(120, false), || unreachable!());
        outputs.replay().unwrap().save(PathBuf::from("multi.mp4")).unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                (Stream::Video, 0),
                (Stream::Audio(0), 5),
                (Stream::Audio(1), 10),
                (Stream::Audio(0), 15),
                (Stream::Video, 20),
            ]
        );
    }

    /// 30 fps video (a keyframe every 2 s, or when asked for) and audio every 1/30 s, from `from`
    /// to `to` seconds, given to `outputs`.
    fn feed(outputs: &mut Outputs<FakeMuxer>, written: &Arc<Mutex<Vec<(bool, i64)>>>, from: i64, to: i64) {
        let step = TICKS_PER_SECOND / 30;
        for n in from * 30..to * 30 {
            outputs.audio(0, vec![Packet { duration: step, ..packet(n * step, true) }]);
            let key = n % 60 == 0 || outputs.take_keyframe_request();
            outputs.video(Packet { duration: step, ..packet(n * step, key) }, || Ok(written.clone()));
        }
    }

    #[test]
    fn audio_made_before_a_pause_and_coming_after_it_is_recorded() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        let step = TICKS_PER_SECOND / 30;
        outputs.video(Packet { duration: step, ..packet(0, true) }, || Ok(written.clone()));
        outputs.video(Packet { duration: step, ..packet(step, false) }, || unreachable!());
        outputs.set_file_paused(true);
        // Made before the video stopped, and after.
        outputs.audio(0, vec![packet(step, true), packet(2 * step, true)]);
        outputs.set_file_paused(false);
        // Late, from the pause, and then the file goes on.
        outputs.audio(0, vec![packet(3 * step, true)]);
        outputs.video(Packet { duration: step, ..packet(10 * step, true) }, || unreachable!());
        outputs.audio(0, vec![packet(5 * step, true), packet(10 * step, true)]);
        let audio: Vec<i64> = written.lock().unwrap().iter().filter(|(v, _)| !*v).map(|(_, t)| *t).collect();
        assert_eq!(audio, [step, 2 * step], "before the pause, and where the file goes on");
    }

    #[test]
    fn a_pause_is_left_out_of_the_file_but_not_out_of_the_replay_buffer() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.set_replay(Some(20));
        outputs.start_file(PathBuf::from("rec.mp4"));
        feed(&mut outputs, &written, 0, 2);
        outputs.set_file_paused(true);
        assert!(outputs.file_paused());
        feed(&mut outputs, &written, 2, 5);
        let frames = |n: i64| Duration::from_nanos((n * (TICKS_PER_SECOND / 30) * 100) as u64);
        assert_eq!(outputs.recorded(), frames(60), "the timer stops while paused");
        // At 5 s between keyframes, the file resumes at the requested keyframe.
        outputs.set_file_paused(false);
        feed(&mut outputs, &written, 5, 7);
        assert_eq!(outputs.recorded(), frames(120));
        outputs.take_file().unwrap().finish().unwrap();
        let written = written.lock().unwrap();
        let video: Vec<i64> = written.iter().filter(|(v, _)| *v).map(|(_, t)| *t).collect();
        let audio: Vec<i64> = written.iter().filter(|(v, _)| !*v).map(|(_, t)| *t).collect();
        // 4 s of frames, one after the other with no gap where the pause was, in both streams.
        let step = TICKS_PER_SECOND / 30;
        assert_eq!(video, (0..120).map(|n| n * step).collect::<Vec<_>>());
        assert!(audio.windows(2).all(|w| w[1] - w[0] == step), "a gap or overlap in the audio");
        assert!(*audio.last().unwrap() >= 119 * step - step);
        // The replay buffer has all 7 s, from a keyframe.
        let replay = outputs.replay().unwrap();
        assert_eq!(replay.video.len(), 210);
    }

    #[test]
    fn an_encoder_that_failed_fails_the_replay_buffer_and_every_later_recording() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.set_replay(Some(20));
        feed(&mut outputs, &written, 0, 1);
        outputs.record_error("the GPU could not convert the picture".into());
        assert!(outputs.encoder_error().is_some(), "the replay buffer alone must hear of it too");
        // No frames will arrive, so starting a file now must report the prior encoder error.
        outputs.start_file(PathBuf::from("rec.mp4"));
        assert!(outputs.failed());
        let error = outputs.take_file().unwrap().finish().unwrap_err();
        assert!(error.contains("GPU"), "{error}");
    }

    #[test]
    fn saving_a_replay_does_not_copy_what_was_encoded() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.set_replay(Some(20));
        feed(&mut outputs, &written, 0, 1);
        let replay = outputs.replay().unwrap();
        let ring = outputs.replay.as_ref().unwrap();
        // Snapshot runs under the encoder lock, so it must avoid copying encoded payloads.
        assert_eq!(replay.video[0].data.as_ptr(), ring.video[0].data.as_ptr());
        assert_eq!(replay.audio[0][0].data.as_ptr(), ring.audio[0][0].data.as_ptr());
    }

    #[test]
    fn pausing_again_before_the_file_goes_on_takes_the_pause_out_once() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        feed(&mut outputs, &written, 0, 2);
        outputs.set_file_paused(true);
        feed(&mut outputs, &written, 2, 5);
        // Resumed and paused again before the keyframe the file would go on at.
        outputs.set_file_paused(false);
        outputs.set_file_paused(true);
        feed(&mut outputs, &written, 5, 8);
        let frames = |n: i64| Duration::from_nanos((n * (TICKS_PER_SECOND / 30) * 100) as u64);
        assert_eq!(outputs.recorded(), frames(60), "still 2 s while paused");
        outputs.set_file_paused(false);
        feed(&mut outputs, &written, 8, 10);
        assert_eq!(outputs.recorded(), frames(120));
        outputs.take_file().unwrap().finish().unwrap();
        let step = TICKS_PER_SECOND / 30;
        let video: Vec<i64> = written.lock().unwrap().iter().filter(|(v, _)| *v).map(|(_, t)| *t).collect();
        assert_eq!(video, (0..120).map(|n| n * step).collect::<Vec<_>>());
    }
}
