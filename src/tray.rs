//! System tray icon showing recording/replay state and daemon actions.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::config::{AudioTracks, GameCaptureMode, Quality, VideoCodec};
use crate::platform::encoder::CodecSupport;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrayCommand {
    SaveReplay,
    ToggleRecording,
    TogglePause,
    ToggleReplay,
    SetCodec(VideoCodec),
    SetQuality(Quality),
    ToggleSystemAudio,
    ToggleMic,
    SetAudioTracks(AudioTracks),
    SetGameCapture(GameCaptureMode),
    ToggleSmallWindowCapture,
    OpenFolder,
    OpenSettings,
    ReloadConfig,
    UpdateAction,
    ToggleAutoUpdate,
    Exit,
}

const ITEMS: [(&str, TrayCommand, bool); 29] = [
    ("save_replay", TrayCommand::SaveReplay, false),
    ("record", TrayCommand::ToggleRecording, false),
    ("pause", TrayCommand::TogglePause, false),
    ("replay", TrayCommand::ToggleReplay, false),
    ("codec_h264", TrayCommand::SetCodec(VideoCodec::H264), true),
    ("codec_hevc", TrayCommand::SetCodec(VideoCodec::HEVC), true),
    ("codec_av1", TrayCommand::SetCodec(VideoCodec::AV1), true),
    ("quality_low", TrayCommand::SetQuality(Quality::Low), true),
    ("quality_medium", TrayCommand::SetQuality(Quality::Medium), true),
    ("quality_high", TrayCommand::SetQuality(Quality::High), true),
    ("quality_cqp_18", TrayCommand::SetQuality(Quality::Cqp(18)), true),
    ("quality_cqp_23", TrayCommand::SetQuality(Quality::Cqp(23)), true),
    ("quality_cqp_28", TrayCommand::SetQuality(Quality::Cqp(28)), true),
    ("quality_edit", TrayCommand::OpenSettings, false),
    ("audio_system", TrayCommand::ToggleSystemAudio, true),
    ("audio_mic", TrayCommand::ToggleMic, true),
    ("audio_mixed", TrayCommand::SetAudioTracks(AudioTracks::Mixed), true),
    ("audio_separate", TrayCommand::SetAudioTracks(AudioTracks::Separate), true),
    ("audio_both", TrayCommand::SetAudioTracks(AudioTracks::MixedAndSeparate), true),
    ("game_safe_list", TrayCommand::SetGameCapture(GameCaptureMode::SafeList), true),
    ("game_all_games", TrayCommand::SetGameCapture(GameCaptureMode::AllGames), true),
    ("game_off", TrayCommand::SetGameCapture(GameCaptureMode::Off), true),
    ("game_small_windows", TrayCommand::ToggleSmallWindowCapture, true),
    ("open_folder", TrayCommand::OpenFolder, false),
    ("open_settings", TrayCommand::OpenSettings, false),
    ("reload_config", TrayCommand::ReloadConfig, false),
    ("update_action", TrayCommand::UpdateAction, false),
    ("auto_update", TrayCommand::ToggleAutoUpdate, true),
    ("exit", TrayCommand::Exit, false),
];

#[derive(Clone, PartialEq, Eq)]
pub struct TrayState {
    pub recording: bool,
    pub recording_seconds: u64,
    pub paused: bool,
    pub replay: bool,
    pub replay_seconds: u32,
    pub status_text: String,
    pub save_hotkey: Option<String>,
    pub record_hotkey: Option<String>,
    pub pause_hotkey: Option<String>,
    pub codec: VideoCodec,
    pub codec_support: CodecSupport,
    pub quality: Quality,
    pub system_audio: bool,
    pub mic: bool,
    pub audio_tracks: AudioTracks,
    pub game_capture: GameCaptureMode,
    pub game_capture_small_windows: bool,
    pub update_label: String,
    pub update_enabled: bool,
    pub auto_update: bool,
}

