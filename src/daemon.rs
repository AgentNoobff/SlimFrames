//! Headless Windows background daemon with a message-only window, tray icon, global
//! hotkeys, replay buffer, and on-demand MP4 recording.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    KillTimer, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SetTimer, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_ENDSESSION, WM_QUERYENDSESSION, WM_TIMER, WNDCLASSW,
};
use windows::core::w;

use crate::audio::{Input, InputKind, Mixer};
use crate::capture::{RecordConfig, Session, SessionOptions, SourceId, resolve_source};
use crate::config::{self, AudioTracks, Config, GameCaptureMode, Quality, VideoCodec};
use crate::hotkeys::{Binding, GlobalHotkeys};
use crate::platform::encoder::{Encoder, PendingFile};
use crate::platform::sys;
use crate::tray::{Tray, TrayCommand, TrayState};
use crate::ui::{SettingsSnapshot, UiEvent, UiHandle};

const WM_APP_WAKE: u32 = WM_APP + 1;
const TIMER_ACTIVE_ID: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    SaveReplay,
    ToggleRecording,
    TogglePause,
    ToggleReplay,
}

enum JobOutcome {
    ReplaySaved(Result<PathBuf, String>),
    RecordingSaved(Result<PathBuf, String>),
}

enum DaemonEvent {
    Hotkey(Action),
    Tray(TrayCommand),
    Ui(UiEvent),
    JobDone(JobOutcome),
    SessionWake,
    SecondInstance,
}

#[derive(Clone)]
struct DaemonWake(isize);

impl DaemonWake {
    fn wake(&self) {
        if self.0 != 0 {
            let _ = unsafe { PostMessageW(Some(HWND(self.0 as *mut _)), WM_APP_WAKE, WPARAM(0), LPARAM(0)) };
        }
    }
}

enum RecState {
    Idle,
    Active {
        session: Session,
        _audio: Vec<Input>,
        _mixer: Option<Mixer>,
        recording: bool,
        replay: bool,
    },
    Saving(Receiver<Result<PathBuf, String>>),
}

struct JobHandle {
    handle: Option<JoinHandle<()>>,
}

