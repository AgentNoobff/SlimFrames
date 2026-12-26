//! Persistent user settings stored as JSON in %APPDATA%\slimframes\settings.json, or in a
//! settings.json next to the executable when there is one (a portable copy).

use std::collections::BTreeMap;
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

/// Hardware encoder backend preference (`auto` picks the native vendor API on the chosen GPU).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderBackend {
    #[default]
    Auto,
    #[serde(alias = "nvidia")]
    Nvenc,
    #[serde(alias = "amd")]
    Amf,
    #[serde(alias = "intel", alias = "onevpl")]
    Qsv,
    #[serde(alias = "media_foundation")]
    Mf,
}

impl EncoderBackend {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Nvenc => "NVENC",
            Self::Amf => "AMF",
            Self::Qsv => "QSV",
            Self::Mf => "MF",
        }
    }
}

/// Vendor-agnostic speed vs quality preset mapped per encoder backend.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderPreset {
    Fast,
    #[default]
    Balanced,
    Quality,
}

impl EncoderPreset {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "Fast",
            Self::Balanced => "Balanced",
            Self::Quality => "Quality",
        }
    }
}

/// Adapter selection policy for hardware video encoding.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuPreference {
    #[default]
    Auto,
    #[serde(alias = "display_gpu")]
    Display,
    #[serde(alias = "dedicated_gpu", alias = "discrete")]
    Dedicated,
}

impl GpuPreference {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Display => "Display GPU",
            Self::Dedicated => "Dedicated GPU",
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

    pub fn height_limit(self) -> Option<u32> {
        match self {
            Self::Native => None,
            Self::P1440 => Some(1440),
            Self::P1080 => Some(1080),
            Self::P720 => Some(720),
        }
    }

    /// Output size for a capture of `(w, h)`, keeping the aspect ratio and even dimensions.
    pub fn apply(self, (w, h): (u32, u32)) -> (u32, u32) {
        let Some(target) = self.height_limit() else { return (w & !1, h & !1) };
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sound {
    ReplaySaved,
    RecordingStarted,
    RecordingStopped,
    BufferStarted,
    BufferStopped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeySounds {
    pub volume: u8,
    pub custom: BTreeMap<Sound, PathBuf>,
}

impl Default for HotkeySounds {
    fn default() -> Self {
        Self { volume: 70, custom: BTreeMap::new() }
    }
}

/// How in-process game capture hooks are chosen during monitor and window capture.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameCaptureMode {
    #[default]
    #[serde(alias = "allowlist")]
    SafeList,
    #[serde(alias = "auto")]
    AllGames,
    #[serde(alias = "disabled")]
    Off,
}

fn deserialize_game_capture<'de, D>(deserializer: D) -> Result<GameCaptureMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Mode(GameCaptureMode),
        Flag(bool),
    }
    match Raw::deserialize(deserializer)? {
        Raw::Mode(m) => Ok(m),
        Raw::Flag(true) => Ok(GameCaptureMode::SafeList),
        Raw::Flag(false) => Ok(GameCaptureMode::Off),
    }
}

/// Capture backend used inside hooked OpenGL applications such as Minecraft Java.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenGlCaptureMode {
    #[default]
    Auto,
    #[serde(alias = "interop")]
    FastGpu,
    #[serde(alias = "pbo")]
    Compatible,
}

pub fn default_game_capture_apps() -> Vec<String> {
    vec!["javaw.exe".to_owned()]
}

