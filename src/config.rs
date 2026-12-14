//! Persistent user settings stored as JSON in %APPDATA%\slimframes\settings.json, or in a
//! settings.json next to the executable when there is one (a portable copy).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

pub const MIN_BITRATE_KBPS: u32 = 500;
pub const MAX_BITRATE_KBPS: u32 = 150_000;
pub const MIN_CQP: u32 = 1;
pub const MAX_CQP: u32 = 51;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum VideoCodec {
    #[default]
    #[serde(alias = "h264", alias = "h.264", alias = "avc")]
    H264,
    #[serde(alias = "hevc", alias = "h265", alias = "h.265")]
    HEVC,
    #[serde(alias = "av1")]
    AV1,
}

impl VideoCodec {
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::HEVC => "HEVC",
            Self::AV1 => "AV1",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RateControl {
    Vbr { bitrate_bps: u32 },
    Cqp { qp: u32, nominal_bitrate_bps: u32 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Quality {
    #[serde(alias = "low")]
    Low,
    #[default]
    #[serde(alias = "medium")]
    Medium,
    #[serde(alias = "high")]
    High,
    #[serde(rename = "bitrate_kbps", alias = "BitrateKbps", alias = "bitrate")]
    BitrateKbps(u32),
    #[serde(rename = "cqp", alias = "Cqp", alias = "qp")]
    Cqp(u32),
}

impl Quality {
    /// Target bitrate for preset modes scaled from a 1080p60 reference by pixel rate and codec.
    pub fn bitrate(self, codec: VideoCodec, width: u32, height: u32, fps: u32) -> u32 {
        if let Self::BitrateKbps(kbps) = self {
            return kbps.clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS) * 1_000;
        }
        let reference = match (codec, self) {
            (VideoCodec::H264, Self::Low) => 6_000_000.0,
            (VideoCodec::H264, Self::High) => 24_000_000.0,
            (VideoCodec::H264, _) => 12_000_000.0,
            (VideoCodec::HEVC, Self::Low) => 4_500_000.0,
            (VideoCodec::HEVC, Self::High) => 18_000_000.0,
            (VideoCodec::HEVC, _) => 9_000_000.0,
            (VideoCodec::AV1, Self::Low) => 4_000_000.0,
            (VideoCodec::AV1, Self::High) => 16_000_000.0,
            (VideoCodec::AV1, _) => 8_000_000.0,
        };
        let pixel_rate = width as f64 * height as f64 * fps as f64 / (1920.0 * 1080.0 * 60.0);
        (reference * pixel_rate).clamp(1_500_000.0, 80_000_000.0) as u32
    }

    pub fn rate_control(self, codec: VideoCodec, width: u32, height: u32, fps: u32) -> RateControl {
        match self {
            Self::Cqp(qp) => RateControl::Cqp {
                qp: qp.clamp(MIN_CQP, MAX_CQP),
                nominal_bitrate_bps: Self::Medium.bitrate(codec, width, height, fps),
            },
            _ => RateControl::Vbr {
                bitrate_bps: self.bitrate(codec, width, height, fps),
            },
        }
    }
}

/// How enabled audio inputs are laid out inside the MP4 container.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioTracks {
    #[default]
    Mixed,
    Separate,
    MixedAndSeparate,
}

/// Maximum stretched frame width in pixels (3840x2160 at 60 fps is 1,944,000 macroblocks/s,
/// within H.264 level 5.2's 2,073,600).
const MAX_FRAME_WIDTH: u32 = 3840;
const MAX_MACROBLOCKS: u32 = 36864;
const MAX_16_BY_9_HEIGHT: u32 = 2160;

const _: () = assert!((MAX_FRAME_WIDTH / 16) * (MAX_16_BY_9_HEIGHT / 16) <= MAX_MACROBLOCKS);
const _: () = assert!(MAX_16_BY_9_HEIGHT * 16 / 9 == MAX_FRAME_WIDTH);

fn sixteen_nine_width_uncapped(height: u32) -> u32 {
    ((height as u64 * 16 / 9 + 1) as u32) & !1
}

fn sixteen_nine_width(height: u32) -> u32 {
    sixteen_nine_width_uncapped(height).min(MAX_FRAME_WIDTH)
}

/// Canvas size a source is recorded on (its own size, or 16:9 at the source height when
/// `stretch` is enabled, with even dimensions capped at 3840x2160).
pub fn canvas_size(stretch: bool, source: (u32, u32)) -> (u32, u32) {
    let height = (source.1 & !1).max(2);
    if !stretch {
        return ((source.0 & !1).max(2), height);
    }
    let source_w = (source.0 & !1).max(2);
    if sixteen_nine_width_uncapped(height) <= source_w {
        return (source_w, height);
    }
    let height = height.min(MAX_16_BY_9_HEIGHT);
    (sixteen_nine_width(height), height)
}

/// Output height. Capture is only scaled down on the GPU.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Resolution {
    #[serde(alias = "native")]
    Native,
    #[serde(alias = "1440p", alias = "1440")]
    P1440,
    #[serde(alias = "1080p", alias = "1080")]
    P1080,
    #[serde(alias = "720p", alias = "720")]
    P720,
}