impl JobHandle {
    fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn join(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct Daemon {
    hwnd: HWND,
    wake: DaemonWake,
    config: Config,
    config_mtime: Option<SystemTime>,
    events: Arc<Mutex<Vec<DaemonEvent>>>,
    rec: RecState,
    tray: Tray,
    hotkeys: Option<GlobalHotkeys>,
    bound_actions: Arc<Mutex<Vec<Action>>>,
    jobs: Vec<JobHandle>,
    named: HashSet<PathBuf>,
    ui: Option<UiHandle>,
    last_ui_snapshot: Option<SettingsSnapshot>,
    cached_monitor_handle: Option<isize>,
    hotkey_capture_active: bool,
    timer_running: bool,
    should_exit: bool,
}

pub fn run() -> Result<(), String> {
    sys::ensure_per_monitor_dpi();
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let res = run_inner();
    unsafe { CoUninitialize() };
    res
}

fn run_inner() -> Result<(), String> {
    if !sys::single_instance(config::path()) {
        return Ok(());
    }

    let mut config = Config::load();
    config.ensure_exists();

    if config::first_instance() {
        recover_last_recording(&mut config);
    }

    let hwnd = create_message_window()?;
    let wake = DaemonWake(hwnd.0 as isize);
    let events: Arc<Mutex<Vec<DaemonEvent>>> = Arc::new(Mutex::new(Vec::new()));

    let monitor_handle = resolve_source(&config.source).ok().and_then(|s| match s.id {
        SourceId::Monitor(h) => Some(h),
        SourceId::Window(_) => None,
    });
    {
        let events = events.clone();
        let wake = wake.clone();
        crate::platform::encoder::probe_encoders_early(monitor_handle, move || {
            events.lock().unwrap().push(DaemonEvent::SessionWake);
            wake.wake();
        });
    }

    let tray = {
        let events = events.clone();
        let wake = wake.clone();
        Tray::new(crate::ICON_RGBA, 64, move |cmd| {
            events.lock().unwrap().push(DaemonEvent::Tray(cmd));
            wake.wake();
        })?
    };

    {
        let events = events.clone();
        let wake = wake.clone();
        sys::on_show_request(move || {
            events.lock().unwrap().push(DaemonEvent::SecondInstance);
            wake.wake();
        });
    }

    let bound_actions: Arc<Mutex<Vec<Action>>> = Arc::new(Mutex::new(Vec::new()));
    let hotkeys = {
        let events = events.clone();
        let wake = wake.clone();
        let bound_actions = bound_actions.clone();
        GlobalHotkeys::new(move |idx| {
            let action = bound_actions.lock().unwrap().get(idx).copied();
            if let Some(action) = action {
                events.lock().unwrap().push(DaemonEvent::Hotkey(action));
                wake.wake();
            }
        })
        .ok()
    };

    let cached_monitor_handle = monitor_handle.or_else(|| resolve_probe_monitor_handle(&config.source));
    let mut daemon = Daemon {
        hwnd,
        wake,
        config,
        config_mtime: config_mtime(),
        events,
        rec: RecState::Idle,
        tray,
        hotkeys,
        bound_actions,
        jobs: Vec::new(),
        named: HashSet::new(),
        ui: None,
        last_ui_snapshot: None,
        cached_monitor_handle,
        hotkey_capture_active: false,
        timer_running: false,
        should_exit: false,
    };

    let failed_hotkeys = daemon.bind_hotkeys();
    if !failed_hotkeys.is_empty() {
        daemon.flash(&format!("Hotkey conflict: {}", failed_hotkeys.join(", ")), false);
    } else if daemon.hotkeys.is_none() {
        daemon.flash("Global hotkeys unavailable", false);
    }

    if daemon.config.auto_replay {
        daemon.start_replay(false);
    }
    daemon.sync_tray_and_timer();

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if msg.message == WM_APP_WAKE || (msg.message == WM_TIMER && msg.wParam.0 == TIMER_ACTIVE_ID) {
            daemon.process_events();
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if daemon.should_exit {
            unsafe { PostQuitMessage(0) };
        }
    }

    daemon.shutdown();
    let _ = unsafe { DestroyWindow(hwnd) };
    Ok(())
}

impl Daemon {
    fn flash(&self, text: &str, on: bool) {
        if self.config.flash_hud {
            sys::flash(text, on);
        }
    }

    fn toast(&self, text: &str) {
        if self.config.toast_notifications {
            sys::notify(text);
        }
    }

    fn bind_hotkeys(&mut self) -> Vec<String> {
        let mut bindings = Vec::new();
        let mut actions = Vec::new();
        let mut push = |id: &'static str, text: &Option<String>, action: Action| {
            let Some(text) = text.clone().filter(|t| !t.trim().is_empty()) else { return };
            if bindings.iter().any(|b: &Binding| b.text.eq_ignore_ascii_case(&text)) {
                return;
            }
            bindings.push(Binding { id, text });
            actions.push(action);
        };
        push("save_replay", &self.config.hotkeys.save_replay, Action::SaveReplay);
        push("record", &self.config.hotkeys.record, Action::ToggleRecording);
        push("pause", &self.config.hotkeys.pause, Action::TogglePause);
        push("replay", &self.config.hotkeys.replay, Action::ToggleReplay);

        *self.bound_actions.lock().unwrap() = actions;
        match &mut self.hotkeys {
            Some(hk) => hk.bind(&bindings),
            None => Vec::new(),
        }
    }

    fn is_recording(&self) -> bool {
        matches!(self.rec, RecState::Active { recording: true, .. })
    }

    fn is_replaying(&self) -> bool {
        matches!(self.rec, RecState::Active { replay: true, .. })
    }

    fn is_paused(&self) -> bool {
        let RecState::Active { session, recording: true, .. } = &self.rec else { return false };
        session.shared.outputs.lock().unwrap().file_paused()
    }

    fn process_events(&mut self) {
        self.poll_saving();
        self.check_active_session();
        self.reap_finished_jobs();
        self.maybe_reload_config();

        let pending: Vec<DaemonEvent> = self.events.lock().unwrap().drain(..).collect();
        for ev in pending {
            match ev {
                DaemonEvent::Hotkey(action) => {
                    if !self.hotkey_capture_active {
                        self.handle_action(action, true);
                    }
                }
                DaemonEvent::Tray(cmd) => self.handle_tray(cmd),
                DaemonEvent::Ui(ev) => self.handle_ui(ev),
                DaemonEvent::JobDone(outcome) => self.handle_job_done(outcome),
                DaemonEvent::SessionWake => self.check_active_session(),
                DaemonEvent::SecondInstance => self.open_or_focus_settings(),
            }
        }

        self.sync_tray_and_timer();
    }

    fn handle_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::SaveReplay => self.handle_action(Action::SaveReplay, false),
            TrayCommand::ToggleRecording => self.handle_action(Action::ToggleRecording, false),
            TrayCommand::TogglePause => self.handle_action(Action::TogglePause, false),
            TrayCommand::ToggleReplay => self.handle_action(Action::ToggleReplay, false),
            TrayCommand::SetCodec(codec) => {
                let probe = crate::platform::encoder::current_probe_report(
                    self.cached_monitor_handle,
                    self.config.encoder_backend,
                    self.config.encoder_gpu,
                    codec,
                    self.config.intel_fast_encode,
                );
                if codec != VideoCodec::H264 && !probe.codecs.supports(codec) {
                    self.flash(&format!("{} encoder unavailable on this GPU", codec.label()), false);
                    return;
                }
                self.apply_tray_setting(|c| c.codec = codec, format!("Codec {}", codec.label()));
            }
            TrayCommand::SetQuality(quality) => {
                self.apply_tray_setting(|c| c.quality = quality, quality_label(quality));
            }
            TrayCommand::ToggleSystemAudio => {
                let next = !self.config.system_audio;
                let msg = if next { "System audio on" } else { "System audio off" }.to_owned();
                self.apply_tray_setting(|c| c.system_audio = next, msg);
            }
            TrayCommand::ToggleMic => {
                let next = !self.config.mic;
                let msg = if next { "Microphone on" } else { "Microphone off" }.to_owned();
                self.apply_tray_setting(|c| c.mic = next, msg);
            }
            TrayCommand::SetAudioTracks(tracks) => {
                let msg = match tracks {
                    AudioTracks::Mixed => "Audio tracks Mixed",
                    AudioTracks::Separate => "Audio tracks Separate",
                    AudioTracks::MixedAndSeparate => "Audio tracks Mixed + Separate",
                }
                .to_owned();
                self.apply_tray_setting(|c| c.audio_tracks = tracks, msg);
            }
            TrayCommand::SetGameCapture(mode) => {
                let msg = match mode {
                    GameCaptureMode::SafeList => "Game capture Safe List",
                    GameCaptureMode::AllGames => "Game capture All Games",
                    GameCaptureMode::Off => "Game capture Off",
                }
                .to_owned();
                self.apply_tray_setting(|c| c.game_capture = mode, msg);
            }
            TrayCommand::ToggleSmallWindowCapture => {
                let next = !self.config.game_capture_small_windows;
                let msg = if next {
                    "Keep fast capture in small windows"
                } else {
                    "Switch small windows to screen capture"
                }
                .to_owned();
                self.apply_tray_setting(|c| c.game_capture_small_windows = next, msg);
            }
            TrayCommand::OpenFolder => sys::open_folder(&self.config.output_dir),
            TrayCommand::OpenSettings => self.open_or_focus_settings(),
            TrayCommand::ReloadConfig => self.reload_config(),
            TrayCommand::Exit => self.should_exit = true,
        }
    }

    fn open_or_focus_settings(&mut self) {
        if let Some(ui) = &self.ui {
            ui.focus();
            return;
        }
        self.cached_monitor_handle = resolve_probe_monitor_handle(&self.config.source);
        let snap = self.settings_snapshot(None);
        let events = self.events.clone();
        let wake = self.wake.clone();
        let wake_ev = wake.clone();
        match UiHandle::open(
            snap.clone(),
            move |ev| {
                events.lock().unwrap().push(DaemonEvent::Ui(ev));
            },
            move || wake_ev.wake(),
        ) {
            Ok(handle) => {
                self.last_ui_snapshot = Some(snap);
                self.ui = Some(handle);
            }
            Err(e) => {
                self.flash(&format!("Could not open Settings: {e}"), false);
            }
        }
    }

    fn handle_ui(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Closed => {
                if self.hotkey_capture_active {
                    self.hotkey_capture_active = false;
                    let _ = self.bind_hotkeys();
                }
                if let Some(ui) = self.ui.take() {
                    ui.join();
                }
                self.last_ui_snapshot = None;
            }
            UiEvent::OpenOutputFolder => sys::open_folder(&self.config.output_dir),
            UiEvent::SetHotkeyCapture(active) => {
                if self.hotkey_capture_active == active {
                    return;
                }
                self.hotkey_capture_active = active;
                if active {
                    if let Some(hk) = &mut self.hotkeys {
                        hk.unbind();
                    }
                    self.bound_actions.lock().unwrap().clear();
                } else {
                    let failed = self.bind_hotkeys();
                    let hotkey_err = if !failed.is_empty() {
                        let msg = format!("Hotkey conflict: {}", failed.join(", "));
                        self.flash(&msg, false);
                        Some(msg)
                    } else {
                        None
                    };
                    let snap = self.settings_snapshot(hotkey_err);
                    if let Some(ui) = &self.ui {
                        ui.sync(snap.clone());
                    }
                    self.last_ui_snapshot = Some(snap);
                }
            }
            UiEvent::ApplyConfig(mut next) => {
                next.last_recording = self.config.last_recording.clone();
                let session_changed = next.session_changed(&self.config);
                if session_changed && self.is_recording() {
                    self.flash("Stop recording before changing video, audio, or source settings", false);
                    let snap = self.settings_snapshot(None);
                    if let Some(ui) = &self.ui {
                        ui.sync(snap.clone());
                    }
                    self.last_ui_snapshot = Some(snap);
                    return;
                }
                let prev = std::mem::replace(&mut self.config, next);
                if self.config == prev {
                    return;
                }
                if self.config.source != prev.source {
                    self.cached_monitor_handle = resolve_probe_monitor_handle(&self.config.source);
                }
                let _ = self.config.save();
                self.config_mtime = config_mtime();

                let mut hotkey_err = None;
                if !self.hotkey_capture_active && self.config.hotkeys != prev.hotkeys {
                    let failed = self.bind_hotkeys();
                    if !failed.is_empty() {
                        let msg = format!("Hotkey conflict: {}", failed.join(", "));
                        self.flash(&msg, false);
                        hotkey_err = Some(msg);
                    }
                }

                if self.is_replaying() && session_changed {
                    self.stop_idle_session();
                    self.start_replay(false);
                } else if let RecState::Active { session, replay: true, .. } = &self.rec
                    && self.config.replay_seconds != prev.replay_seconds
                {
                    session.shared.outputs.lock().unwrap().set_replay(Some(self.config.replay_seconds));
                }

                let snap = self.settings_snapshot(hotkey_err);
                if let Some(ui) = &self.ui {
                    ui.sync(snap.clone());
                }
                self.last_ui_snapshot = Some(snap);
            }
        }
    }

    fn current_status_text(&self) -> String {
        let recording = self.is_recording();
        let replay = self.is_replaying();
        let paused = self.is_paused();
        let active_codec = match &self.rec {
            RecState::Active { session, .. } => session.shared.active_codec.lock().unwrap().unwrap_or(self.config.codec),
            _ => self.config.codec,
        };
        if let RecState::Active { session, .. } = &self.rec {
            let outputs = session.shared.outputs.lock().unwrap();
            let rec_secs = outputs.recorded().as_secs();
            drop(outputs);
            let res = self.config.resolution.label();
            let fps = self.config.fps;
            let codec = active_codec.label();
            match (recording, paused, replay) {
                (true, true, _) => format!("Paused · {:02}:{:02} ({res}{fps} {codec})", rec_secs / 60, rec_secs % 60),
                (true, false, _) => format!("Recording · {:02}:{:02} ({res}{fps} {codec})", rec_secs / 60, rec_secs % 60),
                (false, _, true) => format!("Replay Buffer · {}s ({res}{fps} {codec})", self.config.replay_seconds),
                _ => "Starting...".into(),
            }
        } else if matches!(self.rec, RecState::Saving(_)) {
            "Saving recording...".into()
        } else {
            "Idle".into()
        }
    }

    fn settings_snapshot_with(&self, probe_report: crate::platform::encoder::EncoderProbeReport, hotkey_error: Option<String>) -> SettingsSnapshot {
        SettingsSnapshot {
            config: self.config.clone(),
            probe_report,
            recording_locked: self.is_recording(),
            hotkey_error,
        }
    }

    fn settings_snapshot(&self, hotkey_error: Option<String>) -> SettingsSnapshot {
        let probe_report = crate::platform::encoder::current_probe_report(
            self.cached_monitor_handle,
            self.config.encoder_backend,
            self.config.encoder_gpu,
            self.config.codec,
            self.config.intel_fast_encode,
        );
        self.settings_snapshot_with(probe_report, hotkey_error)
    }

    fn apply_tray_setting(&mut self, update: impl FnOnce(&mut Config), message: String) {
        if self.is_recording() {
            self.flash("Stop recording before changing video or audio settings", false);
            return;
        }
        let prev = self.config.clone();
        update(&mut self.config);
        if self.config == prev {
            return;
        }
        if self.config.source != prev.source {
            self.cached_monitor_handle = resolve_probe_monitor_handle(&self.config.source);
        }
        let _ = self.config.save();
        self.config_mtime = config_mtime();
        if self.is_replaying() && self.config.session_changed(&prev) {
            self.stop_idle_session();
            self.start_replay(false);
        }
        self.flash(&message, self.is_replaying());
    }

    fn handle_action(&mut self, action: Action, via_hotkey: bool) {
        match action {
            Action::SaveReplay => self.save_replay(),
            Action::ToggleRecording => {
                if self.is_recording() {
                    self.stop_recording();
                } else {
                    self.start_recording();
                }
            }
            Action::TogglePause => {
                let RecState::Active { session, recording: true, .. } = &self.rec else { return };
                let mut outputs = session.shared.outputs.lock().unwrap();
                let next = !outputs.file_paused();
                outputs.set_file_paused(next);
                drop(outputs);
                if via_hotkey || self.config.flash_hud {
                    self.flash(if next { "Recording paused" } else { "Recording resumed" }, !next);
                }
            }
            Action::ToggleReplay => {
                if self.is_replaying() {
                    self.stop_replay();
                } else {
                    self.start_replay(true);
                }
            }
        }
    }

    fn start_session(&mut self) -> bool {
        match self.rec {
            RecState::Active { .. } => return true,
            RecState::Saving(_) => {
                self.flash("Finishing previous recording...", false);
                return false;
            }
            RecState::Idle => {}
        }

        let source = match resolve_source(&self.config.source) {
            Ok(s) => s,
            Err(e) => {
                self.flash(&format!("Capture source error: {e}"), false);
                return false;
            }
        };

        let (audio_inputs, audio_tracks) = build_audio_plan(&self.config);
        let shared_inputs: Vec<_> = audio_inputs.iter().map(|i| i.shared.clone()).collect();
        let track_count = audio_tracks.len();

        let opts = SessionOptions {
            source: source.id,
            fps: self.config.fps,
            cursor: self.config.cursor,
            cfr: self.config.cfr,
            game_priority: self.config.game_priority,
            game_capture: self.config.game_capture,
            game_capture_small_windows: self.config.game_capture_small_windows,
            game_capture_apps: self.config.game_capture_apps.clone(),
            opengl_capture_mode: self.config.opengl_capture_mode,
            record: Some(RecordConfig {
                codec: self.config.codec,
                quality: self.config.quality,
                resolution: self.config.resolution,
                keyframe_interval: self.config.keyframe_interval,
                stretch_16_9: self.config.stretch_16_9,
                audio_tracks: track_count,
                region: self.config.region,
                qsv_low_power: self.config.intel_fast_encode,
                encoder_backend: self.config.encoder_backend,
                encoder_preset: self.config.encoder_preset,
                encoder_gpu: self.config.encoder_gpu,
            }),
        };

        let wake = self.wake.clone();
        let events = self.events.clone();
        let on_end: crate::platform::capture::WakeCallback = Arc::new(move || {
            events.lock().unwrap().push(DaemonEvent::SessionWake);
            wake.wake();
        });

        let session = match Session::start(opts, Some(on_end)) {
            Ok(s) => s,
            Err(e) => {
                self.flash(&format!("Could not start capture: {e}"), false);
                return false;
            }
        };

        let mixer = (!audio_tracks.is_empty()).then(|| {
            let shared = session.shared.clone();
            Mixer::start(shared_inputs, audio_tracks, shared.encoder_ready.clone(), shared.clock.clone(), move |track, pcm| {
                if let Some(enc) = shared.encoder.lock().unwrap().as_ref() {
                    enc.push_audio(track, pcm);
                }
            })
        });

        self.rec = RecState::Active {
            session,
            _audio: audio_inputs,
            _mixer: mixer,
            recording: false,
            replay: false,
        };
        true
    }

    fn start_replay(&mut self, show_flash: bool) {
        self.maybe_reload_config();
        if !self.start_session() {
            return;
        }
        let RecState::Active { session, replay, .. } = &mut self.rec else { return };
        session.shared.outputs.lock().unwrap().set_replay(Some(self.config.replay_seconds));
        *replay = true;
        if show_flash {
            self.flash(&format!("Replay buffer active ({}s)", self.config.replay_seconds), true);
        }
    }

    fn stop_replay(&mut self) {
        let RecState::Active { session, recording, replay, .. } = &mut self.rec else { return };
        *replay = false;
        if !*recording {
            self.stop_idle_session();
        } else {
            session.shared.outputs.lock().unwrap().set_replay(None);
        }
        self.flash("Replay buffer stopped", false);
    }

    fn save_replay(&mut self) {
        let RecState::Active { session, replay: true, .. } = &self.rec else {
            self.flash("Replay buffer is off", false);
            return;
        };
        let replay = match session.shared.outputs.lock().unwrap().replay() {
            Ok(r) => r,
            Err(e) => {
                self.flash(&format!("Replay unavailable: {e}"), false);
                return;
            }
        };
        let path = new_output(&self.config.output_dir, Some("Replay"), "mp4", &mut self.named);
        let events = self.events.clone();
        let wake = self.wake.clone();
        self.spawn_job(move || {
            let _bg = sys::BackgroundThreadGuard::new();
            let result = std::fs::create_dir_all(path.parent().unwrap_or(&path))
                .map_err(|e| e.to_string())
                .and_then(|()| replay.save(path));
            events.lock().unwrap().push(DaemonEvent::JobDone(JobOutcome::ReplaySaved(result)));
            wake.wake();
        });
    }

    fn start_recording(&mut self) {
        self.maybe_reload_config();
        if let Err(e) = std::fs::create_dir_all(&self.config.output_dir) {
            self.flash(&format!("Output folder error: {e}"), false);
            return;
        }
        if !self.start_session() {
            return;
        }
        let RecState::Active { session, recording, .. } = &mut self.rec else { return };
        let path = new_output(&self.config.output_dir, None, "mp4", &mut self.named);
        session.shared.outputs.lock().unwrap().start_file(path.clone());
        *recording = true;
        self.config.last_recording = Some(path);
        let _ = self.config.save();
        self.config_mtime = config_mtime();
        self.flash("Recording started", true);
    }

    fn stop_recording(&mut self) {
        let RecState::Active { session, recording, replay, .. } = &mut self.rec else { return };
        if !*recording {
            return;
        }
        *recording = false;
        if *replay {
            let file = session.shared.outputs.lock().unwrap().take_file();
            let events = self.events.clone();
            let wake = self.wake.clone();
            self.flash("Saving recording...", false);
            self.spawn_job(move || {
                let result = match file.map(PendingFile::finish) {
                    Some(r) => r,
                    None => Err("no frames were captured".into()),
                };
                events.lock().unwrap().push(DaemonEvent::JobDone(JobOutcome::RecordingSaved(result)));
                wake.wake();
            });
            return;
        }

        let RecState::Active { session, _audio, _mixer, .. } = std::mem::replace(&mut self.rec, RecState::Idle) else {
            return;
        };
        self.flash("Saving recording...", false);
        self.finish_active_recording(session, _audio, _mixer, None, "no frames were captured");
    }

    fn stop_idle_session(&mut self) {
        let RecState::Active { session, _audio, _mixer, .. } = std::mem::replace(&mut self.rec, RecState::Idle) else {
            return;
        };
        let (encoder, _) = stop_session_io(session, _audio, _mixer);
        if let Some(encoder) = encoder {
            self.spawn_job(move || {
                let _ = encoder.finish().map(PendingFile::finish);
            });
        }
    }

    fn finish_active_recording(
        &mut self,
        session: Session,
        audio: Vec<Input>,
        mixer: Option<Mixer>,
        prior_err: Option<String>,
        fallback_msg: &'static str,
    ) {
        let (encoder, stop_error) = stop_session_io(session, audio, mixer);
        let err_msg = prior_err.or(stop_error);
        let (tx, rx) = mpsc::channel();
        let events = self.events.clone();
        let wake = self.wake.clone();
        thread::spawn(move || {
            let result = match encoder.map(Encoder::finish) {
                Some(Some(file)) => file.finish(),
                _ => Err(err_msg.unwrap_or_else(|| fallback_msg.into())),
            };
            let _ = tx.send(result.clone());
            events.lock().unwrap().push(DaemonEvent::JobDone(JobOutcome::RecordingSaved(result)));
            wake.wake();
        });
        self.rec = RecState::Saving(rx);
    }

    fn poll_saving(&mut self) {
        let RecState::Saving(rx) = &self.rec else { return };
        match rx.try_recv() {
            Ok(_) | Err(mpsc::TryRecvError::Disconnected) => {
                self.rec = RecState::Idle;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn check_active_session(&mut self) {
        let (fallback, failed, finished) = match &self.rec {
            RecState::Active { session, .. } => {
                let fallback = session.shared.fallback_notice.lock().unwrap().take();
                let outputs = session.shared.outputs.lock().unwrap();
                let err = outputs.encoder_error().map(str::to_owned).or_else(|| {
                    outputs.failed().then(|| "recording write error".to_owned())
                });
                drop(outputs);
                (fallback, err, session.is_finished())
            }
            _ => return,
        };

        if let Some(notice) = fallback {
            self.flash(&notice, false);
        }

        if failed.is_none() && !finished {
            return;
        }

        let RecState::Active { session, _audio, _mixer, recording, .. } = std::mem::replace(&mut self.rec, RecState::Idle) else {
            return;
        };

        if recording {
            self.finish_active_recording(session, _audio, _mixer, failed, "capture ended");
        } else {
            let (encoder, stop_error) = stop_session_io(session, _audio, _mixer);
            let err_msg = failed.or(stop_error);
            if let Some(encoder) = encoder {
                self.spawn_job(move || {
                    let _ = encoder.finish().map(PendingFile::finish);
                });
            }
            self.flash(&err_msg.unwrap_or_else(|| "Capture source closed".into()), false);
        }
    }

    fn handle_job_done(&mut self, outcome: JobOutcome) {
        match outcome {
            JobOutcome::ReplaySaved(Ok(path)) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.flash(&format!("Saved {name}"), true);
                self.toast(&format!("Replay saved: {}", path.display()));
            }
            JobOutcome::ReplaySaved(Err(e)) => {
                self.flash(&format!("Replay save failed: {e}"), false);
            }
            JobOutcome::RecordingSaved(Ok(path)) => {
                if self.config.last_recording.as_deref() == Some(path.as_path()) {
                    self.config.last_recording = None;
                    let _ = self.config.save();
                    self.config_mtime = config_mtime();
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.flash(&format!("Saved {name}"), false);
                self.toast(&format!("Recording saved: {}", path.display()));
            }
            JobOutcome::RecordingSaved(Err(e)) => {
                self.flash(&format!("Recording failed: {e}"), false);
            }
        }
    }

    fn maybe_reload_config(&mut self) {
        let mtime = config_mtime();
        if mtime.is_some() && mtime != self.config_mtime && !self.is_recording() {
            self.reload_config();
        }
    }

    fn reload_config(&mut self) {
        self.config_mtime = config_mtime();
        let mut next = Config::load();
        next.last_recording = self.config.last_recording.clone();
        let session_changed = next.session_changed(&self.config);
        let recording = self.is_recording();
        let replaying = self.is_replaying();

        if session_changed && recording {
            self.flash("Stop recording before applying video/audio changes", false);
            return;
        }

        self.config = next;
        self.cached_monitor_handle = resolve_probe_monitor_handle(&self.config.source);
        let failed = self.bind_hotkeys();
        if !failed.is_empty() {
            self.flash(&format!("Hotkey conflict: {}", failed.join(", ")), false);
            return;
        }

        if replaying && session_changed {
            self.stop_idle_session();
            self.start_replay(false);
            self.flash("Settings reloaded (replay restarted)", true);
        } else if let RecState::Active { session, replay: true, .. } = &self.rec {
            session.shared.outputs.lock().unwrap().set_replay(Some(self.config.replay_seconds));
            self.flash("Settings reloaded", true);
        } else {
            self.flash("Settings reloaded", false);
        }
    }

    fn spawn_job(&mut self, f: impl FnOnce() + Send + 'static) {
        let handle = thread::spawn(f);
        self.jobs.push(JobHandle { handle: Some(handle) });
    }

    fn reap_finished_jobs(&mut self) {
        let mut i = 0;
        while i < self.jobs.len() {
            if self.jobs[i].is_finished() {
                self.jobs.swap_remove(i).join();
            } else {
                i += 1;
            }
        }
    }

    fn sync_tray_and_timer(&mut self) {
        let active = matches!(self.rec, RecState::Active { .. });
        if active && !self.timer_running {
            let _ = unsafe { SetTimer(Some(self.hwnd), TIMER_ACTIVE_ID, 1000, None) };
            self.timer_running = true;
        } else if !active && self.timer_running {
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_ACTIVE_ID) };
            self.timer_running = false;
        }

        let recording = self.is_recording();
        let replay = self.is_replaying();
        let paused = self.is_paused();
        let status_text = self.current_status_text();
        let probe_report = crate::platform::encoder::current_probe_report(
            self.cached_monitor_handle,
            self.config.encoder_backend,
            self.config.encoder_gpu,
            self.config.codec,
            self.config.intel_fast_encode,
        );

        self.tray.update(TrayState {
            recording,
            paused,
            replay,
            status_text,
            save_hotkey: self.config.hotkeys.save_replay.clone(),
            record_hotkey: self.config.hotkeys.record.clone(),
            pause_hotkey: self.config.hotkeys.pause.clone(),
            codec: self.config.codec,
            codec_support: probe_report.codecs,
            quality: self.config.quality,
            system_audio: self.config.system_audio,
            mic: self.config.mic,
            audio_tracks: self.config.audio_tracks,
            game_capture: self.config.game_capture,
            game_capture_small_windows: self.config.game_capture_small_windows,
        });

        if let Some(ui) = &self.ui {
            let snap = self.settings_snapshot_with(probe_report, None);
            if self.last_ui_snapshot.as_ref() != Some(&snap) {
                ui.sync(snap.clone());
                self.last_ui_snapshot = Some(snap);
            }
        }
    }

    fn shutdown(&mut self) {
        if let Some(ui) = self.ui.take() {
            ui.close();
        }
        sys::stop_show_requests();
        if let Some(mut hk) = self.hotkeys.take() {
            hk.unbind();
        }
        if self.timer_running {
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_ACTIVE_ID) };
            self.timer_running = false;
        }
        let _ = self.config.save();
        self.config_mtime = config_mtime();
        if let Some(path) = finish_on_exit(std::mem::replace(&mut self.rec, RecState::Idle)) {
            if self.config.last_recording.as_deref() == Some(path.as_path()) {
                self.config.last_recording = None;
                let _ = self.config.save();
                self.config_mtime = config_mtime();
            }
        }
        for mut job in self.jobs.drain(..) {
            job.join();
        }
    }
}

