//! On-demand native Settings window running on its own Win32 STA thread.

mod overlay;
mod pages;
mod renderer;
mod sharing;
mod source_ui;
pub(crate) mod theme;
mod widgets;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetCursorPos, GetMessageW, GetWindowLongPtrW, HICON, IDC_ARROW, IDC_HAND, IDC_IBEAM,
    IMAGE_ICON, KillTimer, LR_DEFAULTSIZE, LR_SHARED, LoadCursorW, LoadImageW, MINMAXINFO, MSG,
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_RESTORE, SW_SHOW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    SPI_GETWHEELSCROLLLINES, SystemParametersInfoW, WHEEL_DELTA, WM_APP, WM_CHAR, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SIZE,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSW, WS_EX_NOREDIRECTIONBITMAP,
    WS_OVERLAPPEDWINDOW,
};
use windows::core::{PCWSTR, w};

use pages::{LayoutResult, PageView, SourceTabMode, render_ui};
use renderer::Renderer;
use theme::{NavTab, Palette, apply_window_chrome};
use widgets::{
    CursorKind, DropdownId, HitBox, HotkeySlot, QualityModeChoice, SliderId, TextBoxState,
    TextKey, UiAction, clipboard_read_text, contains,
};

use crate::config::{
    self, Config, EncoderBackend, MAX_BITRATE_KBPS, MAX_CQP, MAX_VOLUME, MIN_BITRATE_KBPS,
    MIN_CQP, Quality, Region, SourceTarget, VideoCodec,
};
use crate::platform::audio::{self, AudioDeviceInfo};
use crate::platform::capture::{self, MonitorInfo, WindowInfo};
use crate::platform::encoder::{EncoderProbeReport, current_probe_report};
use crate::platform::hook::{self, DetectedGamesReport};
use crate::platform::hotkeys;
use crate::platform::sys;

const WM_APP_SYNC: u32 = WM_APP + 10;
const WM_APP_FOCUS: u32 = WM_APP + 11;