impl Resolution {
    pub fn label(self) -> &'static str {
        match self {
            Self::Native => "Native",
            Self::P1440 => "1440p",
            Self::P1080 => "1080p",
            Self::P720 => "720p",
        }
    }

    /// Output size for a capture of `(w, h)`, keeping the aspect ratio and even dimensions.
    pub fn apply(self, (w, h): (u32, u32)) -> (u32, u32) {
        let target = match self {
            Self::Native => return (w & !1, h & !1),
            Self::P1440 => 1440,
            Self::P1080 => 1080,
            Self::P720 => 720,
        };
        if h <= target {
            return (w & !1, h & !1);
        }
        let scaled_w = (w as u64 * target as u64 / h as u64) as u32;
        (scaled_w.max(2) & !1, target)
    }
}

/// Part of the source to record, in source pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Region {
    const MIN: u32 = 16;

    /// The region clipped to a source of `(w, h)`, with the even dimensions H.264 needs.
    pub fn fit(self, (w, h): (u32, u32)) -> Option<Self> {
        if self.x >= w || self.y >= h {
            return None;
        }
        let width = self.width.min(w - self.x) & !1;
        let height = self.height.min(h - self.y) & !1;
        (width >= Self::MIN && height >= Self::MIN).then_some(Self { width, height, ..self })
    }
}

/// Which display or window the daemon captures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceTarget {
    PrimaryMonitor,
    Monitor { index: usize },
    Window { title_contains: String },
}

/// Global hotkeys as text (such as "Alt+H" or "Ctrl+Alt+R"), where `None` means unassigned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub save_replay: Option<String>,
    pub record: Option<String>,
    pub pause: Option<String>,
    pub replay: Option<String>,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            save_replay: Some("Alt+H".into()),
            record: Some("Ctrl+Alt+R".into()),
            pause: Some("Ctrl+Alt+P".into()),
            replay: None,
        }
    }
}