fn build_audio_plan(config: &Config) -> (Vec<Input>, Vec<Vec<usize>>) {
    let mut inputs = Vec::new();
    let sys_idx = config.system_audio.then(|| {
        let idx = inputs.len();
        inputs.push(Input::start(InputKind::System, config.system_device.clone(), config.system_volume));
        idx
    });
    let mic_idx = config.mic.then(|| {
        let idx = inputs.len();
        inputs.push(Input::start(InputKind::Microphone, config.mic_device.clone(), config.mic_volume));
        idx
    });
    let tracks = match (sys_idx, mic_idx, config.audio_tracks) {
        (None, None, _) => Vec::new(),
        (Some(s), None, _) => vec![vec![s]],
        (None, Some(m), _) => vec![vec![m]],
        (Some(s), Some(m), AudioTracks::Mixed) => vec![vec![s, m]],
        (Some(s), Some(m), AudioTracks::Separate) => vec![vec![s], vec![m]],
        (Some(s), Some(m), AudioTracks::MixedAndSeparate) => vec![vec![s, m], vec![s], vec![m]],
    };
    (inputs, tracks)
}

fn quality_label(quality: Quality) -> String {
    match quality {
        Quality::Low => "Quality Low".into(),
        Quality::Medium => "Quality Medium".into(),
        Quality::High => "Quality High".into(),
        Quality::BitrateKbps(kbps) => format!("Bitrate {kbps} kbps"),
        Quality::Cqp(qp) => format!("Quality CQP {qp}"),
    }
}

