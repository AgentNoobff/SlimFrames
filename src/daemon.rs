//! Headless Windows background daemon with a message-only window, tray icon, global
//! hotkeys, replay buffer, and on-demand MP4 recording.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    KillTimer, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SetTimer, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_ENDSESSION, WM_QUERYENDSESSION, WM_TIMER, WNDCLASSW,
};

use crate::audio::{Input, InputKind, Mixer};
use crate::capture::{RecordConfig, Session, SessionOptions, SourceId, resolve_source};
use crate::config::{self, AudioTracks, Config, GameCaptureMode, Quality, Sound, VideoCodec};
use crate::hotkeys::{Binding, GlobalHotkeys};
use crate::platform::encoder::{Encoder, PendingFile};
use crate::platform::sys;
use crate::tray::{Tray, TrayCommand, TrayState};
use crate::ui::{SettingsSnapshot, UiEvent, UiHandle, UpdateStage, UpdateUiState};
use crate::update_notice::{NoticeAction, NoticePayload, UpdateNotice};
use crate::updater::{self, CheckOutcome, ReleaseInfo};

const WM_APP_WAKE: u32 = WM_APP + 1;
const TIMER_ACTIVE_ID: usize = 1;
const TIMER_UPDATE_ID: usize = 2;
const UPDATE_POLL_SECS: u64 = 60;
const AUTO_UPDATE_COUNTDOWN_SECS: u8 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    SaveReplay,
    ToggleRecording,
    TogglePause,
    ToggleReplay,
}

enum JobOutcome {
    ReplaySaved(Result<PathBuf, String>, bool),
    RecordingSaved(Result<PathBuf, String>),
}

enum DaemonEvent {
    Hotkey(Action),
    Tray(TrayCommand),
    Ui(UiEvent),
    JobDone(JobOutcome),
    UploadComplete(String),
    SessionWake,
    SecondInstance,
    UpdateChecked {
        result: Result<CheckOutcome, String>,
        from_startup: bool,
        manual: bool,
    },
    UpdateStaged {
        tag: String,
        result: Result<PathBuf, String>,
        install_after: bool,
        from_startup: bool,
    },
    NoticeUpdateNow,
    NoticeDismiss,
}

enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available {
        release: ReleaseInfo,
        staged: Option<PathBuf>,
        countdown: Option<u8>,
        dismissed: bool,
    },
    Downloading {
        release: ReleaseInfo,
        dismissed: bool,
    },
    Installing { tag: String },
    Error { message: String },
}

struct PollerCtrl {
    stop: bool,
    check_now: bool,
    manual: bool,
    from_startup: bool,
}

struct UpdatePoller {
    ctrl: Arc<(Mutex<PollerCtrl>, Condvar)>,
    last_check: Arc<Mutex<Option<Instant>>>,
    handle: Option<JoinHandle<()>>,
}

impl UpdatePoller {
    fn start(events: Arc<Mutex<Vec<DaemonEvent>>>, wake: DaemonWake) -> Self {
        let ctrl = Arc::new((
            Mutex::new(PollerCtrl {
                stop: false,
                check_now: true,
                manual: false,
                from_startup: true,
            }),
            Condvar::new(),
        ));
        let last_check: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let ctrl_ref = ctrl.clone();
        let last_ref = last_check.clone();

        let handle = thread::Builder::new()
            .name("github-updater".into())
            .spawn(move || {
                let (lock, cvar) = &*ctrl_ref;
                loop {
                    let (manual, from_startup) = {
                        let mut g = lock.lock().unwrap();
                        while !g.stop && !g.check_now {
                            let (guard, timeout) = cvar.wait_timeout(g, Duration::from_secs(UPDATE_POLL_SECS)).unwrap();
                            g = guard;
                            if timeout.timed_out() && !g.stop {
                                g.check_now = true;
                                break;
                            }
                        }
                        if g.stop {
                            break;
                        }
                        g.check_now = false;
                        let m = std::mem::take(&mut g.manual);
                        let fs = std::mem::take(&mut g.from_startup);
                        (m, fs)
                    };

                    *last_ref.lock().unwrap() = Some(Instant::now());
                    let result = updater::check_latest_release();
                    events.lock().unwrap().push(DaemonEvent::UpdateChecked {
                        result,
                        from_startup,
                        manual,
                    });
                    wake.wake();
                }
            })
            .ok();

        Self { ctrl, last_check, handle }
    }