pub const MAX_VOLUME: f32 = 2.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub uploads: crate::uploads::Settings,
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
    /// Use Intel fixed-function LowPower (VDEnc) H.264 encoder when available on Intel GPUs.
    #[serde(alias = "qsv_low_power")]
    pub intel_fast_encode: bool,
    /// Video encoder backend preference (`auto`, `nvenc`, `amf`, `qsv`, `mf`).
    pub encoder_backend: EncoderBackend,
    /// Speed vs quality preset used by hardware video encoders (`fast`, `balanced`, `quality`).
    pub encoder_preset: EncoderPreset,
    /// GPU adapter routing preference (`auto`, `display`, `dedicated`).
    pub encoder_gpu: GpuPreference,
    /// In-process OpenGL and Direct3D game capture policy.
    #[serde(alias = "game_hook_mode", deserialize_with = "deserialize_game_capture")]
    pub game_capture: GameCaptureMode,
    /// Keep fast game capture active when a monitor-captured game runs in a small window.
    #[serde(alias = "hook_small_windows")]
    pub game_capture_small_windows: bool,
    /// Executables hooked automatically in `safe_list` monitor capture mode.
    #[serde(alias = "game_hook_allowlist")]
    pub game_capture_apps: Vec<String>,
    /// Backend selection for hooked OpenGL games (`auto`, `fast_gpu`, `compatible`).
    #[serde(alias = "gl_capture_backend")]
    pub opengl_capture_mode: OpenGlCaptureMode,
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
    /// Automatically download and install new GitHub releases on startup and while running.
    pub auto_update: bool,
    /// Tracks whether one-time startup installation and registration already ran.
    pub startup_configured: bool,
    pub hotkeys: Hotkeys,
    pub sounds: HotkeySounds,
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
            intel_fast_encode: true,
            encoder_backend: EncoderBackend::Auto,
            encoder_preset: EncoderPreset::Balanced,
            encoder_gpu: GpuPreference::Auto,
            game_capture: GameCaptureMode::SafeList,
            game_capture_small_windows: true,
            game_capture_apps: default_game_capture_apps(),
            opengl_capture_mode: OpenGlCaptureMode::Auto,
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
            auto_update: true,
            startup_configured: false,
            uploads: Default::default(),
            hotkeys: Hotkeys::default(),
            sounds: HotkeySounds::default(),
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

pub fn is_portable() -> bool {
    if cfg!(test) {
        return false;
    }
    std::env::current_exe().ok().and_then(|exe| portable(&exe)).is_some()
}

impl Config {
    pub fn load() -> Self {
        path().map_or_else(Self::default, Self::load_from)
    }

    /// Writes `settings.json` and `settings-guide.txt` on first run if they do not exist yet.
    pub fn ensure_exists(&mut self) {
        let Some(p) = path() else { return };
        if !p.exists() {
            let _ = self.save_to(p);
        }
        let guide = p.with_file_name("settings-guide.txt");
        if !guide.exists() {
            let _ = Self::write_guide_to(&guide);
        }
    }