pub const MAX_VOLUME: f32 = 2.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Start the replay buffer automatically when the daemon launches.
    pub auto_replay: bool,
    /// Seconds the RAM replay ring buffer keeps (5..=600).
    pub replay_seconds: u32,
    /// Folder where clips and recordings are saved.
    pub output_dir: PathBuf,
    /// Target frames per second (1..=240).
    pub fps: u32,
    /// Target output resolution, scaled down on the GPU if the capture is larger.
    pub resolution: Resolution,
    /// Seconds between keyframes (1..=2).
    pub keyframe_interval: u32,
    pub codec: VideoCodec,
    pub quality: Quality,
    pub stretch_16_9: bool,
    pub cursor: bool,
    /// Use constant-frame-rate keepalive cadence instead of capture-driven VFR.
    pub cfr: bool,
    /// Favor game FPS and GPU scheduling over aggressive capture preemption.
    pub game_priority: bool,
    /// Capture desktop/game audio via WASAPI loopback.
    pub system_audio: bool,
    pub system_volume: f32,
    pub system_device: Option<String>,
    /// Optional raw microphone capture (no noise suppression).
    pub mic: bool,
    pub mic_volume: f32,
    pub mic_device: Option<String>,
    /// Layout of audio tracks inside the MP4 container when audio sources are enabled.
    pub audio_tracks: AudioTracks,
    /// Display or window to capture.
    pub source: SourceTarget,
    /// Optional sub-region of the source to record.
    pub region: Option<Region>,
    /// Show the capture-excluded GDI status pill on clip and record actions.
    pub flash_hud: bool,
    /// Show Windows Action Center toast notifications when clips/recordings save.
    pub toast_notifications: bool,
    pub hotkeys: Hotkeys,
    /// The last recording started, repaired at start-up if SlimFrames stopped while writing it.
    pub last_recording: Option<PathBuf>,
    #[serde(skip)]
    last_recording_on_disk: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto_replay: true,
            replay_seconds: 30,
            output_dir: dirs::video_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(".")),
            fps: 60,
            resolution: Resolution::P1080,
            keyframe_interval: 2,
            codec: VideoCodec::H264,
            quality: Quality::Medium,
            stretch_16_9: false,
            cursor: true,
            cfr: false,
            game_priority: true,
            system_audio: true,
            system_volume: 1.0,
            system_device: None,
            mic: false,
            mic_volume: 1.0,
            mic_device: None,
            audio_tracks: AudioTracks::Mixed,
            source: SourceTarget::PrimaryMonitor,
            region: None,
            flash_hud: true,
            toast_notifications: false,
            hotkeys: Hotkeys::default(),
            last_recording: None,
            last_recording_on_disk: None,
        }
    }
}

const APP_DIR: &str = "slimframes";

/// Resolves the settings file path. A `settings.json` next to the executable enables portable
/// mode, otherwise `%APPDATA%\slimframes\settings.json` is used.
pub fn path() -> Option<&'static Path> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        if cfg!(test) {
            return Some(std::env::temp_dir().join(format!("{APP_DIR}-test-{}", std::process::id())).join("settings.json"));
        }
        std::env::current_exe().ok().and_then(|exe| portable(&exe)).or_else(usual_path)
    })
    .as_deref()
}

fn usual_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join(APP_DIR).join("settings.json"))
}

fn portable(exe: &Path) -> Option<PathBuf> {
    let path = exe.with_file_name("settings.json");
    path.is_file().then_some(path)
}

impl Config {
    pub fn load() -> Self {
        path().map_or_else(Self::default, Self::load_from)
    }

    /// Writes `settings.json` on first run if it does not exist yet so the user can edit it.
    pub fn ensure_exists(&mut self) {
        let Some(p) = path() else { return };
        if !p.exists() {
            let _ = self.save_to(p);
        }
    }

    fn load_from(path: &Path) -> Self {
        let read = fs::read(path).ok().map(|bytes| String::from_utf8(bytes).ok().and_then(|s| Self::parse(&s)));
        let mut config = match read {
            Some(Some(config)) => config.within_range(),
            Some(None) => {
                let _ = fs::rename(path, path.with_extension("json.bad"));
                Self::default()
            }
            None => Self::default(),
        };
        config.last_recording_on_disk = config.last_recording.clone();
        config
    }