const TIMER_CARET_ID: usize = 2;
const TIMER_DEBOUNCE_ID: usize = 3;

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum UpdateStage {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available { tag: String, countdown_secs: Option<u8> },
    Downloading { tag: String },
    WaitingForRecording { tag: String },
    Installing { tag: String },
    Error { message: String },
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct UpdateUiState {
    pub current_version: String,
    pub stage: UpdateStage,
}

#[derive(Clone, PartialEq)]
pub struct SettingsSnapshot {
    pub uploads: Arc<Vec<crate::uploads::Row>>,
    pub config: Config,
    pub probe_report: EncoderProbeReport,
    pub recording_locked: bool,
    pub hotkey_error: Option<String>,
    pub startup_notice: Option<String>,
    pub update: UpdateUiState,
}

pub enum UiEvent {
    CancelUpload(u64),
    TestUpload(crate::uploads::Settings),
    ApplyConfig(Config),
    SetHotkeyCapture(bool),
    OpenOutputFolder,
    CheckForUpdates,
    InstallUpdateNow,
    Closed,
}

pub struct UiHandle {
    hwnd: isize,
    pending_sync: Arc<Mutex<Option<SettingsSnapshot>>>,
    thread: Option<JoinHandle<()>>,
}

impl UiHandle {
    pub fn open(
        initial: SettingsSnapshot,
        on_event: impl Fn(UiEvent) + Send + Sync + 'static,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let pending_sync = Arc::new(Mutex::new(Some(initial)));
        let (tx, rx) = mpsc::channel::<Result<isize, String>>();
        let sync_ref = pending_sync.clone();

        let thread = thread::Builder::new()
            .name("settings-ui".into())
            .spawn(move || {
                run_ui_thread(sync_ref, tx, on_event, wake);
            })
            .map_err(|e| e.to_string())?;

        match rx.recv() {
            Ok(Ok(hwnd)) => Ok(Self { hwnd, pending_sync, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("settings window failed to start".into())
            }
        }
    }

    pub fn sync(&self, snapshot: SettingsSnapshot) {
        *self.pending_sync.lock().unwrap() = Some(snapshot);
        if self.hwnd != 0 {
            let _ = unsafe { PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_APP_SYNC, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn focus(&self) {
        if self.hwnd != 0 {
            let _ = unsafe { PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_APP_FOCUS, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn join(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    pub fn close(mut self) {
        if self.hwnd != 0 {
            let _ = unsafe { PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct WindowState {
    sharing: sharing::Panel,
    hwnd: HWND,
    renderer: Renderer,
    palette: Palette,
    snapshot: SettingsSnapshot,
    draft: Config,
    pending_sync: Arc<Mutex<Option<SettingsSnapshot>>>,
    on_event: Box<dyn Fn(UiEvent) + Send + Sync>,
    wake: Box<dyn Fn() + Send + Sync>,

    active_tab: NavTab,
    source_mode: SourceTabMode,
    monitors: Vec<MonitorInfo>,
    windows: Vec<WindowInfo>,
    playback_devices: Vec<AudioDeviceInfo>,
    mic_devices: Vec<AudioDeviceInfo>,

    focused_text: Option<TextKey>,
    caret_visible: bool,
    search_box: TextBoxState,
    replay_sec_box: TextBoxState,
    fps_box: TextBoxState,
    bitrate_box: TextBoxState,
    reg_x_box: TextBoxState,
    reg_y_box: TextBoxState,
    reg_w_box: TextBoxState,
    reg_h_box: TextBoxState,
    win_filter_box: TextBoxState,
    win_match_box: TextBoxState,
    app_add_box: TextBoxState,
    game_scan: Option<(usize, DetectedGamesReport)>,

    capturing_hotkey: Option<HotkeySlot>,
    just_captured_hotkey: bool,
    open_dropdown: Option<(DropdownId, D2D_RECT_F)>,
    active_slider: Option<(SliderId, D2D_RECT_F)>,
    hovered_id: Option<u64>,
    tracking_leave: bool,

    scroll_y: f32,
    wheel_frames: VecDeque<f32>,
    toggle_anims: HashMap<u64, (bool, f32)>,
    last_frame: Option<Instant>,
    caret_timer: bool,
    debounce_deadline: Option<Instant>,
    banner: Option<(String, bool, Instant)>,
    update_banner_dismissed: bool,

    layout: Option<LayoutResult>,
}

fn run_ui_thread(
    pending_sync: Arc<Mutex<Option<SettingsSnapshot>>>,
    ready: mpsc::Sender<Result<isize, String>>,
    on_event: impl Fn(UiEvent) + Send + Sync + 'static,
    wake: impl Fn() + Send + Sync + 'static,
) {
    sys::ensure_per_monitor_dpi();
    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();

    let init_snap = pending_sync.lock().unwrap().take().unwrap_or_else(|| SettingsSnapshot {
        uploads: Default::default(),
        config: Config::default(),
        probe_report: EncoderProbeReport::default(),
        recording_locked: false,
        hotkey_error: None,
        startup_notice: None,
        update: UpdateUiState {
            current_version: crate::updater::current_version_str().to_owned(),
            stage: UpdateStage::Idle,
        },
    });

    let res = create_settings_window(init_snap, pending_sync, Box::new(on_event), Box::new(wake));
    match res {
        Ok(mut boxed_state) => {
            let hwnd = boxed_state.hwnd;
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw mut *boxed_state).cast::<()>() as isize);
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            let _ = ready.send(Ok(hwnd.0 as isize));

            let mut msg = MSG::default();
            loop {
                if boxed_state.last_frame.is_some() {
                    // Wake for input even while DXGI is waiting for the next refresh.
                    let handles = [*boxed_state.renderer.frame_ready];
                    let wait = unsafe {
                        MsgWaitForMultipleObjectsEx(Some(&handles), 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
                    };
                    if wait.0 != WAIT_OBJECT_0.0 + handles.len() as u32 {
                        boxed_state.step_animations();
                        boxed_state.render();
                    }
                    if !unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        continue;
                    }
                    if msg.message == WM_QUIT {
                        break;
                    }
                } else if unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 <= 0 {
                    break;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            (boxed_state.on_event)(UiEvent::Closed);
            (boxed_state.wake)();
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }

    if com_ok {
        unsafe { CoUninitialize() };
    }
}

fn create_settings_window(
    initial: SettingsSnapshot,
    pending_sync: Arc<Mutex<Option<SettingsSnapshot>>>,
    on_event: Box<dyn Fn(UiEvent) + Send + Sync>,
    wake: Box<dyn Fn() + Send + Sync>,
) -> Result<Box<WindowState>, String> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let class = w!("SlimFramesSettingsWindow");
    let icon = unsafe {
        LoadImageW(
            Some(instance.into()),
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
    }
    .ok()
    .map(|h| HICON(h.0));

    let wc = WNDCLASSW {
        lpfnWndProc: Some(settings_wnd_proc),
        hInstance: instance.into(),
        hIcon: icon.unwrap_or_default(),
        lpszClassName: class,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    // Center on cursor monitor work area
    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let mon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(mon, &mut mi) };
    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    let _ = unsafe { windows::Win32::UI::HiDpi::GetDpiForMonitor(mon, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = dpi_x.max(96) as f32 / 96.0;
    let win_w = (840.0 * scale).round() as i32;
    let win_h = (632.0 * scale).round() as i32;
    let work = mi.rcWork;
    let x = work.left + ((work.right - work.left - win_w) / 2).max(0);
    let y = work.top + ((work.bottom - work.top - win_h) / 2).max(0);

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            class,
            w!("SlimFrames Settings"),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .map_err(|e| e.to_string())?;

    let dark = !sys::system_uses_light_theme();
    let palette = Palette::new(dark);
    apply_window_chrome(hwnd, dark, &palette);

    let mut rc = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
    let cw = (rc.right - rc.left).max(1) as u32;
    let ch = (rc.bottom - rc.top).max(1) as u32;
    let renderer = Renderer::new(hwnd, cw, ch, dpi).map_err(|e| e.to_string())?;

    let draft = initial.config.clone();
    let source_mode = match draft.source {
        SourceTarget::Window { .. } => SourceTabMode::Window,
        _ => SourceTabMode::Display,
    };

    let sharing = sharing::Panel::default();
    sharing.set_hwnd(hwnd);

    let initial_banner = initial
        .startup_notice
        .clone()
        .map(|msg| (msg, false, Instant::now() + Duration::from_secs(16)));

    let mut st = Box::new(WindowState {
        sharing,
        hwnd,
        renderer,
        palette,
        snapshot: initial,
        draft,
        pending_sync,
        on_event,
        wake,
        active_tab: NavTab::General,
        source_mode,
        monitors: capture::list_monitors(),
        windows: capture::list_windows(true),
        playback_devices: audio::list_devices(crate::audio::InputKind::System),
        mic_devices: audio::list_devices(crate::audio::InputKind::Microphone),
        focused_text: None,
        caret_visible: true,
        search_box: TextBoxState::default(),
        replay_sec_box: TextBoxState::default(),
        fps_box: TextBoxState::default(),
        bitrate_box: TextBoxState::default(),
        reg_x_box: TextBoxState::default(),
        reg_y_box: TextBoxState::default(),
        reg_w_box: TextBoxState::default(),
        reg_h_box: TextBoxState::default(),
        win_filter_box: TextBoxState::default(),
        win_match_box: TextBoxState::default(),
        app_add_box: TextBoxState::default(),
        game_scan: None,
        capturing_hotkey: None,
        just_captured_hotkey: false,
        open_dropdown: None,
        active_slider: None,
        hovered_id: None,
        tracking_leave: false,
        scroll_y: 0.0,
        wheel_frames: VecDeque::new(),
        toggle_anims: HashMap::new(),
        last_frame: None,
        caret_timer: false,
        debounce_deadline: None,
        banner: initial_banner,
        update_banner_dismissed: false,
        layout: None,
    });
    st.sync_text_boxes_from_draft(true);
    Ok(st)
}

impl WindowState {
    fn invalidate(&self) {
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn show_banner(&mut self, msg: impl Into<String>, is_err: bool) {
        self.banner = Some((msg.into(), is_err, Instant::now() + Duration::from_secs(4)));
    }

    fn sync_text_boxes_from_draft(&mut self, force: bool) {
        let set_if = |bx: &mut TextBoxState, key: TextKey, focused: Option<TextKey>, val: String| {
            if force || focused != Some(key) {
                bx.set(val);
            }
        };
        self.sharing.sync(&self.draft.uploads, self.focused_text);
        set_if(&mut self.replay_sec_box, TextKey::ReplaySeconds, self.focused_text, self.draft.replay_seconds.to_string());
        set_if(&mut self.fps_box, TextKey::Fps, self.focused_text, self.draft.fps.to_string());
        let kbps = match self.draft.quality {
            Quality::BitrateKbps(k) => k,
            _ => 15000,
        };
        set_if(&mut self.bitrate_box, TextKey::Bitrate, self.focused_text, kbps.to_string());
        let (rx, ry, rw, rh) = match self.draft.region {
            Some(r) => (r.x.to_string(), r.y.to_string(), r.width.to_string(), r.height.to_string()),
            None => (String::new(), String::new(), String::new(), String::new()),
        };
        set_if(&mut self.reg_x_box, TextKey::RegionX, self.focused_text, rx);
        set_if(&mut self.reg_y_box, TextKey::RegionY, self.focused_text, ry);
        set_if(&mut self.reg_w_box, TextKey::RegionW, self.focused_text, rw);
        set_if(&mut self.reg_h_box, TextKey::RegionH, self.focused_text, rh);
        let needle = match &self.draft.source {
            SourceTarget::Window { title_contains } => title_contains.clone(),
            _ => String::new(),
        };
        set_if(&mut self.win_match_box, TextKey::WindowTitleMatch, self.focused_text, needle);
    }

    fn text_box_mut(&mut self, key: TextKey) -> &mut TextBoxState {
        match key {
            TextKey::Upload(field) => &mut self.sharing.fields[field as usize],
            TextKey::Search => &mut self.search_box,
            TextKey::ReplaySeconds => &mut self.replay_sec_box,
            TextKey::Fps => &mut self.fps_box,
            TextKey::Bitrate => &mut self.bitrate_box,
            TextKey::RegionX => &mut self.reg_x_box,
            TextKey::RegionY => &mut self.reg_y_box,
            TextKey::RegionW => &mut self.reg_w_box,
            TextKey::RegionH => &mut self.reg_h_box,
            TextKey::WindowFilter => &mut self.win_filter_box,
            TextKey::WindowTitleMatch => &mut self.win_match_box,
            TextKey::GameAppAdd => &mut self.app_add_box,
        }
    }

    fn commit_text_field(&mut self, key: TextKey) {
        match key {
            TextKey::Upload(field) => self.commit_upload(field),
            TextKey::ReplaySeconds => {
                if let Ok(v) = self.replay_sec_box.text.trim().parse::<u32>() {
                    self.draft.replay_seconds = v.clamp(5, 600);
                }
                self.replay_sec_box.set(self.draft.replay_seconds.to_string());
                self.emit_apply_now();
            }
            TextKey::Fps => {
                if let Ok(v) = self.fps_box.text.trim().parse::<u32>() {
                    self.draft.fps = v.clamp(1, 240);
                }
                self.fps_box.set(self.draft.fps.to_string());
                self.emit_apply_now();
            }
            TextKey::Bitrate => {
                if let Ok(v) = self.bitrate_box.text.trim().parse::<u32>() {
                    let clamped = v.clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS);
                    self.draft.quality = Quality::BitrateKbps(clamped);
                    self.bitrate_box.set(clamped.to_string());
                    self.emit_apply_now();
                } else if let Quality::BitrateKbps(k) = self.draft.quality {
                    self.bitrate_box.set(k.to_string());
                }
            }
            TextKey::RegionX | TextKey::RegionY | TextKey::RegionW | TextKey::RegionH => {
                self.apply_region_boxes();
            }
            TextKey::WindowTitleMatch => {
                let needle = self.win_match_box.text.trim().to_owned();
                if !needle.is_empty() {
                    self.draft.source = SourceTarget::Window { title_contains: needle };
                    self.emit_apply_now();
                }
            }
            TextKey::GameAppAdd => self.submit_game_app(),
            TextKey::Search | TextKey::WindowFilter => {}
        }
    }

    fn apply_region_boxes(&mut self) {
        let cur = self.draft.region.unwrap_or(Region { x: 0, y: 0, width: 1280, height: 720 });
        let parse_or = |s: &str, fb: u32| s.trim().parse::<u32>().unwrap_or(fb);
        let x = parse_or(&self.reg_x_box.text, cur.x);
        let y = parse_or(&self.reg_y_box.text, cur.y);
        let w = parse_or(&self.reg_w_box.text, cur.width) & !1;
        let h = parse_or(&self.reg_h_box.text, cur.height) & !1;
        if w >= 16 && h >= 16 {
            let bounds = self.resolve_target_source_bounds().map(|(_, t)| ((t[2] - t[0]).max(16) as u32, (t[3] - t[1]).max(16) as u32));
            let reg = Region { x, y, width: w, height: h };
            self.draft.region = bounds.map_or(Some(reg), |sz| reg.fit(sz));
            self.sync_text_boxes_from_draft(true);
            self.emit_apply_now();
        }
    }

    fn submit_game_app(&mut self) {
        let Some(name) = config::normalize_exe_entry(&self.app_add_box.text) else {
            return;
        };
        if !self.draft.game_capture_apps.iter().any(|a| a.eq_ignore_ascii_case(&name)) {
            self.draft.game_capture_apps.push(name);
            self.emit_apply_now();
        }
        self.app_add_box.set("");
    }

    fn set_focus(&mut self, next: Option<TextKey>) {
        if let Some(prev) = self.focused_text
            && Some(prev) != next
        {
            self.commit_text_field(prev);
        }
        self.focused_text = next;
        self.caret_visible = true;
        if next.is_some() && !self.caret_timer {
            let _ = unsafe { SetTimer(Some(self.hwnd), TIMER_CARET_ID, 530, None) };
            self.caret_timer = true;
        } else if next.is_none() && self.caret_timer {
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_CARET_ID) };
            self.caret_timer = false;
        }
        self.invalidate();
    }

    fn schedule_debounced_apply(&mut self) {
        self.debounce_deadline = Some(Instant::now() + Duration::from_millis(320));
        let _ = unsafe { SetTimer(Some(self.hwnd), TIMER_DEBOUNCE_ID, 330, None) };
    }

    fn set_hotkey_capture(&mut self, slot: Option<HotkeySlot>) {
        let was_active = self.capturing_hotkey.is_some();
        let now_active = slot.is_some();
        self.capturing_hotkey = slot;
        if was_active != now_active {
            (self.on_event)(UiEvent::SetHotkeyCapture(now_active));
            (self.wake)();
        }
    }

    fn emit_apply_now(&mut self) {
        self.debounce_deadline = None;
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_DEBOUNCE_ID) };
        (self.on_event)(UiEvent::ApplyConfig(self.draft.clone()));
        (self.wake)();
    }

    fn flip_toggle(&mut self, was_on: bool) -> bool {
        self.start_toggle_anim(was_on);
        !was_on
    }

    fn scroll_to(&mut self, y: f32) {
        self.wheel_frames.clear();
        self.scroll_y = y;
    }

    fn scroll_wheel(&mut self, dy: f32, limit: f32, precision: bool) {
        if dy == 0.0 {
            return;
        }
        if precision {
            self.scroll_to((self.scroll_y + dy).clamp(0.0, limit));
            self.invalidate();
            return;
        }

        if self.wheel_frames.back().is_some_and(|end| (end - self.scroll_y) * dy < 0.0) {
            self.wheel_frames.clear();
        }
        let end = self.wheel_frames.back().copied().unwrap_or(self.scroll_y);
        let travel = (end + dy).clamp(0.0, limit) - end;
        if travel == 0.0 {
            return;
        }

        // One notch spans four refreshes at 60 Hz. Overlap successive notches
        // on the same frames, so a burst never queues a long animation.
        let monitor = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        let hz = self.monitors.iter()
            .find(|m| m.hmonitor == monitor.0 as isize && m.refresh_hz > 1)
            .map_or(60, |m| m.refresh_hz);
        let pixels = (travel.abs() * self.renderer.dpi / 96.0).round() as usize;
        let frames = (hz.div_ceil(15) as usize).min(pixels).clamp(1, 32);
        self.wheel_frames.resize(frames.max(self.wheel_frames.len()), end);
        for (i, y) in self.wheel_frames.iter_mut().enumerate() {
            *y += travel * ((i + 1).min(frames) as f32 / frames as f32);
        }
        self.last_frame.get_or_insert_with(Instant::now);
        self.invalidate();
    }

    fn step_animations(&mut self) {
        let now = Instant::now();
        let Some(last) = self.last_frame.replace(now) else { return };
        let elapsed = now.duration_since(last).as_secs_f32();
        if let Some(y) = self.wheel_frames.pop_front() {
            self.scroll_y = y;
        }
        let fade = 1.0 - (-elapsed / 0.040).exp();
        self.toggle_anims.retain(|_, (target, cur)| {
            let goal = if *target { 1.0 } else { 0.0 };
            *cur += (goal - *cur) * fade;
            (goal - *cur).abs() > 0.01
        });
        if self.toggle_anims.is_empty() && self.wheel_frames.is_empty() {
            self.last_frame = None;
        }
    }

    fn live_probe_report_for(&self, codec: VideoCodec) -> EncoderProbeReport {
        let monitor_handle = match &self.draft.source {
            SourceTarget::Monitor { index } => self.monitors.get(*index).or_else(|| self.monitors.first()).map(|m| m.hmonitor),
            SourceTarget::PrimaryMonitor | SourceTarget::Window { .. } => self.monitors.first().map(|m| m.hmonitor),
        };
        let live = current_probe_report(
            monitor_handle,
            self.draft.encoder_backend,
            self.draft.encoder_gpu,
            codec,
            self.draft.intel_fast_encode,
        );
        if live.ready {
            live
        } else {
            self.snapshot.probe_report.clone()
        }
    }

    fn render(&mut self) {
        if let Some((_, _, when)) = &self.banner
            && Instant::now() >= *when
        {
            self.banner = None;
        }

        let max_scroll = self.layout.as_ref().map_or(0.0, |l| l.max_scroll_y);
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
        self.sharing.drain_thumbs(&mut self.renderer);

        self.renderer.begin(self.palette.window_bg);
        let banner_pair = self.banner.as_ref().map(|(m, e, _)| (m.clone(), *e));
        let live_probe = self.live_probe_report_for(self.draft.codec);
        let anims = &self.toggle_anims;
        let view = PageView {
            sharing: &self.sharing,
            uploads: &self.snapshot.uploads,
            config: &self.draft,
            probe_report: &live_probe,
            recording_locked: self.snapshot.recording_locked,
            active_tab: self.active_tab,
            source_mode: self.source_mode,
            monitors: &self.monitors,
            windows: &self.windows,
            playback_devices: &self.playback_devices,
            mic_devices: &self.mic_devices,
            focused_text: self.focused_text,
            caret_visible: self.caret_visible,
            search_box: &self.search_box,
            replay_sec_box: &self.replay_sec_box,
            fps_box: &self.fps_box,
            bitrate_box: &self.bitrate_box,
            reg_x_box: &self.reg_x_box,
            reg_y_box: &self.reg_y_box,
            reg_w_box: &self.reg_w_box,
            reg_h_box: &self.reg_h_box,
            win_filter_box: &self.win_filter_box,
            win_match_box: &self.win_match_box,
            app_add_box: &self.app_add_box,
            game_scan: self.game_scan.as_ref(),
            capturing_hotkey: self.capturing_hotkey,
            open_dropdown: self.open_dropdown,
            active_slider: self.active_slider.map(|(s, _)| s),
            hovered_id: self.hovered_id,
            scroll_y: self.renderer.snap(self.scroll_y),
            banner: banner_pair.as_ref(),
            update: &self.snapshot.update,
            update_banner_dismissed: self.update_banner_dismissed,
            toggle_anim: &|id, target| match anims.get(&id) {
                Some((_, v)) => *v,
                None => if target { 1.0 } else { 0.0 },
            },
        };
        let layout = render_ui(&mut self.renderer, &self.palette, &view);
        self.layout = Some(layout);

        if let Err(_) = self.renderer.end() {
            // Rebind swapchain on transient device loss or size mismatch
            let mut rc = RECT::default();
            let _ = unsafe { GetClientRect(self.hwnd, &mut rc) };
            let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96) as f32;
            let _ = self.renderer.resize((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32, dpi);
        }
    }

    fn px_to_dip(&self, x: i32, y: i32) -> (f32, f32) {
        let scale = 96.0 / self.renderer.dpi;
        (x as f32 * scale, y as f32 * scale)
    }

    fn hit_test(&self, x_dip: f32, y_dip: f32) -> Option<HitBox> {
        let layout = self.layout.as_ref()?;
        if let Some(pop_r) = layout.dropdown_rect {
            if let Some(hit) = layout.hits.iter().rev().find(|h| h.enabled && contains(pop_r, x_dip, y_dip) && contains(h.rect, x_dip, y_dip)) {
                return Some(hit.clone());
            }
            if contains(pop_r, x_dip, y_dip) {
                return None;
            }
        }
        layout.hits.iter().rev().find(|h| h.enabled && contains(h.rect, x_dip, y_dip)).cloned()
    }

    fn resolve_target_source_bounds(&mut self) -> Option<([i32; 4], [i32; 4])> {
        self.monitors = capture::list_monitors();
        match &self.draft.source {
            SourceTarget::PrimaryMonitor => {
                let m = self.monitors.first()?;
                Some((m.rect, m.rect))
            }
            SourceTarget::Monitor { index } => {
                let m = self.monitors.get(*index).or_else(|| self.monitors.first())?;
                Some((m.rect, m.rect))
            }
            SourceTarget::Window { title_contains } => {
                self.windows = capture::list_windows(false);
                let needle = title_contains.to_lowercase();
                let win = self.windows.iter().find(|w| !w.is_minimized && w.title.to_lowercase().contains(&needle))?;
                let mon = unsafe { MonitorFromPoint(POINT { x: (win.rect[0] + win.rect[2]) / 2, y: (win.rect[1] + win.rect[3]) / 2 }, MONITOR_DEFAULTTONEAREST) };
                let mon_rect = self
                    .monitors
                    .iter()
                    .find(|m| m.hmonitor == mon.0 as isize)
                    .or_else(|| self.monitors.first())?
                    .rect;
                Some((mon_rect, win.rect))
            }
        }
    }

    fn handle_action(&mut self, action: UiAction, click_x_dip: f32) {
        if !matches!(action, UiAction::OpenDropdown(..)) && !matches!(action, UiAction::PickDropdownItem(..)) {
            self.open_dropdown = None;
        }
        if !matches!(action, UiAction::StartHotkeyCapture(..)) {
            self.set_hotkey_capture(None);
        }

        match action {
            UiAction::Upload(action) => self.upload_action(action),
            UiAction::SelectTab(tab) => {
                self.set_focus(None);
                self.search_box.set("");
                self.active_tab = tab;
                self.scroll_to(0.0);
                if tab == NavTab::Source || tab == NavTab::GameCapture {
                    self.renderer.clear_icons();
                    self.monitors = capture::list_monitors();
                    self.windows = capture::list_windows(true);
                } else if tab == NavTab::Audio {
                    self.playback_devices = audio::list_devices(crate::audio::InputKind::System);
                    self.mic_devices = audio::list_devices(crate::audio::InputKind::Microphone);
                }
            }
            UiAction::FocusText(key) => {
                self.set_focus(Some(key));
                if let Some((fkey, rect, pad_left)) = self.layout.as_ref().and_then(|l| l.focused_text_rect)
                    && fkey == key
                {
                    let renderer = &self.renderer;
                    let bx = match key {
                        TextKey::Upload(field) => &mut self.sharing.fields[field as usize],
                        TextKey::Search => &mut self.search_box,
                        TextKey::ReplaySeconds => &mut self.replay_sec_box,
                        TextKey::Fps => &mut self.fps_box,
                        TextKey::Bitrate => &mut self.bitrate_box,
                        TextKey::RegionX => &mut self.reg_x_box,
                        TextKey::RegionY => &mut self.reg_y_box,
                        TextKey::RegionW => &mut self.reg_w_box,
                        TextKey::RegionH => &mut self.reg_h_box,
                        TextKey::WindowFilter => &mut self.win_filter_box,
                        TextKey::WindowTitleMatch => &mut self.win_match_box,
                        TextKey::GameAppAdd => &mut self.app_add_box,
                    };
                    bx.click_at(renderer, rect, pad_left, click_x_dip);
                }
            }
            UiAction::ClearSearch => {
                self.search_box.set("");
                self.scroll_to(0.0);
            }
            UiAction::ToggleAutoReplay => {
                self.draft.auto_replay = self.flip_toggle(self.draft.auto_replay);
                self.emit_apply_now();
            }
            UiAction::BrowseOutputDir => {
                if let Some(dir) = sys::pick_folder(self.hwnd.0 as isize, &self.draft.output_dir) {
                    self.draft.output_dir = dir;
                    self.emit_apply_now();
                }
            }
            UiAction::OpenOutputDir => {
                (self.on_event)(UiEvent::OpenOutputFolder);
                (self.wake)();
            }
            UiAction::ToggleFlashHud => {
                self.draft.flash_hud = self.flip_toggle(self.draft.flash_hud);
                self.emit_apply_now();
            }
            UiAction::ToggleToast => {
                self.draft.toast_notifications = self.flip_toggle(self.draft.toast_notifications);
                self.emit_apply_now();
            }
            UiAction::ToggleAutoUpdate => {
                self.draft.auto_update = self.flip_toggle(self.draft.auto_update);
                self.emit_apply_now();
            }
            UiAction::CheckForUpdates => {
                self.update_banner_dismissed = false;
                (self.on_event)(UiEvent::CheckForUpdates);
                (self.wake)();
            }
            UiAction::InstallUpdateNow => {
                self.update_banner_dismissed = false;
                (self.on_event)(UiEvent::InstallUpdateNow);
                (self.wake)();
            }
            UiAction::DismissUpdateBanner => {
                self.update_banner_dismissed = true;
            }
            UiAction::SetSourceKindDisplay => {
                self.source_mode = SourceTabMode::Display;
                if matches!(self.draft.source, SourceTarget::Window { .. }) {
                    self.draft.source = SourceTarget::PrimaryMonitor;
                    self.emit_apply_now();
                }
            }
            UiAction::SetSourceKindWindow => {
                self.source_mode = SourceTabMode::Window;
                self.renderer.clear_icons();
                self.windows = capture::list_windows(true);
            }
            UiAction::SelectMonitor { index, is_primary } => {
                self.draft.source = if is_primary && matches!(self.draft.source, SourceTarget::PrimaryMonitor) {
                    SourceTarget::PrimaryMonitor
                } else if index == 0 && is_primary {
                    SourceTarget::PrimaryMonitor
                } else {
                    SourceTarget::Monitor { index }
                };
                self.emit_apply_now();
            }
            UiAction::ToggleFollowPrimary => {
                let was_primary = matches!(self.draft.source, SourceTarget::PrimaryMonitor);
                self.start_toggle_anim(was_primary);
                self.draft.source = if was_primary {
                    SourceTarget::Monitor { index: 0 }
                } else {
                    SourceTarget::PrimaryMonitor
                };
                self.emit_apply_now();
            }
            UiAction::RefreshSources => {
                self.renderer.clear_icons();
                self.monitors = capture::list_monitors();
                self.windows = capture::list_windows(true);
            }
            UiAction::PickWindowOnScreen => {
                let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                let picked = overlay::pick_window_on_screen();
                let _ = unsafe { ShowWindow(self.hwnd, SW_SHOW) };
                let _ = unsafe { SetForegroundWindow(self.hwnd) };
                if let Some(win) = picked {
                    self.source_mode = SourceTabMode::Window;
                    self.draft.source = SourceTarget::Window { title_contains: win.title.clone() };
                    self.sync_text_boxes_from_draft(true);
                    let label = if win.exe.is_empty() {
                        win.title
                    } else {
                        format!("{} ({})", win.title, win.exe)
                    };
                    self.show_banner(format!("Source set to {label}"), false);
                    self.emit_apply_now();
                }
            }
            UiAction::SelectWindow { title } => {
                self.source_mode = SourceTabMode::Window;
                self.draft.source = SourceTarget::Window { title_contains: title };
                self.sync_text_boxes_from_draft(true);
                self.emit_apply_now();
            }
            UiAction::SelectRegionVisual => {
                if let Some((ov_bounds, tgt_bounds)) = self.resolve_target_source_bounds() {
                    let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96);
                    let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                    let chosen = overlay::select_region_visually(ov_bounds, tgt_bounds, dpi, self.draft.region);
                    let _ = unsafe { ShowWindow(self.hwnd, SW_SHOW) };
                    let _ = unsafe { SetForegroundWindow(self.hwnd) };
                    if let Some(reg) = chosen {
                        self.draft.region = Some(reg);
                        self.sync_text_boxes_from_draft(true);
                        self.emit_apply_now();
                    }
                } else {
                    self.show_banner("Target window must be open and not minimized to crop visually.", true);
                }
            }
            UiAction::ClearRegion => {
                self.draft.region = None;
                self.sync_text_boxes_from_draft(true);
                self.emit_apply_now();
            }
            UiAction::ToggleCursor => {
                self.draft.cursor = self.flip_toggle(self.draft.cursor);
                self.emit_apply_now();
            }
            UiAction::ToggleStretch169 => {
                self.draft.stretch_16_9 = self.flip_toggle(self.draft.stretch_16_9);
                self.emit_apply_now();
            }
            UiAction::SetResolution(res) => {
                self.draft.resolution = res;
                self.emit_apply_now();
            }
            UiAction::SetFpsPreset(fps) => {
                self.draft.fps = fps;
                self.fps_box.set(fps.to_string());
                self.emit_apply_now();
            }
            UiAction::SetCodec(codec) => {
                let probe = self.live_probe_report_for(codec);
                if codec == VideoCodec::H264 || probe.codecs.supports(codec) {
                    self.draft.codec = codec;
                    self.emit_apply_now();
                }
            }
            UiAction::SetEncoderBackend(backend) => {
                self.draft.encoder_backend = backend;
                if matches!(backend, EncoderBackend::Auto | EncoderBackend::Qsv) {
                    self.draft.intel_fast_encode = true;
                }
                let probe = self.live_probe_report_for(self.draft.codec);
                if self.draft.codec != VideoCodec::H264 && !probe.codecs.supports(self.draft.codec) {
                    self.draft.codec = VideoCodec::H264;
                }
                self.emit_apply_now();
            }
            UiAction::SetEncoderPreset(preset) => {
                self.draft.encoder_preset = preset;
                self.emit_apply_now();
            }
            UiAction::SetEncoderGpu(gpu) => {
                self.draft.encoder_gpu = gpu;
                let probe = self.live_probe_report_for(self.draft.codec);
                if self.draft.codec != VideoCodec::H264 && !probe.codecs.supports(self.draft.codec) {
                    self.draft.codec = VideoCodec::H264;
                }
                self.emit_apply_now();
            }
            UiAction::SetQualityMode(mode) => {
                self.draft.quality = match mode {
                    QualityModeChoice::Low => Quality::Low,
                    QualityModeChoice::Medium => Quality::Medium,
                    QualityModeChoice::High => Quality::High,
                    QualityModeChoice::Cqp => Quality::Cqp(match self.draft.quality {
                        Quality::Cqp(q) => q,
                        _ => 23,
                    }),
                    QualityModeChoice::Bitrate => Quality::BitrateKbps(match self.draft.quality {
                        Quality::BitrateKbps(b) => b,
                        _ => 15_000,
                    }),
                };
                self.sync_text_boxes_from_draft(true);
                self.emit_apply_now();
            }
            UiAction::SetCqpPreset(qp) => {
                self.draft.quality = Quality::Cqp(qp);
                self.emit_apply_now();
            }
            UiAction::SetKeyframe(sec) => {
                self.draft.keyframe_interval = sec.clamp(1, 2);
                self.emit_apply_now();
            }
            UiAction::ToggleCfr => {
                self.draft.cfr = self.flip_toggle(self.draft.cfr);
                self.emit_apply_now();
            }
            UiAction::ToggleSystemAudio => {
                self.draft.system_audio = self.flip_toggle(self.draft.system_audio);
                self.emit_apply_now();
            }
            UiAction::ToggleMic => {
                self.draft.mic = self.flip_toggle(self.draft.mic);
                self.emit_apply_now();
            }
            UiAction::OpenDropdown(dd, anchor) => {
                if self.open_dropdown.is_some_and(|(id, _)| id == dd) {
                    self.open_dropdown = None;
                } else {
                    if matches!(dd, DropdownId::SystemAudioDevice | DropdownId::MicDevice) {
                        self.playback_devices = audio::list_devices(crate::audio::InputKind::System);
                        self.mic_devices = audio::list_devices(crate::audio::InputKind::Microphone);
                    } else if dd == DropdownId::AddRunningApp {
                        self.windows = capture::list_windows(false);
                    }
                    self.open_dropdown = Some((dd, anchor));
                }
            }
            UiAction::PickDropdownItem(dd, idx) => {
                match dd {
                    DropdownId::SystemAudioDevice => {
                        self.draft.system_device = match idx {
                            0 => None,
                            1 => Some(audio::FOLLOW_DEFAULT.to_owned()),
                            _ => self.playback_devices.get(idx - 2).map(|d| d.id.clone()),
                        };
                        self.emit_apply_now();
                    }
                    DropdownId::MicDevice => {
                        self.draft.mic_device = if idx == 0 {
                            None
                        } else {
                            self.mic_devices.get(idx - 1).map(|d| d.id.clone())
                        };
                        self.emit_apply_now();
                    }
                    DropdownId::AddRunningApp => {
                        let mut exes: Vec<String> = self.windows.iter().map(|w| w.exe.clone()).filter(|e| !e.is_empty()).collect();
                        exes.sort_by_key(|a| a.to_ascii_lowercase());
                        exes.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
                        if let Some(exe) = exes.get(idx)
                            && !self.draft.game_capture_apps.iter().any(|a| a.eq_ignore_ascii_case(exe))
                        {
                            self.draft.game_capture_apps.push(exe.clone());
                            self.emit_apply_now();
                        }
                    }
                }
                self.open_dropdown = None;
            }
            UiAction::SetAudioTracks(t) => {
                self.draft.audio_tracks = t;
                self.emit_apply_now();
            }
            UiAction::SetGameCapture(mode) => {
                self.draft.game_capture = mode;
                self.emit_apply_now();
            }
            UiAction::ToggleSmallWindows => {
                self.draft.game_capture_small_windows = self.flip_toggle(self.draft.game_capture_small_windows);
                self.emit_apply_now();
            }
            UiAction::RemoveGameApp(idx) => {
                if idx < self.draft.game_capture_apps.len() {
                    self.draft.game_capture_apps.remove(idx);
                    self.emit_apply_now();
                }
            }
            UiAction::AddGameAppSubmit => {
                self.submit_game_app();
            }
            UiAction::AutoDetectGames => {
                let report = hook::detect_games();
                let mut added = 0usize;
                for g in &report.safe {
                    if let Some(norm) = config::normalize_exe_entry(&g.exe)
                        && !self.draft.game_capture_apps.iter().any(|a| a.eq_ignore_ascii_case(&norm))
                    {
                        self.draft.game_capture_apps.push(norm);
                        added += 1;
                    }
                }
                if added > 0 {
                    self.emit_apply_now();
                }
                self.game_scan = Some((added, report));
            }
            UiAction::DismissGameScan => {
                self.game_scan = None;
            }
            UiAction::SetOpenGlMode(mode) => {
                self.draft.opengl_capture_mode = mode;
                self.emit_apply_now();
            }
            UiAction::ToggleGamePriority => {
                self.draft.game_priority = self.flip_toggle(self.draft.game_priority);
                self.emit_apply_now();
            }
            UiAction::StartHotkeyCapture(slot) => {
                self.set_focus(None);
                self.set_hotkey_capture(Some(slot));
            }
            UiAction::ClearHotkey(slot) => {
                *hotkey_slot_mut(&mut self.draft.hotkeys, slot) = None;
                self.emit_apply_now();
            }
            UiAction::ResetDefaultHotkeys => {
                self.draft.hotkeys = config::Hotkeys::default();
                self.emit_apply_now();
            }
            UiAction::BrowseSound(sound) => {
                let current = self.draft.sounds.custom.get(&sound).map(|p| p.as_path());
                if let Some(path) = sys::pick_sound(self.hwnd.0 as isize, current) {
                    self.draft.sounds.custom.insert(sound, path);
                    self.emit_apply_now();
                    self.draft.sounds.preview(sound);
                }
            }
            UiAction::PreviewSound(sound) => self.draft.sounds.preview(sound),
            UiAction::ResetSound(sound) => {
                self.draft.sounds.custom.remove(&sound);
                self.emit_apply_now();
            }
            UiAction::StartSlider(sid, track) => {
                self.active_slider = Some((sid, track));
                self.update_slider_from_x(sid, track, click_x_dip);
                unsafe { SetCapture(self.hwnd) };
            }
            UiAction::ScrollTrackClick(y_dip) => {
                if let Some(ref lay) = self.layout
                    && let Some(track) = lay.scroll_track
                    && lay.max_scroll_y > 0.0
                {
                    let frac = ((y_dip - track.top) / (track.bottom - track.top).max(1.0)).clamp(0.0, 1.0);
                    self.scroll_to(frac * lay.max_scroll_y);
                }
            }
        }
        self.invalidate();
    }

    fn start_toggle_anim(&mut self, was_on: bool) {
        if let Some(id) = self.hovered_id {
            self.toggle_anims.insert(id, (!was_on, if was_on { 1.0 } else { 0.0 }));
            self.last_frame.get_or_insert_with(Instant::now);
        }
    }

    fn update_slider_from_x(&mut self, sid: SliderId, track: D2D_RECT_F, x_dip: f32) {
        let t = ((x_dip - track.left) / (track.right - track.left).max(1.0)).clamp(0.0, 1.0);
        match sid {
            SliderId::ReplaySeconds => {
                self.draft.replay_seconds = (5.0 + t * 595.0).round() as u32;
                self.replay_sec_box.set(self.draft.replay_seconds.to_string());
            }
            SliderId::Cqp => {
                let qp = (1.0 + t * (MAX_CQP - MIN_CQP) as f32).round() as u32;
                self.draft.quality = Quality::Cqp(qp.clamp(MIN_CQP, MAX_CQP));
            }
            SliderId::SystemVolume => {
                self.draft.system_volume = ((t * MAX_VOLUME) * 20.0).round() / 20.0;
            }
            SliderId::MicVolume => {
                self.draft.mic_volume = ((t * MAX_VOLUME) * 20.0).round() / 20.0;
            }
            SliderId::SoundVolume => {
                self.draft.sounds.volume = (t * 100.0).round() as u8;
            }
        }
        self.schedule_debounced_apply();
        self.invalidate();
    }
}

fn hotkey_slot_mut(h: &mut config::Hotkeys, slot: HotkeySlot) -> &mut Option<String> {
    match slot {
        HotkeySlot::SaveReplay => &mut h.save_replay,
        HotkeySlot::Record => &mut h.record,
        HotkeySlot::Pause => &mut h.pause,
        HotkeySlot::Replay => &mut h.replay,
    }
}

/// Converts a Win32 virtual key plus active modifiers into a `global-hotkey` compatible string.
pub fn vk_to_hotkey_string(vk: u32, ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<String> {
    // Ignore standalone modifier keys
    if matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C) {
        return None;
    }
    let key_name: String = match vk {
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x60..=0x69 => format!("Numpad{}", vk - 0x60),
        0x26 => "Up".into(),
        0x28 => "Down".into(),
        0x25 => "Left".into(),
        0x27 => "Right".into(),
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x2C => "PrintScreen".into(),
        0x13 => "Pause".into(),
        0xBB => "Equal".into(),
        0xBD => "Minus".into(),
        0xDB => "BracketLeft".into(),
        0xDD => "BracketRight".into(),
        0xC0 => "Backquote".into(),
        0xBC => "Comma".into(),
        0xBE => "Period".into(),
        0xBF => "Slash".into(),
        0xDC => "Backslash".into(),
        0xBA => "Semicolon".into(),
        0xDE => "Quote".into(),
        _ => return None,
    };

    let mut parts = Vec::new();
    if ctrl { parts.push("Ctrl"); }
    if alt { parts.push("Alt"); }
    if shift { parts.push("Shift"); }
    if win { parts.push("Win"); }
    parts.push(&key_name);
    let text = parts.join("+");
    hotkeys::is_valid(&text).then_some(text)
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        return LRESULT(0);
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;
    let Some(st) = (unsafe { ptr.as_mut() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETMINMAXINFO => {
            let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            let scale = st.renderer.dpi / 96.0;
            mmi.ptMinTrackSize.x = (660.0 * scale).round() as i32;
            mmi.ptMinTrackSize.y = (460.0 * scale).round() as i32;
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
                let _ = st.renderer.resize(w, h, dpi);
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            st.renderer.update_text_rendering(hwnd);
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
                );
            }
            let mut rc = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut rc) };
            let _ = st.renderer.resize((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32, new_dpi);
            st.invalidate();
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            st.renderer.update_text_rendering(hwnd);
            st.invalidate();
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            st.renderer.update_text_rendering(hwnd);
            st.invalidate();
            if lparam.0 != 0 {
                let name = unsafe { PCWSTR(lparam.0 as *const u16).to_string() }.unwrap_or_default();
                if name == "ImmersiveColorSet" {
                    let dark = !sys::system_uses_light_theme();
                    st.palette = Palette::new(dark);
                    apply_window_chrome(hwnd, dark, &st.palette);
                }
            }
            LRESULT(0)
        }
        WM_APP_SYNC => {
            let next_snap = st.pending_sync.lock().unwrap().take();
            if let Some(snap) = next_snap {
                let cfg_changed = st.snapshot.config != snap.config;
                if cfg_changed {
                    st.draft = snap.config.clone();
                    st.sync_text_boxes_from_draft(false);
                }
                if let (
                    UpdateStage::Available { tag: next_tag, .. },
                    old_stage,
                ) = (&snap.update.stage, &st.snapshot.update.stage)
                {
                    let same_tag = matches!(old_stage, UpdateStage::Available { tag, .. } if tag == next_tag);
                    if !same_tag {
                        st.update_banner_dismissed = false;
                    }
                }
                if let Some(err) = &snap.hotkey_error {
                    st.show_banner(err.clone(), true);
                }
                st.snapshot = snap;
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_APP_FOCUS => {
            st.update_banner_dismissed = false;
            unsafe {
                let show = if windows::Win32::UI::WindowsAndMessaging::IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW };
                let _ = ShowWindow(hwnd, show);
                let _ = SetForegroundWindow(hwnd);
            }
            st.invalidate();
            LRESULT(0)
        }
        sharing::WM_APP_THUMB => {
            st.invalidate();
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_CARET_ID => {
                    st.caret_visible = !st.caret_visible;
                    st.invalidate();
                }
                TIMER_DEBOUNCE_ID => {
                    if st.debounce_deadline.is_some_and(|d| Instant::now() >= d) {
                        st.emit_apply_now();
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !st.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                st.tracking_leave = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let (xd, yd) = st.px_to_dip(x, y);
            if let Some((sid, track)) = st.active_slider {
                st.update_slider_from_x(sid, track, xd);
                return LRESULT(0);
            }
            let next_hover = st.hit_test(xd, yd).map(|h| h.id);
            if next_hover != st.hovered_id {
                st.hovered_id = next_hover;
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            st.tracking_leave = false;
            if st.hovered_id.take().is_some() {
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == 1 {
                let mut pt = POINT::default();
                let _ = unsafe { GetCursorPos(&mut pt) };
                let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt) };
                let (xd, yd) = st.px_to_dip(pt.x, pt.y);
                let kind = st.hit_test(xd, yd).map_or(CursorKind::Arrow, |h| h.cursor);
                let cur_id = match kind {
                    CursorKind::Arrow => IDC_ARROW,
                    CursorKind::Hand => IDC_HAND,
                    CursorKind::IBeam => IDC_IBEAM,
                };
                if let Ok(cur) = unsafe { LoadCursorW(None, cur_id) } {
                    unsafe { SetCursor(Some(cur)) };
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let (xd, yd) = st.px_to_dip(x, y);
            if let Some(hit) = st.hit_test(xd, yd) {
                st.handle_action(hit.action, xd);
            } else if let Some(track) = st.layout.as_ref().and_then(|l| l.scroll_track)
                && contains(track, xd, yd)
            {
                st.handle_action(UiAction::ScrollTrackClick(yd), xd);
            } else {
                st.open_dropdown = None;
                st.set_hotkey_capture(None);
                st.set_focus(None);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.active_slider.take().is_some() {
                let _ = unsafe { ReleaseCapture() };
                if st.debounce_deadline.is_some() {
                    st.emit_apply_now();
                }
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / WHEEL_DELTA as f32;
            if let Some(layout) = &st.layout && layout.max_scroll_y > 0.0 {
                let mut lines = 3u32;
                let _ = unsafe {
                    SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, Some((&raw mut lines).cast()), Default::default())
                };
                // Keep fractional wheel input until the final pixel snap during paint.
                let distance = if lines == u32::MAX {
                    layout.viewport_height
                } else {
                    let line = st.renderer.measure_text("Ag", renderer::TextKind::Label, 100.0).1;
                    (lines as f32 * line).min(layout.viewport_height)
                };
                st.scroll_wheel(-delta * distance, layout.max_scroll_y, delta.fract() != 0.0);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u32;
            let ctrl = unsafe { GetKeyState(0x11) } < 0;
            let alt = unsafe { GetKeyState(0x12) } < 0;
            let shift = unsafe { GetKeyState(0x10) } < 0;
            let win_key = unsafe { GetKeyState(0x5B) } < 0 || unsafe { GetKeyState(0x5C) } < 0;

            if let Some(slot) = st.capturing_hotkey {
                if vk == 0x1B {
                    st.set_hotkey_capture(None);
                    st.invalidate();
                    return LRESULT(0);
                }
                if vk == 0x08 || vk == 0x2E {
                    *hotkey_slot_mut(&mut st.draft.hotkeys, slot) = None;
                    st.emit_apply_now();
                    st.set_hotkey_capture(None);
                    st.invalidate();
                    return LRESULT(0);
                }
                if let Some(text) = vk_to_hotkey_string(vk, ctrl, alt, shift, win_key) {
                    let dup = [HotkeySlot::SaveReplay, HotkeySlot::Record, HotkeySlot::Pause, HotkeySlot::Replay]
                        .into_iter()
                        .filter(|&s| s != slot)
                        .any(|s| hotkey_slot_mut(&mut st.draft.hotkeys, s).as_deref().is_some_and(|e| e.eq_ignore_ascii_case(&text)));
                    if dup {
                        st.show_banner(format!("{text} is already assigned to another action."), true);
                    } else {
                        *hotkey_slot_mut(&mut st.draft.hotkeys, slot) = Some(text);
                        st.just_captured_hotkey = true;
                        st.banner = None;
                        st.emit_apply_now();
                        st.set_hotkey_capture(None);
                    }
                    st.invalidate();
                }
                return LRESULT(0);
            }

            if ctrl && vk == 0x46 {
                st.set_focus(Some(TextKey::Search));
                st.search_box.select_all = true;
                st.invalidate();
                return LRESULT(0);
            }

            if let Some(key) = st.focused_text {
                match vk {
                    0x1B => st.set_focus(None),
                    0x0D => {
                        st.commit_text_field(key);
                        st.set_focus(None);
                    }
                    0x08 => st.text_box_mut(key).backspace(),
                    0x2E => st.text_box_mut(key).delete(),
                    0x25 => st.text_box_mut(key).move_left(),
                    0x27 => st.text_box_mut(key).move_right(),
                    0x24 => st.text_box_mut(key).move_home(),
                    0x23 => st.text_box_mut(key).move_end(),
                    0x41 if ctrl => st.text_box_mut(key).select_all = true,
                    0x56 if ctrl => {
                        if let Some(pasted) = clipboard_read_text() {
                            let clean: String = pasted.chars().filter(|c| !c.is_control()).collect();
                            st.text_box_mut(key).insert_str(&clean);
                            if key == TextKey::Search || key == TextKey::WindowFilter {
                                st.scroll_to(0.0);
                            }
                        }
                    }
                    _ => return LRESULT(0),
                }
                st.caret_visible = true;
                st.invalidate();
                return LRESULT(0);
            }

            if vk == 0x1B {
                if st.open_dropdown.take().is_some() {
                    st.invalidate();
                } else {
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
                return LRESULT(0);
            }
            if let Some(idx) = (0x31..=0x37).position(|k| k == vk)
                && !ctrl && !alt
            {
                st.handle_action(UiAction::SelectTab(NavTab::ALL[idx]), 0.0);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SYSKEYUP => {
            if st.capturing_hotkey.is_some() || st.just_captured_hotkey {
                st.just_captured_hotkey = false;
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CHAR => {
            if let Some(key) = st.focused_text
                && let Some(ch) = char::from_u32(wparam.0 as u32)
                && !ch.is_control()
            {
                let numeric_only = matches!(
                    key,
                    TextKey::ReplaySeconds | TextKey::Fps | TextKey::Bitrate | TextKey::RegionX | TextKey::RegionY | TextKey::RegionW | TextKey::RegionH
                );
                if !numeric_only || ch.is_ascii_digit() {
                    st.text_box_mut(key).insert_char(ch);
                    st.caret_visible = true;
                    if key == TextKey::Search || key == TextKey::WindowFilter {
                        st.scroll_to(0.0);
                    }
                    st.invalidate();
                }
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            if let Some(key) = st.focused_text {
                st.commit_text_field(key);
                st.set_focus(None);
            }
            if st.capturing_hotkey.is_some() {
                st.set_hotkey_capture(None);
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let _ = unsafe { windows::Win32::Graphics::Gdi::ValidateRect(Some(hwnd), None) };
            if st.last_frame.is_none() {
                // Consume the DXGI signal for idle paints too. Otherwise the
                // first two scroll frames can use the same refresh interval.
                if unsafe { WaitForSingleObject(*st.renderer.frame_ready, 0) } == WAIT_OBJECT_0 {
                    st.render();
                } else {
                    st.last_frame = Some(Instant::now());
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if st.debounce_deadline.is_some() {
                st.emit_apply_now();
            }
            if let Some(key) = st.focused_text {
                st.commit_text_field(key);
            }
            st.set_hotkey_capture(None);
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            st.last_frame = None;
            if st.caret_timer {
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_CARET_ID) };
            }
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_DEBOUNCE_ID) };
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_hotkeys_validate_with_global_hotkey_parser() {
        assert_eq!(vk_to_hotkey_string(0x48, false, true, false, false).as_deref(), Some("Alt+H"));
        assert_eq!(vk_to_hotkey_string(0x52, true, true, false, false).as_deref(), Some("Ctrl+Alt+R"));
        assert_eq!(vk_to_hotkey_string(0x78, false, false, false, false).as_deref(), Some("F9"));
        assert_eq!(vk_to_hotkey_string(0x11, true, false, false, false), None);
    }
}