    fn trigger_check(&self, manual: bool, min_gap: Option<Duration>) {
        if let Some(gap) = min_gap
            && self.last_check.lock().unwrap().is_some_and(|t| t.elapsed() < gap)
        {
            return;
        }
        let (lock, cvar) = &*self.ctrl;
        let mut g = lock.lock().unwrap();
        g.check_now = true;
        g.manual |= manual;
        cvar.notify_all();
    }

    fn stop(&mut self) {
        let (lock, cvar) = &*self.ctrl;
        {
            let mut g = lock.lock().unwrap();
            g.stop = true;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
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
    uploads: crate::uploads::Queue,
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
    update_timer_running: bool,
    update: UpdateState,
    update_poller: UpdatePoller,
    update_notice: Arc<UpdateNotice>,
    tray_open_prompt: Arc<Mutex<Option<NoticePayload>>>,
    update_downloading_guard: Arc<AtomicBool>,
    startup_notice: Option<String>,
    should_exit: bool,
}

pub fn run(updated_tag: Option<String>) -> Result<(), String> {
    sys::ensure_per_monitor_dpi();
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let res = run_inner(updated_tag);
    unsafe { CoUninitialize() };
    res
}

fn run_inner(updated_tag: Option<String>) -> Result<(), String> {
    if !sys::single_instance(config::path()) {
        return Ok(());
    }

    let mut config = Config::load();
    config.ensure_exists();

    let mut startup_notice = None;
    if !config.startup_configured && !cfg!(test) {
        let portable = config::is_portable();
        match sys::install_and_register_startup(portable) {
            Ok(installed_exe) => {
                config.startup_configured = true;
                let _ = config.save();
                let msg = if portable {
                    "Added to Startup apps. SlimFrames will run automatically when you sign in.".to_owned()
                } else {
                    format!(
                        "Added to Startup apps ({}). SlimFrames will run automatically when you sign in.",
                        installed_exe.display()
                    )
                };
                sys::notify(&msg);
                startup_notice = Some(msg);
            }
            Err(e) => {
                sys::flash(&format!("Could not add to Startup apps: {e}"), false);
            }
        }
    }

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

    let update_notice = {
        let events = events.clone();
        let wake = wake.clone();
        Arc::new(UpdateNotice::new(move |action| {
            let ev = match action {
                NoticeAction::UpdateNow => DaemonEvent::NoticeUpdateNow,
                NoticeAction::Dismiss => DaemonEvent::NoticeDismiss,
            };
            events.lock().unwrap().push(ev);
            wake.wake();
        }))
    };

    let update_poller = UpdatePoller::start(events.clone(), wake.clone());
    let tray_open_prompt: Arc<Mutex<Option<NoticePayload>>> = Arc::new(Mutex::new(None));

    let tray = {
        let events = events.clone();
        let wake = wake.clone();
        let prompt_ref = tray_open_prompt.clone();
        let notice_ref = update_notice.clone();
        let ctrl_ref = update_poller.ctrl.clone();
        let last_ref = update_poller.last_check.clone();
        Tray::new(
            crate::ICON_RGBA,
            64,
            move |cmd| {
                events.lock().unwrap().push(DaemonEvent::Tray(cmd));
                wake.wake();
            },
            move || {
                if let Some(payload) = prompt_ref.lock().unwrap().clone() {
                    notice_ref.show(payload);
                }
                let stale = last_ref.lock().unwrap().is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
                if stale {
                    let (lock, cvar) = &*ctrl_ref;
                    let mut g = lock.lock().unwrap();
                    g.check_now = true;
                    cvar.notify_all();
                }
            },
        )?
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
    let uploads = {
        let wake = wake.clone();
        let events = events.clone();
        crate::uploads::Queue::new(move |copy| {
            if let Some(url) = copy {
                events.lock().unwrap().push(DaemonEvent::UploadComplete(url));
            }
            wake.wake();
        })
    };
    let mut daemon = Daemon {
        uploads,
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
        update_timer_running: false,
        update: UpdateState::Checking,
        update_poller,
        update_notice,
        tray_open_prompt,
        update_downloading_guard: Arc::new(AtomicBool::new(false)),
        startup_notice: startup_notice.clone(),
        should_exit: false,
    };

    let failed_hotkeys = daemon.bind_hotkeys();
    if !failed_hotkeys.is_empty() {
        daemon.flash(&format!("Hotkey conflict: {}", failed_hotkeys.join(", ")), false);
    } else if daemon.hotkeys.is_none() {
        daemon.flash("Global hotkeys unavailable", false);
    }
    match (updated_tag, startup_notice.is_some()) {
        (Some(tag), true) => daemon.flash(&format!("Updated to SlimFrames {tag} · Added to Startup apps"), true),
        (Some(tag), false) => daemon.flash(&format!("Updated to SlimFrames {tag}"), true),
        (None, true) => daemon.flash("Added to Startup apps · runs automatically", true),
        (None, false) => {}
    }

    for path in crate::uploads::take_deferred(&daemon.config.uploads) {
        daemon.uploads.submit(Some(path), &daemon.config.uploads);
    }
    daemon.open_or_focus_settings();
    if daemon.config.auto_replay {
        daemon.start_replay(false);
    }
    daemon.sync_tray_and_timer();

    let mut perf = std::env::var_os("SLIMFRAMES_PERF_LOG")
        .and_then(|path| std::fs::OpenOptions::new().append(true).create(true).open(path).ok());
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        let update_tick = msg.message == WM_TIMER && msg.wParam.0 == TIMER_UPDATE_ID;
        if msg.message == WM_APP_WAKE || (msg.message == WM_TIMER && msg.wParam.0 == TIMER_ACTIVE_ID) || update_tick {
            daemon.process_events(update_tick);
            if msg.message == WM_TIMER && msg.wParam.0 == TIMER_ACTIVE_ID
                && let Some(log) = perf.as_mut()
                && let RecState::Active { session, .. } = &daemon.rec
                && let Some(sample) = session.shared.performance_sample()
            {
                use std::io::Write;
                let _ = writeln!(log, "{sample}");
            }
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

    fn process_events(&mut self, update_tick: bool) {
        self.poll_saving();
        self.check_active_session();
        self.reap_finished_jobs();
        self.maybe_reload_config();
        if update_tick {
            self.tick_update_countdown();
        }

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
                DaemonEvent::UploadComplete(link) => {
                    let copied = crate::uploads::copy_link(self.hwnd.0 as isize, &link);
                    self.flash(if copied { "Upload complete · Link copied" } else { "Upload complete · Copy link in Uploads" }, copied);
                }
                DaemonEvent::JobDone(outcome) => self.handle_job_done(outcome),
                DaemonEvent::SessionWake => self.check_active_session(),
                DaemonEvent::SecondInstance => self.open_or_focus_settings(),
                DaemonEvent::UpdateChecked { result, from_startup, manual } => {
                    self.handle_update_checked(result, from_startup, manual);
                }
                DaemonEvent::UpdateStaged { tag, result, install_after, from_startup } => {
                    self.handle_update_staged(&tag, result, install_after, from_startup);
                }
                DaemonEvent::NoticeUpdateNow => self.install_update_now(),
                DaemonEvent::NoticeDismiss => self.dismiss_update_notice(),
            }
        }

        self.maybe_resume_pending_auto_update();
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
            TrayCommand::UpdateAction => match &self.update {
                UpdateState::Available { .. } | UpdateState::Error { .. } => self.install_update_now(),
                _ => self.request_manual_update_check(),
            },
            TrayCommand::ToggleAutoUpdate => {
                let next = !self.config.auto_update;
                let msg = if next { "Auto update on" } else { "Auto update off" }.to_owned();
                self.apply_tray_setting(|c| c.auto_update = next, msg);
                self.on_auto_update_toggled();
            }
            TrayCommand::Exit => self.should_exit = true,
        }
    }

    fn open_or_focus_settings(&mut self) {
        self.update_poller.trigger_check(false, Some(Duration::from_secs(10)));
        if let Some(ui) = &self.ui {
            ui.focus();
            return;
        }
        self.cached_monitor_handle = resolve_probe_monitor_handle(&self.config.source);
        if config::path().is_some_and(|p| p.with_file_name("uploads.dat").exists()) {
            self.uploads.start();
        }
        let snap = self.settings_snapshot(None);
        self.startup_notice = None;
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
            UiEvent::CancelUpload(id) => self.uploads.cancel(id),
            UiEvent::TestUpload(settings) => self.uploads.submit(None, &settings),
            UiEvent::OpenOutputFolder => sys::open_folder(&self.config.output_dir),
            UiEvent::CheckForUpdates => self.request_manual_update_check(),
            UiEvent::InstallUpdateNow => self.install_update_now(),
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
        self.startup_notice = None;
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
                if self.config.auto_update != prev.auto_update {
                    self.on_auto_update_toggled();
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

    fn current_status_text(&self, rec_secs: u64) -> String {
        let recording = self.is_recording();
        let replay = self.is_replaying();
        let paused = self.is_paused();
        let active_codec = match &self.rec {
            RecState::Active { session, .. } => session.shared.active_codec.lock().unwrap().unwrap_or(self.config.codec),
            _ => self.config.codec,
        };
        if let RecState::Active { session, .. } = &self.rec {
            let res = self.config.resolution.label();
            let fps = self.config.fps;
            let codec = active_codec.label();
            match (recording, paused, replay) {
                (true, true, _) => format!("Paused · {:02}:{:02} ({res}{fps} {codec})", rec_secs / 60, rec_secs % 60),
                (true, false, _) => format!("Recording · {:02}:{:02} ({res}{fps} {codec})", rec_secs / 60, rec_secs % 60),
                (false, _, true) => {
                    let backend = session.shared.encoder.read().unwrap().as_ref()
                        .map(|enc| enc.active_backend().label()).unwrap_or("Auto");
                    format!("Replay Buffer · {}s ({res}{fps} {codec}) · {} / {backend}", self.config.replay_seconds, session.shared.route())
                }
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
            uploads: self.uploads.snapshot(),
            config: self.config.clone(),
            probe_report,
            recording_locked: self.is_recording(),
            hotkey_error,
            startup_notice: self.startup_notice.clone(),
            update: self.update_ui_state(),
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
            Action::SaveReplay => self.save_replay(via_hotkey),
            Action::ToggleRecording => {
                let recording = self.is_recording();
                if recording {
                    self.stop_recording();
                } else {
                    self.start_recording();
                }
                if via_hotkey && recording != self.is_recording() {
                    self.config.sounds.play(if recording { Sound::RecordingStopped } else { Sound::RecordingStarted });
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
                let replaying = self.is_replaying();
                if replaying {
                    self.stop_replay();
                } else {
                    self.start_replay(true);
                }
                if via_hotkey && replaying != self.is_replaying() {
                    self.config.sounds.play(if replaying { Sound::BufferStopped } else { Sound::BufferStarted });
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
                if let Some(enc) = shared.encoder.read().unwrap().as_ref() {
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

    fn save_replay(&mut self, via_hotkey: bool) {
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
            events.lock().unwrap().push(DaemonEvent::JobDone(JobOutcome::ReplaySaved(result, via_hotkey)));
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
        // Drain and release the hardware encoder before a settings restart opens the next one.
        if let Some(file) = encoder.and_then(Encoder::finish) {
            self.spawn_job(move || {
                let _ = file.finish();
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
            JobOutcome::ReplaySaved(Ok(path), via_hotkey) => {
                if via_hotkey {
                    self.config.sounds.play(Sound::ReplaySaved);
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.flash(&format!("Saved {name}"), true);
                self.toast(&format!("Replay saved: {}", path.display()));
                if self.config.uploads.replays {
                    self.uploads.submit(Some(path), &self.config.uploads);
                }
            }
            JobOutcome::ReplaySaved(Err(e), _) => {
                self.flash(&format!("Replay save failed: {e}"), false);
            }
            JobOutcome::RecordingSaved(Ok(path)) => {
                // A save can complete between the initial poll and draining events.
                self.poll_saving();
                if self.config.last_recording.as_deref() == Some(path.as_path()) {
                    self.config.last_recording = None;
                    let _ = self.config.save();
                    self.config_mtime = config_mtime();
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.flash(&format!("Saved {name}"), false);
                self.toast(&format!("Recording saved: {}", path.display()));
                if self.config.uploads.recordings {
                    self.uploads.submit(Some(path), &self.config.uploads);
                }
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

    fn request_manual_update_check(&mut self) {
        if matches!(self.update, UpdateState::Downloading { .. } | UpdateState::Installing { .. }) {
            return;
        }
        if let UpdateState::Available { release, .. } = &self.update {
            let tag = release.tag.clone();
            if let Some(payload) = self.build_notice_payload() {
                self.update_notice.show(payload);
            }
            self.flash(&format!("Update {tag} is available"), true);
            return;
        }
        self.update = UpdateState::Checking;
        self.update_poller.trigger_check(true, None);
    }

    fn handle_update_checked(&mut self, result: Result<CheckOutcome, String>, from_startup: bool, manual: bool) {
        match result {
            Ok(CheckOutcome::UpToDate { .. }) => {
                if !matches!(self.update, UpdateState::Downloading { .. } | UpdateState::Installing { .. }) {
                    self.update = UpdateState::UpToDate;
                    if manual {
                        self.flash(&format!("SlimFrames v{} is up to date", updater::current_version_str()), false);
                    }
                }
            }
            Ok(CheckOutcome::UpdateAvailable(release)) => {
                let same_tag = match &self.update {
                    UpdateState::Available { release: cur, .. }
                    | UpdateState::Downloading { release: cur, .. } => cur.tag == release.tag,
                    UpdateState::Installing { tag } => *tag == release.tag,
                    _ => false,
                };
                if same_tag {
                    if manual && let Some(payload) = self.build_notice_payload() {
                        self.update_notice.show(payload);
                    }
                    return;
                }

                if self.config.auto_update {
                    if from_startup {
                        self.flash(&format!("Updating to SlimFrames {}...", release.tag), false);
                        self.start_download(release, true, true, false);
                    } else {
                        self.start_download(release, true, false, false);
                        if let Some(payload) = self.build_notice_payload() {
                            self.update_notice.show(payload);
                        }
                    }
                } else {
                    self.update = UpdateState::Available {
                        release,
                        staged: None,
                        countdown: None,
                        dismissed: false,
                    };
                    if let Some(payload) = self.build_notice_payload() {
                        self.update_notice.show(payload);
                    }
                }
            }
            Err(message) => {
                let keep_existing = matches!(
                    self.update,
                    UpdateState::Available { .. } | UpdateState::Downloading { .. } | UpdateState::Installing { .. }
                );
                if !keep_existing {
                    self.update = UpdateState::Error { message: message.clone() };
                    if manual {
                        self.flash(&format!("Update check failed: {message}"), false);
                    }
                }
            }
        }
    }

    fn start_download(&mut self, release: ReleaseInfo, install_after: bool, from_startup: bool, dismissed: bool) {
        if self.update_downloading_guard.swap(true, Ordering::AcqRel) {
            return;
        }
        let tag = release.tag.clone();
        self.update = UpdateState::Downloading {
            release: release.clone(),
            dismissed,
        };
        let events = self.events.clone();
        let wake = self.wake.clone();
        let guard = self.update_downloading_guard.clone();
        self.spawn_job(move || {
            let result = updater::download_and_stage(&release);
            guard.store(false, Ordering::Release);
            events.lock().unwrap().push(DaemonEvent::UpdateStaged {
                tag,
                result,
                install_after,
                from_startup,
            });
            wake.wake();
        });
    }

    fn handle_update_staged(&mut self, tag: &str, result: Result<PathBuf, String>, install_after: bool, from_startup: bool) {
        let (release, dismissed) = match std::mem::replace(&mut self.update, UpdateState::Idle) {
            UpdateState::Downloading { release, dismissed, .. } if release.tag == tag => (release, dismissed),
            other => {
                self.update = other;
                return;
            }
        };

        match result {
            Ok(staged) => {
                let busy = self.is_recording() || matches!(self.rec, RecState::Saving(_));
                if install_after && !dismissed && from_startup && !busy {
                    self.update = UpdateState::Available {
                        release,
                        staged: Some(staged.clone()),
                        countdown: None,
                        dismissed: false,
                    };
                    self.perform_update(&staged, tag);
                    return;
                }

                let countdown = if install_after && !dismissed && !busy {
                    Some(AUTO_UPDATE_COUNTDOWN_SECS)
                } else {
                    None
                };
                self.update = UpdateState::Available {
                    release,
                    staged: Some(staged),
                    countdown,
                    dismissed,
                };
                if !dismissed && let Some(payload) = self.build_notice_payload() {
                    self.update_notice.show(payload);
                }
            }
            Err(message) => {
                self.update = UpdateState::Available {
                    release,
                    staged: None,
                    countdown: None,
                    dismissed,
                };
                if !from_startup || !dismissed {
                    self.flash(&format!("Update download failed: {message}"), false);
                }
                if !dismissed && let Some(payload) = self.build_notice_payload() {
                    self.update_notice.show(payload);
                }
            }
        }
    }

    fn install_update_now(&mut self) {
        if self.is_recording() || matches!(self.rec, RecState::Saving(_)) {
            self.flash("Stop recording before installing update", false);
            if let UpdateState::Available { countdown, dismissed, .. } = &mut self.update {
                *countdown = None;
                *dismissed = false;
            }
            if let Some(payload) = self.build_notice_payload() {
                self.update_notice.show(payload);
            }
            return;
        }

        match &mut self.update {
            UpdateState::Available { release, staged: Some(staged), .. } => {
                let staged = staged.clone();
                let tag = release.tag.clone();
                self.perform_update(&staged, &tag);
            }
            UpdateState::Available { release, staged: None, .. } => {
                let release = release.clone();
                self.start_download(release, true, true, false);
                if let Some(payload) = self.build_notice_payload() {
                    self.update_notice.show(payload);
                }
            }
            UpdateState::Error { .. } => self.request_manual_update_check(),
            _ => {}
        }
    }

    fn dismiss_update_notice(&mut self) {
        match &mut self.update {
            UpdateState::Available { countdown, dismissed, .. } => {
                *countdown = None;
                *dismissed = true;
            }
            UpdateState::Downloading { dismissed, .. } => {
                *dismissed = true;
            }
            _ => {}
        }
    }

    fn on_auto_update_toggled(&mut self) {
        let busy = self.is_recording() || matches!(self.rec, RecState::Saving(_));
        if self.config.auto_update {
            let mut show_notice = false;
            let mut download_release = None;
            match &mut self.update {
                UpdateState::Available { staged: Some(_), countdown, dismissed, .. } => {
                    *dismissed = false;
                    if !busy {
                        *countdown = Some(AUTO_UPDATE_COUNTDOWN_SECS);
                        show_notice = true;
                    }
                }
                UpdateState::Available { release, staged: None, .. } => {
                    download_release = Some(release.clone());
                }
                _ => {}
            }
            if let Some(release) = download_release {
                self.start_download(release, true, false, false);
            } else if show_notice && let Some(payload) = self.build_notice_payload() {
                self.update_notice.show(payload);
            }
        } else {
            let mut updated = false;
            if let UpdateState::Available { countdown, .. } = &mut self.update {
                *countdown = None;
                updated = true;
            }
            if updated && let Some(payload) = self.build_notice_payload() {
                self.update_notice.update_if_visible(payload);
            }
        }
    }

    fn tick_update_countdown(&mut self) {
        let busy = self.is_recording() || matches!(self.rec, RecState::Saving(_));
        let mut trigger_install: Option<(PathBuf, String)> = None;
        if let UpdateState::Available { release, staged, countdown, dismissed } = &mut self.update {
            if let Some(rem) = countdown {
                if !self.config.auto_update || *dismissed {
                    *countdown = None;
                } else if busy {
                    *countdown = None;
                } else if *rem <= 1 {
                    if let Some(path) = staged.clone() {
                        *countdown = None;
                        trigger_install = Some((path, release.tag.clone()));
                    }
                } else {
                    *rem -= 1;
                }
            }
        }
        if let Some((path, tag)) = trigger_install {
            self.perform_update(&path, &tag);
        } else if let Some(payload) = self.build_notice_payload() {
            self.update_notice.update_if_visible(payload);
        }
    }

    fn maybe_resume_pending_auto_update(&mut self) {
        if !self.config.auto_update || self.is_recording() || matches!(self.rec, RecState::Saving(_)) {
            return;
        }
        let mut started = false;
        if let UpdateState::Available { staged: Some(_), countdown, dismissed, .. } = &mut self.update
            && countdown.is_none()
            && !*dismissed
        {
            *countdown = Some(5);
            started = true;
        }
        if started && let Some(payload) = self.build_notice_payload() {
            self.update_notice.show(payload);
        }
    }

    fn perform_update(&mut self, staged: &Path, tag: &str) {
        let prev = std::mem::replace(&mut self.update, UpdateState::Installing { tag: tag.to_owned() });
        self.update_notice.close();
        match updater::launch_apply_helper(staged, tag) {
            Ok(()) => {
                self.flash(&format!("Updating to SlimFrames {tag}..."), false);
                self.should_exit = true;
            }
            Err(err) => {
                self.update = match prev {
                    UpdateState::Available { release, staged, .. } => UpdateState::Available {
                        release,
                        staged,
                        countdown: None,
                        dismissed: false,
                    },
                    _ => UpdateState::Error { message: err.clone() },
                };
                self.flash(&format!("Update failed: {err}"), false);
                if let Some(payload) = self.build_notice_payload() {
                    self.update_notice.show(payload);
                }
            }
        }
    }

    fn build_notice_payload(&self) -> Option<NoticePayload> {
        let busy = self.is_recording() || matches!(self.rec, RecState::Saving(_));
        let cur = updater::current_version_str();
        match &self.update {
            UpdateState::Available { release, countdown, .. } => {
                let title = format!("SlimFrames {} Available", release.tag);
                let body = if busy {
                    format!("Downloaded {} (you are on v{cur}). Will install once recording stops.", release.tag)
                } else if let Some(secs) = countdown {
                    format!("New GitHub release ready. Updating automatically in {secs}s...")
                } else {
                    format!("A new release is out on GitHub (you are on v{cur}).")
                };
                Some(NoticePayload {
                    title,
                    body,
                    primary_label: if busy { "Waiting...".into() } else { "Update Now".into() },
                    primary_enabled: !busy,
                    secondary_label: if countdown.is_some() { "Later".into() } else { "Dismiss".into() },
                })
            }
            UpdateState::Downloading { release, .. } => Some(NoticePayload {
                title: format!("SlimFrames {} Available", release.tag),
                body: format!("Downloading and verifying release from GitHub (current v{cur})..."),
                primary_label: "Downloading...".into(),
                primary_enabled: false,
                secondary_label: "Dismiss".into(),
            }),
            _ => None,
        }
    }

    fn tray_prompt_payload(&self) -> Option<NoticePayload> {
        match &self.update {
            UpdateState::Available { .. } => self.build_notice_payload(),
            _ => None,
        }
    }

    fn tray_update_item(&self) -> (String, bool) {
        let cur = updater::current_version_str();
        let busy = self.is_recording() || matches!(self.rec, RecState::Saving(_));
        match &self.update {
            UpdateState::Idle | UpdateState::UpToDate => (format!("Check for Updates (v{cur})"), true),
            UpdateState::Checking => (format!("Checking for Updates (v{cur})..."), false),
            UpdateState::Available { release, .. } => {
                if busy {
                    (format!("Update {} Ready (Stop Recording First)", release.tag), false)
                } else {
                    (format!("Update Available: {} (Click to Update)", release.tag), true)
                }
            }
            UpdateState::Downloading { release, .. } => (format!("Downloading {}...", release.tag), false),
            UpdateState::Installing { tag } => (format!("Installing {tag}..."), false),
            UpdateState::Error { .. } => (format!("Update Check Failed - Retry (v{cur})"), true),
        }
    }

    fn update_ui_state(&self) -> UpdateUiState {
        let busy = self.is_recording() || matches!(self.rec, RecState::Saving(_));
        let stage = match &self.update {
            UpdateState::Idle => UpdateStage::Idle,
            UpdateState::Checking => UpdateStage::Checking,
            UpdateState::UpToDate => UpdateStage::UpToDate,
            UpdateState::Available { release, countdown, .. } => {
                if busy {
                    UpdateStage::WaitingForRecording { tag: release.tag.clone() }
                } else {
                    UpdateStage::Available {
                        tag: release.tag.clone(),
                        countdown_secs: *countdown,
                    }
                }
            }
            UpdateState::Downloading { release, .. } => UpdateStage::Downloading { tag: release.tag.clone() },
            UpdateState::Installing { tag } => UpdateStage::Installing { tag: tag.clone() },
            UpdateState::Error { message, .. } => UpdateStage::Error { message: message.clone() },
        };
        UpdateUiState {
            current_version: updater::current_version_str().to_owned(),
            stage,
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

        let countdown_active = matches!(self.update, UpdateState::Available { countdown: Some(_), .. });
        if countdown_active && !self.update_timer_running {
            let _ = unsafe { SetTimer(Some(self.hwnd), TIMER_UPDATE_ID, 1000, None) };
            self.update_timer_running = true;
        } else if !countdown_active && self.update_timer_running {
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_UPDATE_ID) };
            self.update_timer_running = false;
        }

        *self.tray_open_prompt.lock().unwrap() = self.tray_prompt_payload();

        let recording = self.is_recording();
        let replay = self.is_replaying();
        let paused = self.is_paused();
        let recording_seconds = match &self.rec {
            RecState::Active { session, recording: true, .. } => session.shared.outputs.lock().unwrap().recorded().as_secs(),
            _ => 0,
        };
        let status_text = self.current_status_text(recording_seconds);
        let (update_label, update_enabled) = self.tray_update_item();
        let probe_report = crate::platform::encoder::current_probe_report(
            self.cached_monitor_handle,
            self.config.encoder_backend,
            self.config.encoder_gpu,
            self.config.codec,
            self.config.intel_fast_encode,
        );

        self.tray.update(TrayState {
            recording,
            recording_seconds,
            paused,
            replay,
            replay_seconds: self.config.replay_seconds,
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
            update_label,
            update_enabled,
            auto_update: self.config.auto_update,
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
        self.update_poller.stop();
        self.update_notice.close();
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
        if self.update_timer_running {
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_UPDATE_ID) };
            self.update_timer_running = false;
        }
        let _ = self.config.save();
        self.config_mtime = config_mtime();
        let mut deferred = Vec::new();
        if let Some(path) = finish_on_exit(std::mem::replace(&mut self.rec, RecState::Idle)) {
            if self.config.last_recording.as_deref() == Some(path.as_path()) {
                self.config.last_recording = None;
                let _ = self.config.save();
                self.config_mtime = config_mtime();
            }
            if self.config.uploads.recordings {
                deferred.push(path);
            }
        }
        for mut job in self.jobs.drain(..) {
            job.join();
        }
        // Saves can finish after the message loop has stopped. Hand off only files
        // which have never entered the upload queue, once, on the next launch.
        for event in self.events.lock().unwrap().drain(..) {
            match event {
                DaemonEvent::JobDone(JobOutcome::ReplaySaved(Ok(path), _)) if self.config.uploads.replays => deferred.push(path),
                DaemonEvent::JobDone(JobOutcome::RecordingSaved(Ok(path))) if self.config.uploads.recordings => deferred.push(path),
                _ => {}
            }
        }
        deferred.sort();
        deferred.dedup();
        crate::uploads::defer(&self.config.uploads, deferred);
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
    let class = sys::DAEMON_CLASS;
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
            &sys::instance_name(config::path()),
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