    /// Brings hand-edited settings within safe limits.
    fn within_range(mut self) -> Self {
        self.replay_seconds = self.replay_seconds.clamp(5, 600);
        self.fps = self.fps.clamp(1, 240);
        self.keyframe_interval = self.keyframe_interval.clamp(1, 2);
        match &mut self.quality {
            Quality::BitrateKbps(kbps) => *kbps = (*kbps).clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS),
            Quality::Cqp(qp) => *qp = (*qp).clamp(MIN_CQP, MAX_CQP),
            Quality::Low | Quality::Medium | Quality::High => {}
        }
        for volume in [&mut self.system_volume, &mut self.mic_volume] {
            *volume = volume.clamp(0.0, MAX_VOLUME);
        }
        if !self.output_dir.is_absolute() {
            self.output_dir = Self::default().output_dir;
        }
        self
    }

    /// Tolerates UTF-8 BOMs and discards only unreadable individual fields.
    fn parse(json: &str) -> Option<Self> {
        let serde_json::Value::Object(fields) = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()? else { return None };
        let reads = |key: &String, value: &serde_json::Value| {
            let alone = serde_json::Map::from_iter([(key.clone(), value.clone())]);
            serde_json::from_value::<Self>(serde_json::Value::Object(alone)).is_ok()
        };
        let readable = fields.into_iter().filter(|(key, value)| reads(key, value));
        serde_json::from_value(serde_json::Value::Object(readable.collect())).ok()
    }

    pub fn save(&mut self) -> std::io::Result<()> {
        let path = path().ok_or_else(|| std::io::Error::other("settings path unavailable"))?;
        self.save_to(path)
    }

    fn save_to(&mut self, path: &Path) -> std::io::Result<()> {
        let on_disk = Self::load_from(path).last_recording;
        let changed = self.last_recording != self.last_recording_on_disk;
        let ours = changed && (self.last_recording.is_some() || on_disk == self.last_recording_on_disk);
        if !ours {
            self.last_recording = on_disk;
            self.last_recording_on_disk = self.last_recording.clone();
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_replacing(path, json.as_bytes())?;
        self.last_recording_on_disk = self.last_recording.clone();
        Ok(())
    }

    /// Whether session/encoder settings changed compared to `other` (excluding hotkeys,
    /// replay duration, flash_hud, toast_notifications, and last_recording).
    pub fn session_changed(&self, other: &Self) -> bool {
        self.fps != other.fps
            || self.resolution != other.resolution
            || self.keyframe_interval != other.keyframe_interval
            || self.codec != other.codec
            || self.quality != other.quality
            || self.stretch_16_9 != other.stretch_16_9
            || self.cursor != other.cursor
            || self.cfr != other.cfr
            || self.game_priority != other.game_priority
            || self.system_audio != other.system_audio
            || self.system_volume != other.system_volume
            || self.system_device != other.system_device
            || self.mic != other.mic
            || self.mic_volume != other.mic_volume
            || self.mic_device != other.mic_device
            || self.audio_tracks != other.audio_tracks
            || self.source != other.source
            || self.region != other.region
    }
}

fn write_replacing(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let new = new_file(path);
    let written = File::create(&new).and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all()));
    match written.and_then(|()| fs::rename(&new, path)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&new);
            Err(e)
        }
    }
}

fn new_file(path: &Path) -> PathBuf {
    path.with_extension(format!("{}.new", std::process::id()))
}

pub fn first_instance() -> bool {
    static LOCK: OnceLock<Option<File>> = OnceLock::new();
    let lock = LOCK.get_or_init(|| path().and_then(|p| try_lock(&p.with_file_name("instance.lock"))));
    lock.is_some()
}