    pub fn write_guide_to(path: &Path) -> std::io::Result<()> {
        write_replacing(path, SETTINGS_GUIDE.as_bytes())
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
        self.sounds.volume = self.sounds.volume.min(100);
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

    /// Tolerates UTF-8 BOMs, `//` line comments, and discards only unreadable individual fields.
    fn parse(json: &str) -> Option<Self> {
        let clean = strip_line_comments(json.trim_start_matches('\u{feff}'));
        let serde_json::Value::Object(fields) = serde_json::from_str(&clean).ok()? else { return None };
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
            || self.intel_fast_encode != other.intel_fast_encode
            || self.encoder_backend != other.encoder_backend
            || self.encoder_preset != other.encoder_preset
            || self.encoder_gpu != other.encoder_gpu
            || self.game_capture != other.game_capture
            || self.game_capture_small_windows != other.game_capture_small_windows
            || self.game_capture_apps != other.game_capture_apps
            || self.opengl_capture_mode != other.opengl_capture_mode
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

    /// Returns a concise human summary of the active quality/bitrate behavior.
    pub fn effective_bitrate_hint(&self) -> String {
        let (w, h) = match self.resolution {
            Resolution::Native => (1920, 1080),
            Resolution::P1440 => (2560, 1440),
            Resolution::P1080 => (1920, 1080),
            Resolution::P720 => (1280, 720),
        };
        let fps = self.fps.max(1);
        match self.quality {
            Quality::Cqp(qp) => format!("Constant quality CQP {qp} (lower is sharper)"),
            Quality::BitrateKbps(kbps) => {
                let kbps = kbps.clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS);
                format!("{:.1} Mbps target bitrate ({kbps} kbps)", kbps as f64 / 1000.0)
            }
            Quality::Low | Quality::Medium | Quality::High => {
                let bps = self.quality.bitrate(self.codec, w, h, fps);
                let res_label = match self.resolution {
                    Resolution::Native => "1080p ref",
                    _ => self.resolution.label(),
                };
                format!("~{:.1} Mbps at {res_label} {fps} fps", bps as f64 / 1_000_000.0)
            }
        }
    }
}

/// Normalizes a user-entered process name for `game_capture_apps`.
pub fn normalize_exe_entry(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    let name = Path::new(trimmed).file_name()?.to_string_lossy().trim().to_owned();
    if name.is_empty() {
        return None;
    }
    if Path::new(&name).extension().is_none() {
        Some(format!("{name}.exe"))
    } else {
        Some(name)
    }
}

fn strip_line_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

const SETTINGS_GUIDE: &str = r#"====================================================================
SLIMFRAMES SETTINGS GUIDE
====================================================================

HOW TO EDIT SETTINGS
--------------------
1. Run SlimFrames to open Settings. Closing Settings keeps SlimFrames running in the tray.
2. Or edit settings.json directly in your SlimFrames config folder alongside this guide.
3. Click Reload Settings in the tray menu after editing settings.json manually.

Notes
- You can write // notes in settings.json on their own line or after a value.
- Changing options from the tray menu rewrites settings.json cleanly and removes custom // comments.
- Portable mode activates automatically when you place settings.json next to slimframes.exe.


READY-TO-USE EXAMPLES
---------------------
Example A - Game-first settings for Minecraft Java
{
  "game_capture": "safe_list",
  "game_capture_apps": ["javaw.exe"],
  "opengl_capture_mode": "auto",
  "intel_fast_encode": true,
  "game_priority": true
}

Example B - Record only one app window (hides Discord or browser even on Alt+Tab)
{
  "source": {"type": "window", "title_contains": "Minecraft"}
}

Example C - Smaller replay and recording files
{
  "codec": "HEVC",
  "quality": {"cqp": 26}
}


====================================================================
1. REPLAY BUFFER AND OUTPUT FOLDER
====================================================================

"auto_replay"
  What it does       Starts the instant replay buffer as soon as SlimFrames opens.
  Options            true or false
  Default            true

"replay_seconds"
  What it does       How many recent seconds stay ready in memory when you save a clip.
  Impact             Higher values use more system RAM.
  Options            Any number from 5 to 600
  Default            30

"output_dir"
  What it does       Folder where recordings and saved replay clips are placed.
  Options            Any full Windows folder path with doubled backslashes (or forward slashes).
  Default            Your Windows Videos folder


====================================================================
2. VIDEO QUALITY, SPEED, AND FILE SIZE
====================================================================

"fps"
  What it does       Maximum frames per second recorded into the MP4 file.
  Impact             60 looks smooth for games. Higher FPS uses more GPU work and disk space.
  Options            Any number from 1 to 240
  Default            60

"resolution"
  What it does       Maximum video height. SlimFrames shrinks larger screens down, never blurs small windows upward.
  Impact             P720 saves GPU power and disk space. P1080 looks sharper.
  Options            "Native", "P1440", "P1080", "P720"
  Default            "P1080"

"codec"
  What it does       Video compression format used to save MP4 files.
  Options
    "H264"           Plays everywhere (Discord, browsers, phones) and recovers unfinished recordings if power is lost.
    "HEVC"           Roughly 30% smaller files at matching clarity. Needs a hardware GPU encoder. Some browsers cannot preview it directly.
    "AV1"            Smallest files and lowest replay RAM. Works only on newer GPUs (RTX 40+, RX 7000+, Intel Arc / Core Ultra).
  Default            "H264"

"quality"
  What it does       Controls sharpness vs file size.
  Options
    "Low"            Smaller files, softer fine text.
    "Medium"         Balanced everyday bitrate (~12 Mbps at 1080p60 H.264).
    "High"           Sharper detail and larger files (~30 Mbps at 1080p60 H.264).
    {"bitrate_kbps": 15000}   Targets a specific megabit speed (1000 = 1 Mbps, range 500 to 100000).
    {"cqp": 23}               Constant clarity mode from 14 to 40. Lower number = sharper picture and larger files (18 near lossless, 23 balanced, 28 compact).
  Default            "Medium"

"keyframe_interval"
  What it does       Seconds between full keyframe seek points in the video.
  Impact             1 makes timeline scrubbing snappier in editors, 2 gives slightly better compression.
  Options            1 or 2
  Default            2

"encoder_backend"
  What it does       Chooses which GPU video encoder engine SlimFrames uses when recording.
  Options
    "auto"           Picks the best hardware engine for your GPU (NVENC, AMF, or QuickSync) and falls back to Media Foundation.
    "nvenc"          Uses NVIDIA NVENC directly on GeForce and RTX GPUs.
    "amf"            Uses AMD Advanced Media Framework directly on Radeon GPUs.
    "qsv"            Uses Intel QuickSync or oneVPL fixed-function hardware directly on Intel GPUs.
    "mf"             Forces Windows Media Foundation encoders.
  Default            "auto"

"encoder_preset"
  What it does       Trades encoding speed for compression detail inside hardware encoders.
  Options            "fast", "balanced", "quality"
  Default            "balanced"

"encoder_gpu"
  What it does       Chooses which GPU runs video encoding on systems with integrated and discrete graphics.
  Options
    "auto"           Encodes on the capture GPU for zero-copy, upgrading to a dedicated GPU only for missing codecs like AV1.
    "display"        Always encodes on the GPU wired to the monitor.
    "dedicated"      Always encodes on the highest-performance discrete GPU using a low-overhead staging ring if needed.
  Default            "auto"

"stretch_16_9"
  What it does       Stretches narrower screens (such as 4 by 3 or portrait) to fill a 16 by 9 widescreen video instead of keeping narrow dimensions.
  Options            true or false
  Default            false

"cursor"
  What it does       Shows the mouse pointer in recorded video. Automatically hidden when games lock the camera pointer.
  Options            true or false
  Default            true

"cfr"
  What it does       Repeats identical frames when your game dips or pauses so video editors see strict steady frame spacing.
  Impact             Keep false on weaker PCs so SlimFrames skips wasted work on duplicate frames. Turn true only if an editor drifts out of sync.
  Options            true or false
  Default            false


====================================================================
3. GAME CAPTURE AND FPS PROTECTION
====================================================================

"game_capture"
  What it does       Enables direct capture for supported games. Auto can prefer Windows capture for smoother gameplay.
  Options
    "safe_list"      Fast capture turns on only for games listed in game_capture_apps (plus an explicitly chosen Window target), skipping protected anti-cheat processes.
    "all_games"      Fast capture attaches automatically to any compatible foreground OpenGL or Direct3D 10/11/12 game (still skips known anti-cheat titles).
    "off"            Never attaches to games. Uses Windows capture only.
  Default            "safe_list"

"game_capture_small_windows"
  What it does       Controls what happens during Monitor capture when a hooked game shrinks to a small floating window (like pressing F11 in Minecraft).
  Options
    true             Keeps eligible direct capture active and fits the game into the output frame.
    false            Switches back to Windows screen capture so your taskbar and background windows stay visible around the small game window.
  Default            true

"game_capture_apps"
  What it does       List of executable names allowed when game_capture is set to "safe_list".
  Default            ["javaw.exe"]

"opengl_capture_mode"
  What it does       Chooses how hooked OpenGL games like Minecraft Java hand each frame to SlimFrames.
  Options
    "auto"           Uses desktop capture for Java on Intel HD, UHD or Iris with Game Priority and a monitor source.
                     For other direct captures, tries a shared GPU worker first and then buffered transfers.
    "fast_gpu"       Requests a shared GPU worker even for Java on Intel. Falls back to buffered transfers.
    "compatible"     Uses buffered transfers. This can increase memory bandwidth use.

"intel_fast_encode"
  What it does       Runs Intel QuickSync H.264 on Intel's dedicated fixed-function hardware block instead of 3D shader cores.
  Impact             Huge game FPS win on Intel UHD / HD integrated graphics. Falls back automatically when unavailable.
  Options            true or false
  Default            true

"game_priority"
  What it does       Keeps normal capture priority and absorbs short stalls without reducing the target frame rate.
  Impact             Leave true for smoother game FPS. Turn false only if recordings drop frames on a busy PC.
  Options            true or false
  Default            true


====================================================================
4. AUDIO
====================================================================

"system_audio"
  What it does       Records desktop and game sound.
  Options            true or false
  Default            true

"system_volume"
  What it does       Loudness multiplier for desktop audio (0.0 to 2.0, where 1.0 is unchanged).
  Default            1.0

"system_device"
  What it does       null captures all outputs except SlimFrames where supported.
                     Use "windows_default" to follow the default device, or specify a device ID.
                     Single-device capture mutes hotkey sounds to keep them out of clips.
  Default            null

"mic"
  What it does       Records raw microphone input (no noise gate or suppression).
  Options            true or false
  Default            false

"mic_volume"
  What it does       Loudness multiplier for microphone audio (0.0 to 2.0).
  Default            1.0

"mic_device"
  What it does       Specific Windows microphone device ID, or null for the current default mic.
  Default            null

"audio_tracks"
  What it does       How speaker and microphone audio are arranged inside MP4 files.
  Options
    "mixed"                 Single combined track (best for Discord and normal players).
    "separate"              One speaker track plus one mic track (for video editors).
    "mixed_and_separate"    Track 1 mixed, Track 2 speakers, Track 3 mic (3 tracks total).
  Default            "mixed"


====================================================================
5. WHAT TO RECORD (SOURCE AND CROP)
====================================================================

"source"
  What it does       Chooses which screen or application window SlimFrames captures.
  Options
    {"type": "primary_monitor"}                     Your main display.
    {"type": "monitor", "index": 0}                 A specific display (0 = primary, 1 = second, etc.).
    {"type": "window", "title_contains": "Text"}    One specific window matching part of its title (keeps other apps hidden on Alt+Tab).
  Default            {"type": "primary_monitor"}

"region"
  What it does       Records only one rectangle inside the chosen source, or null for the whole source.
  Options            null or {"x": 0, "y": 0, "width": 1280, "height": 720}
  Default            null


====================================================================
6. HUD, NOTIFICATIONS, AND HOTKEYS
====================================================================

"flash_hud"
  What it does       Shows a small status pill on screen when clips save or recording starts/stops (hidden from your recorded videos).
  Options            true or false
  Default            true

"toast_notifications"
  What it does       Sends Windows notification banners when clips or recordings finish saving.
  Options            true or false
  Default            false

"uploads"
  What it does       Automatically shares saved MP4s. Configure in Settings > Auto Upload.
  Options            replays and recordings default to false. provider is Auto or Custom.
                     Retired PixelStream/Vidlify settings become NeedsChoice and pause uploads until you choose a provider again.
                     copy_link defaults to true. Credential fields contain Windows DPAPI ciphertext.
                     Keep uploads.dat private. It stores encrypted link history and guest access.

"auto_update"
  What it does       Automatically downloads and installs new releases from GitHub on startup and while running (update checks stay on).
  Options            true or false
  Default            true

"startup_configured"
  What it does       Tracked automatically after SlimFrames registers itself in Windows Startup apps. Standard mode copies the EXE to LocalAppData. Portable mode uses its current location.
  Options            true or false
  Default            false

"hotkeys"
  What it does       Global keyboard shortcuts. Set any action to null to disable that shortcut.
  Fields
    "save_replay"    Default "Alt+H"
    "record"         Default "Ctrl+Alt+R"
    "pause"          Default "Ctrl+Alt+P"
    "replay"         Default null

"sounds"
  "volume"           Hotkey sound volume from 0 (muted) to 100. Default 70.
  "custom"           Map any of replay_saved, recording_started, recording_stopped,
                     buffer_started, buffer_stopped to a file path. Missing entries use
                     built-in sounds. The first five seconds of audio play at most.

"last_recording"
  What it does       Tracked automatically by SlimFrames to repair interrupted H.264 recordings after a crash. Leave untouched.
  Default            null
"#;

pub(crate) fn write_replacing(path: &Path, data: &[u8]) -> std::io::Result<()> {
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
        assert!(cfg.intel_fast_encode);
        assert_eq!(cfg.game_capture, GameCaptureMode::SafeList);
        assert!(cfg.game_capture_small_windows);
        assert_eq!(cfg.game_capture_apps, vec!["javaw.exe"]);
        assert_eq!(cfg.opengl_capture_mode, OpenGlCaptureMode::Auto);
        assert!(cfg.system_audio);
        assert!(!cfg.mic);
        assert_eq!(cfg.audio_tracks, AudioTracks::Mixed);
        assert!(cfg.flash_hud);
        assert!(!cfg.toast_notifications);
        assert!(cfg.auto_update);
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
    fn retired_upload_provider_pauses_uploads_on_config_load() {
        for provider in ["PixelStream", "Vidlify", "NeedsChoice"] {
            let input = format!(r#"{{"fps":30,"uploads":{{"provider":"{provider}","replays":true,"recordings":true}}}}"#);
            let parsed = Config::parse(&input).unwrap();
            assert_eq!(parsed.fps, 30);
            assert_eq!(parsed.uploads.provider, crate::uploads::Selection::NeedsChoice);
            assert!(!parsed.uploads.replays && !parsed.uploads.recordings);
            let reloaded = Config::parse(&serde_json::to_string(&parsed).unwrap()).unwrap();
            assert_eq!(reloaded.uploads, parsed.uploads);
        }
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
        b = a.clone();
        b.intel_fast_encode = false;
        assert!(a.session_changed(&b));
        b = a.clone();
        b.encoder_backend = EncoderBackend::Nvenc;
        assert!(a.session_changed(&b));
        b = a.clone();
        b.encoder_preset = EncoderPreset::Quality;
        assert!(a.session_changed(&b));
        b = a.clone();
        b.encoder_gpu = GpuPreference::Dedicated;
        assert!(a.session_changed(&b));
        let aliased = Config::parse(r#"{"qsv_low_power": false}"#).unwrap();
        assert!(!aliased.intel_fast_encode);
        let bool_hook_off = Config::parse(r#"{"game_capture": false, "gl_capture_backend": "pbo", "hook_small_windows": false}"#).unwrap();
        assert_eq!(bool_hook_off.game_capture, GameCaptureMode::Off);
        assert_eq!(bool_hook_off.opengl_capture_mode, OpenGlCaptureMode::Compatible);
        assert!(!bool_hook_off.game_capture_small_windows);
    }

    #[test]
    fn line_comments_are_stripped_without_corrupting_quoted_paths_or_urls() {
        let json = "\u{feff}{\n\
            // full line comment\n\
            \"fps\": 30, // trailing comment\n\
            \"output_dir\": \"C://Recordings//Clip\", // keep double slashes in string\n\
            \"system_device\": \"https://example.com//a\\\"//b\", // escaped quote check\n\
            \"game_capture\": true\n\
        }";
        let cfg = Config::parse(json).expect("commented JSON parses");
        assert_eq!(cfg.fps, 30);
        assert_eq!(cfg.output_dir, PathBuf::from("C://Recordings//Clip"));
        assert_eq!(cfg.system_device.as_deref(), Some("https://example.com//a\"//b"));
        assert_eq!(cfg.game_capture, GameCaptureMode::SafeList);
    }

    #[test]
    fn generated_settings_guide_documents_all_fields_without_banned_punctuation() {
        let dir = std::env::temp_dir().join(format!("slimframes-guide-{}", std::process::id()));
        let guide = dir.join("settings-guide.txt");
        Config::write_guide_to(&guide).expect("write guide");
        let text = fs::read_to_string(&guide).expect("read guide");
        fs::remove_dir_all(&dir).unwrap();

        let serialized = serde_json::to_value(Config::default()).unwrap();
        for key in serialized.as_object().unwrap().keys() {
            assert!(text.contains(&format!("\"{key}\"")), "guide missing field {key}");
        }
        assert!(text.contains("tray menu rewrites settings.json"));
        assert!(!text.contains('—'));
        assert!(!text.contains('–'));
        assert!(!text.contains(';'));
    }

    #[test]
    fn exe_entry_normalization_and_bitrate_hints_work() {
        assert_eq!(normalize_exe_entry("  javaw  ").as_deref(), Some("javaw.exe"));
        assert_eq!(normalize_exe_entry(r#""C:\Games\game.exe""#).as_deref(), Some("game.exe"));
        assert_eq!(normalize_exe_entry("   "), None);
        let cfg = Config::default();
        assert!(cfg.effective_bitrate_hint().contains("12.0 Mbps"));
    }
}