fn stop_session_io(session: Session, audio: Vec<Input>, mixer: Option<Mixer>) -> (Option<Encoder>, Option<String>) {
    drop(mixer);
    drop(audio);
    session.stop()
}

fn config_mtime() -> Option<SystemTime> {
    config::path().and_then(|p| std::fs::metadata(p).ok()?.modified().ok())
}

fn finish_on_exit(rec: RecState) -> Option<PathBuf> {
    match rec {
        RecState::Active { session, _audio, _mixer, .. } => {
            drop(_mixer);
            drop(_audio);
            let (encoder, _) = session.stop();
            encoder?.finish()?.finish().ok()
        }
        RecState::Saving(rx) => rx.recv_timeout(Duration::from_secs(10)).ok()?.ok(),
        RecState::Idle => None,
    }
}

fn recover_last_recording(config: &mut Config) {
    let Some(path) = config.last_recording.take() else { return };
    let _ = config.save();
    match crate::mp4::repair(&path) {
        Ok(true) => {
            if config.flash_hud {
                sys::flash("Recovered interrupted recording", false);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            config.last_recording = Some(path);
        }
        _ => {}
    }
}

fn new_output(dir: &Path, prefix: Option<&str>, ext: &str, named: &mut HashSet<PathBuf>) -> PathBuf {
    let time = time_stamp(sys::local_time());
    let stem = prefix.map_or_else(|| time.clone(), |p| format!("{p} {time}"));
    unused_name(dir, &stem, ext, named)
}

fn time_stamp([year, month, day, hour, minute, second]: [u32; 6]) -> String {
    format!("{year:04}-{month:02}-{day:02} {hour:02}-{minute:02}-{second:02}")
}

fn unused_name(dir: &Path, stem: &str, ext: &str, named: &mut HashSet<PathBuf>) -> PathBuf {
    let path = (1..)
        .map(|n| dir.join(if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") }))
        .find(|p| !named.contains(p) && !p.exists())
        .expect("an unused name");
    named.insert(path.clone());
    path
}

fn create_message_window() -> Result<HWND, String> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let class = w!("SlimFramesDaemonWindow");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(daemon_wnd_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            None,
            WINDOW_STYLE(0),
            0, 0, 0, 0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )
    }
    .map_err(|e| e.to_string())
}

unsafe extern "system" fn daemon_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION if wparam.0 != 0 => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn resolve_probe_monitor_handle(source: &config::SourceTarget) -> Option<isize> {
    let monitors = crate::platform::capture::list_monitors();
    match source {
        config::SourceTarget::PrimaryMonitor => monitors.first().map(|m| m.hmonitor),
        config::SourceTarget::Monitor { index } => monitors.get(*index).or_else(|| monitors.first()).map(|m| m.hmonitor),
        config::SourceTarget::Window { .. } => monitors.first().map(|m| m.hmonitor),
    }
}