fn try_lock(path: &Path) -> Option<File> {
    fs::create_dir_all(path.parent()?).ok()?;
    let file = File::options().create(true).truncate(false).write(true).open(path).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings() {
        let cfg = Config::default();
        assert!(cfg.auto_replay);
        assert_eq!(cfg.replay_seconds, 30);
        assert_eq!(cfg.resolution, Resolution::P1080);
        assert_eq!(cfg.fps, 60);
        assert_eq!(cfg.codec, VideoCodec::H264);
        assert_eq!(cfg.quality, Quality::Medium);
        assert!(!cfg.cfr);
        assert!(cfg.system_audio);
        assert!(!cfg.mic);
        assert_eq!(cfg.audio_tracks, AudioTracks::Mixed);
        assert_eq!(cfg.hotkeys.save_replay.as_deref(), Some("Alt+H"));
        assert_eq!(cfg.hotkeys.record.as_deref(), Some("Ctrl+Alt+R"));
    }

    #[test]
    fn another_instance_does_not_lose_the_recording_to_repair() {
        let dir = std::env::temp_dir().join(format!("slimframes-two-{}", std::process::id()));
        let file = dir.join("settings.json");
        Config::default().save_to(&file).unwrap();
        let (mut first, mut second) = (Config::load_from(&file), Config::load_from(&file));
        second.last_recording = Some(PathBuf::from("rec.mp4"));
        second.save_to(&file).unwrap();
        first.mic_volume = 0.5;
        first.save_to(&file).unwrap();
        let saved = Config::load_from(&file);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(saved.last_recording, Some(PathBuf::from("rec.mp4")));
        assert_eq!(saved.mic_volume, 0.5);
    }

    #[test]
    fn only_one_process_holds_the_instance_lock() {
        let path = std::env::temp_dir().join(format!("slimframes-lock-{}", std::process::id()));
        let held = try_lock(&path).expect("free at first");
        assert!(try_lock(&path).is_none());
        drop(held);
        assert!(try_lock(&path).is_some());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn settings_are_replaced_whole() {
        let dir = std::env::temp_dir().join(format!("slimframes-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        write_replacing(&path, b"old").unwrap();
        write_replacing(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::create_dir(new_file(&path)).unwrap();
        assert!(write_replacing(&path, b"lost").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bitrate_scales_with_pixel_rate_and_codec() {
        assert_eq!(Quality::Medium.bitrate(VideoCodec::H264, 1920, 1080, 60), 12_000_000);
        assert_eq!(Quality::Medium.bitrate(VideoCodec::H264, 1920, 1080, 30), 6_000_000);
        assert_eq!(Quality::High.bitrate(VideoCodec::H264, 3840, 2160, 60), 80_000_000);
        assert_eq!(Quality::Low.bitrate(VideoCodec::H264, 640, 360, 30), 1_500_000);
        assert_eq!(Quality::Medium.bitrate(VideoCodec::HEVC, 1920, 1080, 60), 9_000_000);
        assert_eq!(Quality::Medium.bitrate(VideoCodec::AV1, 1920, 1080, 60), 8_000_000);
        assert_eq!(Quality::BitrateKbps(15_000).bitrate(VideoCodec::AV1, 1920, 1080, 60), 15_000_000);
        assert_eq!(
            Quality::Cqp(22).rate_control(VideoCodec::HEVC, 1920, 1080, 60),
            RateControl::Cqp { qp: 22, nominal_bitrate_bps: 9_000_000 }
        );
    }

    #[test]
    fn resolution_scales_down_only_and_keeps_aspect() {
        assert_eq!(Resolution::P1080.apply((3840, 2160)), (1920, 1080));
        assert_eq!(Resolution::P720.apply((2560, 1440)), (1280, 720));
        assert_eq!(Resolution::P1080.apply((1280, 720)), (1280, 720));
        assert_eq!(Resolution::P720.apply((3440, 1440)), (1720, 720));
        assert_eq!(Resolution::Native.apply((1001, 777)), (1000, 776));
    }

    #[test]
    fn stretch_to_16_by_9_widens_only_narrower_sources() {
        assert_eq!(canvas_size(true, (1350, 1080)), (1920, 1080));
        assert_eq!(canvas_size(true, (1920, 1080)), (1920, 1080));
        assert_eq!(canvas_size(true, (1440, 2560)), (3840, 2160));
        assert_eq!(canvas_size(false, (1350, 1080)), (1350, 1080));
    }

    #[test]
    fn region_is_clipped_to_the_source_with_even_sides() {
        let r = Region { x: 100, y: 50, width: 301, height: 2000 };
        assert_eq!(r.fit((1920, 1080)), Some(Region { x: 100, y: 50, width: 300, height: 1030 }));
        assert_eq!(r.fit((100, 1080)), None);
        assert_eq!(Region { x: 0, y: 0, width: 10, height: 500 }.fit((1920, 1080)), None);
    }

    #[test]
    fn an_unreadable_settings_file_is_kept_aside() {
        let dir = std::env::temp_dir().join(format!("slimframes-bad-{}", std::process::id()));
        let path = dir.join("settings.json");
        write_replacing(&path, br#"{"fps": 30, "output_dir": "D:\Videos}"#).unwrap();
        let loaded = Config::load_from(&path);
        let kept = fs::read(dir.join("settings.json.bad"));
        let replaced = path.exists();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(loaded.fps, Config::default().fps);
        assert!(kept.is_ok());
        assert!(!replaced);
    }

    #[test]
    fn settings_edited_by_hand_stay_within_limits() {
        let dir = std::env::temp_dir().join(format!("slimframes-range-{}", std::process::id()));
        let path = dir.join("settings.json");
        let absolute = std::env::temp_dir().join("recordings");
        let load = |json: String| {
            write_replacing(&path, json.as_bytes()).unwrap();
            Config::load_from(&path)
        };
        let wild = load(r#"{"replay_seconds": 86400, "fps": 0, "keyframe_interval": 10, "mic_volume": 5.0, "output_dir": "", "quality": {"cqp": 99}}"#.to_owned());
        let huge = load(r#"{"replay_seconds": 1, "fps": 3000000000, "keyframe_interval": 0, "system_volume": -1.0, "output_dir": "videos", "quality": {"bitrate_kbps": 999999}}"#.to_owned());
        let fine = load(serde_json::json!({"replay_seconds": 90, "fps": 30, "resolution": "720p", "codec": "hevc", "audio_tracks": "mixed_and_separate", "output_dir": absolute}).to_string());
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!((wild.replay_seconds, wild.fps, wild.keyframe_interval, wild.mic_volume, wild.quality), (600, 1, 2, MAX_VOLUME, Quality::Cqp(MAX_CQP)));
        assert_eq!((huge.replay_seconds, huge.fps, huge.keyframe_interval, huge.system_volume, huge.quality), (5, 240, 1, 0.0, Quality::BitrateKbps(MAX_BITRATE_KBPS)));
        assert_eq!((fine.replay_seconds, fine.fps, fine.resolution, fine.codec, fine.audio_tracks, fine.output_dir), (90, 30, Resolution::P720, VideoCodec::HEVC, AudioTracks::MixedAndSeparate, absolute));
    }

    #[test]
    fn settings_saved_with_a_utf8_bom_and_partial_bad_fields_still_load() {
        let c = Config::parse("\u{feff}{\"fps\": 30, \"resolution\": \"P2160\", \"cursor\": \"yes\"}").unwrap();
        assert_eq!((c.fps, c.resolution, c.cursor), (30, Resolution::P1080, true));
    }

    #[test]
    fn changing_session_fields_marks_session_changed() {
        let a = Config::default();
        let mut b = a.clone();
        assert!(!a.session_changed(&b));
        b.cfr = true;
        assert!(a.session_changed(&b));
        b = a.clone();
        b.codec = VideoCodec::AV1;
        assert!(a.session_changed(&b));
        b = a.clone();
        b.audio_tracks = AudioTracks::Separate;
        assert!(a.session_changed(&b));
        b = a.clone();
        b.quality = Quality::Cqp(20);
        assert!(a.session_changed(&b));
    }
}