pub struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    update_action: MenuItem,
    save_replay: MenuItem,
    record: MenuItem,
    pause: MenuItem,
    replay: MenuItem,
    codec_h264: CheckMenuItem,
    codec_hevc: CheckMenuItem,
    codec_av1: CheckMenuItem,
    quality_low: CheckMenuItem,
    quality_medium: CheckMenuItem,
    quality_high: CheckMenuItem,
    quality_cqp_18: CheckMenuItem,
    quality_cqp_23: CheckMenuItem,
    quality_cqp_28: CheckMenuItem,
    quality_custom: CheckMenuItem,
    audio_system: CheckMenuItem,
    audio_mic: CheckMenuItem,
    audio_mixed: CheckMenuItem,
    audio_separate: CheckMenuItem,
    audio_both: CheckMenuItem,
    game_safe_list: CheckMenuItem,
    game_all_games: CheckMenuItem,
    game_off: CheckMenuItem,
    game_small_windows: CheckMenuItem,
    auto_update: CheckMenuItem,
    checks_dirty: Arc<AtomicBool>,
    idle_icon: Icon,
    recording_icon: Icon,
    replay_icon: Icon,
    shown: Option<TrayState>,
}

impl Tray {
    /// Creates the system tray icon on the message-loop thread, invoking `on_command` on menu clicks.
    pub fn new(
        rgba: &[u8],
        size: u32,
        on_command: impl Fn(TrayCommand) + Send + Sync + 'static,
        on_open: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let item = |id: &str, text: &str, enabled: bool| MenuItem::with_id(id, text, enabled, None);
        let check = |id: &str, text: &str, enabled: bool, checked: bool| CheckMenuItem::with_id(id, text, enabled, checked, None);
        let status = item("status", "SlimFrames", false);
        let update_action = item("update_action", "Check for Updates", true);
        let save_replay = item("save_replay", "Save Replay", false);
        let record = item("record", "Start Recording", true);
        let pause = item("pause", "Pause Recording", false);
        let replay = item("replay", "Start Replay Buffer", true);

        let codec_h264 = check("codec_h264", "H.264 (Best Compatibility)", true, true);
        let codec_hevc = check("codec_hevc", "HEVC (Unavailable)", false, false);
        let codec_av1 = check("codec_av1", "AV1 (Unavailable)", false, false);
        let codec_menu = Submenu::new("Codec", true);
        codec_menu.append_items(&[&codec_h264, &codec_hevc, &codec_av1]).map_err(|e| e.to_string())?;

        let quality_low = check("quality_low", "Low (Compact)", true, false);
        let quality_medium = check("quality_medium", "Medium (Balanced)", true, true);
        let quality_high = check("quality_high", "High (Sharp)", true, false);
        let quality_cqp_18 = check("quality_cqp_18", "Sharp Quality (Near Lossless, CQP 18)", true, false);
        let quality_cqp_23 = check("quality_cqp_23", "Balanced Quality (CQP 23)", true, false);
        let quality_cqp_28 = check("quality_cqp_28", "Small File Size (CQP 28)", true, false);
        let quality_custom = check("quality_custom", "Custom (None)", false, false);
        let quality_edit = item("quality_edit", "Custom in Settings...", true);
        let quality_menu = Submenu::new("Quality", true);
        quality_menu
            .append_items(&[
                &quality_low,
                &quality_medium,
                &quality_high,
                &PredefinedMenuItem::separator(),
                &quality_cqp_18,
                &quality_cqp_23,
                &quality_cqp_28,
                &PredefinedMenuItem::separator(),
                &quality_custom,
                &quality_edit,
            ])
            .map_err(|e| e.to_string())?;

        let audio_system = check("audio_system", "System Audio", true, true);
        let audio_mic = check("audio_mic", "Microphone", true, false);
        let audio_mode_header = item("audio_mode_header", "Track Layout", false);
        let audio_mixed = check("audio_mixed", "Mixed (Single Track)", true, true);
        let audio_separate = check("audio_separate", "Separate Tracks (System / Mic)", true, false);
        let audio_both = check("audio_both", "Mixed + Separate (3 Tracks)", true, false);
        let audio_menu = Submenu::new("Audio", true);
        audio_menu
            .append_items(&[
                &audio_system,
                &audio_mic,
                &PredefinedMenuItem::separator(),
                &audio_mode_header,
                &audio_mixed,
                &audio_separate,
                &audio_both,
            ])
            .map_err(|e| e.to_string())?;

        let game_safe_list = check("game_safe_list", "Fast Game Capture (Safe List)", true, true);
        let game_all_games = check("game_all_games", "Fast Game Capture (All Games)", true, false);
        let game_off = check("game_off", "Off (Windows Capture Only)", true, false);
        let game_small_windows = check("game_small_windows", "Keep Fast Capture in Small Windows", true, true);
        let game_menu = Submenu::new("Game Capture", true);
        game_menu
            .append_items(&[
                &game_safe_list,
                &game_all_games,
                &game_off,
                &PredefinedMenuItem::separator(),
                &game_small_windows,
            ])
            .map_err(|e| e.to_string())?;

        let open_folder = item("open_folder", "Open Output Folder", true);
        let open_settings = item("open_settings", "Settings...", true);
        let reload_config = item("reload_config", "Reload Settings", true);
        let auto_update = check("auto_update", "Auto Update", true, true);
        let exit = item("exit", "Exit", true);

        let menu = Menu::new();
        menu.append_items(&[
            &status,
            &update_action,
            &PredefinedMenuItem::separator(),
            &save_replay,
            &record,
            &pause,
            &PredefinedMenuItem::separator(),
            &replay,
            &PredefinedMenuItem::separator(),
            &codec_menu,
            &quality_menu,
            &audio_menu,
            &game_menu,
            &PredefinedMenuItem::separator(),
            &open_folder,
            &open_settings,
            &reload_config,
            &auto_update,
            &PredefinedMenuItem::separator(),
            &exit,
        ])
        .map_err(|e| e.to_string())?;

        let recording_icon = Icon::from_rgba(rgba.to_vec(), size, size).map_err(|e| e.to_string())?;
        let replay_icon = Icon::from_rgba(translucent(rgba), size, size).map_err(|e| e.to_string())?;
        let idle_icon = Icon::from_rgba(desaturate(rgba), size, size).map_err(|e| e.to_string())?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(true)
            .with_icon(idle_icon.clone())
            .build()
            .map_err(|e| e.to_string())?;

        let checks_dirty = Arc::new(AtomicBool::new(false));
        let dirty = checks_dirty.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if let Some((_, command, is_check)) = ITEMS.iter().find(|(id, _, _)| event.id == MenuId::new(id)) {
                if *is_check {
                    dirty.store(true, Ordering::Release);
                }
                on_command(*command);
            }
        })));
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left | MouseButton::Right,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                on_open();
            }
        }));

        Ok(Self {
            icon,
            status,
            update_action,
            save_replay,
            record,
            pause,
            replay,
            codec_h264,
            codec_hevc,
            codec_av1,
            quality_low,
            quality_medium,
            quality_high,
            quality_cqp_18,
            quality_cqp_23,
            quality_cqp_28,
            quality_custom,
            audio_system,
            audio_mic,
            audio_mixed,
            audio_separate,
            audio_both,
            game_safe_list,
            game_all_games,
            game_off,
            game_small_windows,
            auto_update,
            checks_dirty,
            idle_icon,
            recording_icon,
            replay_icon,
            shown: None,
        })
    }

    pub fn update(&mut self, state: TrayState) {
        let dirty = self.checks_dirty.swap(false, Ordering::AcqRel);
        if self.shown.as_ref() == Some(&state) {
            if dirty {
                self.sync_checks(&state);
            }
            return;
        }
        self.status.set_text(&state.status_text);
        self.update_action.set_text(&state.update_label);
        self.update_action.set_enabled(state.update_enabled);

        self.save_replay.set_text(format_hotkey_label("Save Replay", state.save_hotkey.as_deref()));
        self.save_replay.set_enabled(state.replay);

        let rec_base = if state.recording { "Stop Recording" } else { "Start Recording" };
        self.record.set_text(format_hotkey_label(rec_base, state.record_hotkey.as_deref()));

        let pause_base = if state.paused { "Resume Recording" } else { "Pause Recording" };
        self.pause.set_text(format_hotkey_label(pause_base, state.pause_hotkey.as_deref()));
        self.pause.set_enabled(state.recording);

        self.replay.set_text(if state.replay { "Stop Replay Buffer" } else { "Start Replay Buffer" });

        self.codec_hevc.set_text(if state.codec_support.hevc { "HEVC (Smaller Files)" } else { "HEVC (Unavailable)" });
        self.codec_hevc.set_enabled(state.codec_support.hevc);
        self.codec_av1.set_text(if state.codec_support.av1 { "AV1 (Best Compression)" } else { "AV1 (Unavailable)" });
        self.codec_av1.set_enabled(state.codec_support.av1);

        let custom_text = match state.quality {
            Quality::BitrateKbps(kbps) => format!("Custom {kbps} kbps"),
            Quality::Cqp(qp) if !matches!(qp, 18 | 23 | 28) => format!("Custom CQP {qp}"),
            _ => "Custom (via Settings)".to_owned(),
        };
        self.quality_custom.set_text(custom_text);
        self.game_small_windows.set_enabled(state.game_capture != GameCaptureMode::Off);

        self.sync_checks(&state);

        let (tooltip, icon) = if state.recording {
            let s = state.recording_seconds;
            (format!("SlimFrames - Recording ({:02}:{:02}:{:02})", s / 3600, s / 60 % 60, s % 60), &self.recording_icon)
        } else if state.replay {
            (format!("SlimFrames - Replay ({}s)", state.replay_seconds), &self.replay_icon)
        } else {
            ("SlimFrames - Idle".to_owned(), &self.idle_icon)
        };
        let _ = self.icon.set_tooltip(Some(tooltip));
        let _ = self.icon.set_icon(Some(icon.clone()));
        self.shown = Some(state);
    }

    fn sync_checks(&self, state: &TrayState) {
        self.codec_h264.set_checked(state.codec == VideoCodec::H264);
        self.codec_hevc.set_checked(state.codec == VideoCodec::HEVC);
        self.codec_av1.set_checked(state.codec == VideoCodec::AV1);

        self.quality_low.set_checked(state.quality == Quality::Low);
        self.quality_medium.set_checked(state.quality == Quality::Medium);
        self.quality_high.set_checked(state.quality == Quality::High);
        self.quality_cqp_18.set_checked(state.quality == Quality::Cqp(18));
        self.quality_cqp_23.set_checked(state.quality == Quality::Cqp(23));
        self.quality_cqp_28.set_checked(state.quality == Quality::Cqp(28));
        let is_custom = matches!(state.quality, Quality::BitrateKbps(_))
            || matches!(state.quality, Quality::Cqp(qp) if !matches!(qp, 18 | 23 | 28));
        self.quality_custom.set_checked(is_custom);

        self.audio_system.set_checked(state.system_audio);
        self.audio_mic.set_checked(state.mic);
        self.audio_mixed.set_checked(state.audio_tracks == AudioTracks::Mixed);
        self.audio_separate.set_checked(state.audio_tracks == AudioTracks::Separate);
        self.audio_both.set_checked(state.audio_tracks == AudioTracks::MixedAndSeparate);

        self.game_safe_list.set_checked(state.game_capture == GameCaptureMode::SafeList);
        self.game_all_games.set_checked(state.game_capture == GameCaptureMode::AllGames);
        self.game_off.set_checked(state.game_capture == GameCaptureMode::Off);
        self.game_small_windows.set_checked(state.game_capture_small_windows);
        self.auto_update.set_checked(state.auto_update);
    }
}

fn format_hotkey_label(base: &str, hotkey: Option<&str>) -> String {
    match hotkey {
        Some(hk) => format!("{base} ({hk})"),
        None => base.to_owned(),
    }
}

fn desaturate(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| {
            let l = ((r as u32 * 3 + g as u32 * 6 + b as u32) / 10) as u8;
            [l, l, l, a]
        })
        .collect()
}

fn translucent(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| [r, g, b, a / 2])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_icon_is_grey_with_the_same_alpha() {
        assert_eq!(desaturate(&[255, 0, 0, 200, 10, 10, 10, 0]), [76, 76, 76, 200, 10, 10, 10, 0]);
    }

    #[test]
    fn replay_icon_keeps_color_with_half_alpha() {
        assert_eq!(translucent(&[255, 0, 0, 200, 10, 20, 30, 0]), [255, 0, 0, 100, 10, 20, 30, 0]);
    }
}
