//! Screen and window capture via DXGI Desktop Duplication and Windows Graphics Capture.

use std::collections::HashMap;
use std::error::Error;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::{CloseHandle, E_INVALIDARG, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Query,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_UNSUPPORTED;
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, DispatchMessageW, GCLP_HICON, GCLP_HICONSM, GW_HWNDPREV, GW_OWNER, GWL_EXSTYLE,
    GetClassLongPtrW, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, HICON, ICON_BIG, ICON_SMALL, ICON_SMALL2, IsIconic, IsWindow, IsWindowVisible,
    IsZoomed, KillTimer, MSG, MsgWaitForMultipleObjectsEx, MWMO_ALERTABLE, PM_REMOVE, PeekMessageW,
    PostQuitMessage, PostThreadMessageW, QS_ALLINPUT, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    SetTimer, TranslateMessage, WM_GETICON, WM_QUIT, WM_TIMER, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::Interface;
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::d3d11::create_d3d_device;
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;
use windows_future::AsyncActionCompletedHandler;

use super::cursor::CursorSample;
use super::duplication::{Duplication, OnFrame, Screen, adapter_luid, device_for, select_encode_device};
use super::encoder::{Encoder, EncoderSettings, Outputs};
use super::hook::{self, HookCandidate, HookConnection};
use crate::capture::{RecordConfig, SessionOptions, Source, SourceId};
use crate::config::{GameCaptureMode, OpenGlCaptureMode};
use crate::media::Clock;

type BoxError = Box<dyn Error + Send + Sync>;
type Size = (u32, u32);
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Lists capturable monitors (primary monitor first) and top-level windows (excluding our own).
pub fn list_sources() -> Vec<Source> {
    let mut out = Vec::new();
    for (i, m) in Monitor::enumerate().unwrap_or_default().into_iter().enumerate() {
        let (w, h) = (m.width().unwrap_or(0), m.height().unwrap_or(0));
        let name = m.device_string().unwrap_or_default();
        out.push(Source {
            id: SourceId::Monitor(m.as_raw_hmonitor() as isize),
            label: format!("Display {} ({w}x{h}) {name}", i + 1).trim_end().to_string(),
        });
    }
    let primary = Monitor::primary().ok().map(|m| SourceId::Monitor(m.as_raw_hmonitor() as isize));
    if let Some(i) = out.iter().position(|s| Some(s.id) == primary) {
        out[..=i].rotate_right(1);
    }
    let own_pid = std::process::id();
    for w in Window::enumerate().unwrap_or_default() {
        let Ok(title) = w.title() else { continue };
        if title.trim().is_empty() || w.process_id().ok() == Some(own_pid) || cloaked(&w) {
            continue;
        }
        let process = w.process_id().ok().and_then(process_exe).unwrap_or_default();
        out.push(Source { id: SourceId::Window(w.as_raw_hwnd() as isize), label: format!("{title} - {process}") });
    }
    out
}

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub index: usize,
    pub is_primary: bool,
    pub hmonitor: isize,
    pub rect: [i32; 4],
    pub dpi: u32,
    pub refresh_hz: u32,
    pub friendly_name: String,
}

#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub exe: String,
    pub rect: [i32; 4],
    pub is_minimized: bool,
    pub icon_bgra: Option<(u32, u32, Vec<u8>)>,
}

/// Lists active monitors ordered primary-first, matching `list_sources` and `resolve_source`.
pub fn list_monitors() -> Vec<MonitorInfo> {
    let mut raw: Vec<MonitorInfo> = Vec::new();
    let edid_names = display_friendly_names();
    let primary = Monitor::primary().ok().map(|m| m.as_raw_hmonitor() as isize);

    for m in Monitor::enumerate().unwrap_or_default() {
        let hmon = m.as_raw_hmonitor() as isize;
        let mut ex = MONITORINFOEXW::default();
        ex.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !unsafe { GetMonitorInfoW(HMONITOR(hmon as *mut _), (&raw mut ex).cast()) }.as_bool() {
            continue;
        }
        let r = ex.monitorInfo.rcMonitor;
        let dev_len = ex.szDevice.iter().position(|&c| c == 0).unwrap_or(ex.szDevice.len());
        let device_name = String::from_utf16_lossy(&ex.szDevice[..dev_len]);
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = unsafe { GetDpiForMonitor(HMONITOR(hmon as *mut _), MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        let refresh_hz = display_refresh_hz(&ex.szDevice);
        let friendly_name = edid_names
            .get(&device_name)
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| m.device_string().ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| device_name.clone());
        let is_primary = Some(hmon) == primary || (ex.monitorInfo.dwFlags & 1 != 0);
        raw.push(MonitorInfo {
            index: 0,
            is_primary,
            hmonitor: hmon,
            rect: [r.left, r.top, r.right, r.bottom],
            dpi: dpi_x.max(96),
            refresh_hz,
            friendly_name,
        });
    }

    if let Some(i) = raw.iter().position(|m| Some(m.hmonitor) == primary) {
        raw[..=i].rotate_right(1);
    }
    for (i, m) in raw.iter_mut().enumerate() {
        m.index = i;
    }
    raw
}

fn display_refresh_hz(device: &[u16]) -> u32 {
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    if unsafe { EnumDisplaySettingsW(windows::core::PCWSTR(device.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
        dm.dmDisplayFrequency
    } else {
        60
    }
}

fn display_friendly_names() -> HashMap<String, String> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
        QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };

    let mut out = HashMap::new();
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) }.is_err() {
        return out;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    if unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    }
    .is_err()
    {
        return out;
    }
    paths.truncate(path_count as usize);

    for path in &paths {
        let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        src.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        src.header.adapterId = path.sourceInfo.adapterId;
        src.header.id = path.sourceInfo.id;
        if unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } != 0 {
            continue;
        }
        let gdi_len = src.viewGdiDeviceName.iter().position(|&c| c == 0).unwrap_or(src.viewGdiDeviceName.len());
        let gdi_name = String::from_utf16_lossy(&src.viewGdiDeviceName[..gdi_len]);

        let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        tgt.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        tgt.header.adapterId = path.targetInfo.adapterId;
        tgt.header.id = path.targetInfo.id;
        if unsafe { DisplayConfigGetDeviceInfo(&mut tgt.header) } != 0 {
            continue;
        }
        let name_len = tgt
            .monitorFriendlyDeviceName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(tgt.monitorFriendlyDeviceName.len());
        let friendly = String::from_utf16_lossy(&tgt.monitorFriendlyDeviceName[..name_len]).trim().to_owned();
        if !gdi_name.is_empty() && !friendly.is_empty() {
            out.insert(gdi_name, friendly);
        }
    }
    out
}

/// Lists capturable top-level windows with bounds and optional 32x32 BGRA app icons.
pub fn list_windows(include_icons: bool) -> Vec<WindowInfo> {
    let own_pid = std::process::id();
    let mut out = Vec::new();
    for w in Window::enumerate().unwrap_or_default() {
        let Ok(title) = w.title() else { continue };
        if title.trim().is_empty() || w.process_id().ok() == Some(own_pid) || cloaked(&w) {
            continue;
        }
        let hwnd_raw = w.as_raw_hwnd() as isize;
        let hwnd = HWND(hwnd_raw as *mut _);
        let pid = w.process_id().ok();
        let exe_path = pid.and_then(process_path);
        let exe = exe_path
            .as_deref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let rect = window_bounds(hwnd_raw).unwrap_or([0, 0, 0, 0]);
        let is_minimized = unsafe { IsIconic(hwnd) }.as_bool();
        let icon_bgra = include_icons
            .then(|| extract_window_icon(hwnd, exe_path.as_deref()))
            .flatten();
        out.push(WindowInfo {
            hwnd: hwnd_raw,
            title,
            exe,
            rect,
            is_minimized,
            icon_bgra,
        });
    }
    out
}

/// Returns physical visible window bounds matching Windows Graphics Capture.
pub fn window_bounds(hwnd: isize) -> Option<[i32; 4]> {
    let hwnd = HWND(hwnd as *mut _);
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return None;
    }
    let mut rect = RECT::default();
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .is_ok()
        || unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok();
    ok.then_some([rect.left, rect.top, rect.right, rect.bottom])
}

/// Whether the window is still open.
pub fn window_open(hwnd: isize) -> bool {
    unsafe { IsWindow(Some(HWND(hwnd as *mut _))) }.as_bool()
}

fn process_path(pid: u32) -> Option<std::path::PathBuf> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    let read = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(path.as_mut_ptr()), &mut len) };
    let _ = unsafe { CloseHandle(process) };
    read.ok()?;
    Some(std::path::PathBuf::from(String::from_utf16_lossy(&path[..len as usize])))
}

fn process_exe(pid: u32) -> Option<String> {
    Some(process_path(pid)?.file_name()?.to_string_lossy().into_owned())
}

fn extract_window_icon(hwnd: HWND, exe_path: Option<&std::path::Path>) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        for kind in [ICON_SMALL2, ICON_SMALL, ICON_BIG] {
            let mut result = 0usize;
            if SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                30,
                Some(&mut result),
            )
            .0 != 0
                && result != 0
            {
                if let Some(px) = super::cursor::rasterize_icon(HICON(result as *mut _), Some((32, 32))) {
                    return Some(px);
                }
            }
        }
        for idx in [GCLP_HICONSM, GCLP_HICON] {
            let raw = GetClassLongPtrW(hwnd, idx);
            if raw != 0 {
                if let Some(px) = super::cursor::rasterize_icon(HICON(raw as *mut _), Some((32, 32))) {
                    return Some(px);
                }
            }
        }
        if let Some(path) = exe_path {
            let hpath = windows::core::HSTRING::from(path.as_os_str());
            let mut shfi = SHFILEINFOW::default();
            let ok = SHGetFileInfoW(
                &hpath,
                windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut shfi),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_SMALLICON,
            );
            if ok != 0 && !shfi.hIcon.is_invalid() {
                let px = super::cursor::rasterize_icon(shfi.hIcon, Some((32, 32)));
                let _ = DestroyIcon(shfi.hIcon);
                return px;
            }
        }
        None
    }
}

fn cloaked(window: &Window) -> bool {
    let mut cloaked = 0u32;
    let hwnd = HWND(window.as_raw_hwnd());
    let read = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32) };
    read.is_ok() && cloaked != 0
}

/// State shared between the capture thread, the audio mixer, and the daemon.
pub struct Shared {
    route: std::sync::atomic::AtomicU8,
    timing: Option<Timing>,
    pub frames: AtomicU64,
    /// Drives video and audio timestamps.
    pub clock: Arc<Clock>,
    /// Set once the encoder is pulling samples and the clock has started.
    pub encoder_ready: Arc<AtomicBool>,
    pub encoder: std::sync::RwLock<Option<Encoder>>,
    /// Recording file and replay buffer outputs (may be toggled before the encoder exists).
    pub outputs: Arc<Mutex<Outputs>>,
    /// Capture size and encoded size, known once the encoder exists.
    pub sizes: Mutex<Option<(Size, Size)>>,
    /// Actual codec opened on the capture GPU (differs from configured codec on fallback).
    pub active_codec: Mutex<Option<crate::config::VideoCodec>>,
    /// Warning emitted when a configured codec falls back to H.264 on first frame.
    pub fallback_notice: Mutex<Option<String>>,
    /// In-process hook backend used and rendered game swap count when active.
    pub hook_stats: Mutex<Option<(&'static str, u64)>>,
    on_end: Option<WakeCallback>,
}

// Optional, aggregate-only telemetry. No file operations on a capture thread.
#[derive(Default)]
struct Timing {
    conversion: [AtomicU64; 32],
    arrival_age: [AtomicU64; 32],
}

impl Timing {
    fn add(hist: &[AtomicU64; 32], duration: Duration) {
        hist[(duration.as_micros() / 500).min(31) as usize].fetch_add(1, Ordering::Relaxed);
    }

    fn p95(hist: &[AtomicU64; 32]) -> f32 {
        let bins = hist.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        let mut target = (bins.iter().sum::<u64>() * 95).div_ceil(100);
        if target == 0 { return 0.0; }
        for (i, count) in bins.into_iter().enumerate() {
            if count >= target { return (i + 1) as f32 * 0.5; }
            target -= count;
        }
        16.0
    }
}

impl Shared {
    pub fn route(&self) -> &'static str {
        match self.route.load(Ordering::Relaxed) {
            1 => "DXGI",
            2 => "WGC",
            3 => "Game",
            _ => "Starting",
        }
    }

    pub fn performance_sample(&self) -> Option<String> {
        let timing = self.timing.as_ref()?;
        let guard = self.encoder.read().ok()?;
        let encoder = guard.as_ref()?;
        let (encoded, lagged) = encoder.stats();
        Some(format!("{} {} frames={} submitted={} lagged={} submit_p95_ms={} age_p95_ms={}",
            self.route(), encoder.active_backend().label(), self.frames.load(Ordering::Relaxed),
            encoded, lagged, Timing::p95(&timing.conversion), Timing::p95(&timing.arrival_age)))
    }

    fn new(on_end: Option<WakeCallback>) -> Self {
        Self {
            route: std::sync::atomic::AtomicU8::new(0),
            timing: std::env::var_os("SLIMFRAMES_PERF_LOG").map(|_| Timing::default()),
            frames: AtomicU64::new(0),
            clock: Arc::new(Clock::new()),
            encoder_ready: Arc::new(AtomicBool::new(false)),
            encoder: std::sync::RwLock::new(None),
            outputs: Arc::default(),
            sizes: Mutex::new(None),
            active_codec: Mutex::new(None),
            fallback_notice: Mutex::new(None),
            hook_stats: Mutex::new(None),
            on_end,
        }
    }
}

struct Flags {
    shared: Arc<Shared>,
    record: Option<RecordConfig>,
    fps: u32,
    cfr: bool,
    game_priority: bool,
    display_luid: Option<windows::Win32::Foundation::LUID>,
    is_window_capture: bool,
}

fn transfer_height(rec: &Option<RecordConfig>) -> u32 {
    // Only downscale when a source crop does not depend on exact coordinates.
    rec.as_ref().filter(|r| r.region.is_none()).and_then(|r| r.resolution.height_limit()).unwrap_or(0)
}

#[derive(Default)]
struct FrameBudget {
    misses: u32,
    clean: u32,
    reduced: bool,
    next: Option<Instant>,
}

impl FrameBudget {
    fn observe(&mut self, slow: bool, now: Instant, fps: u32) {
        if slow {
            self.clean = 0;
            self.misses = self.misses.saturating_add(1).min(3);
            if self.misses >= 3 { self.reduced = true; }
        } else {
            self.clean = self.clean.saturating_add(1);
            self.misses = self.misses.saturating_sub(1);
            if self.clean >= fps.max(1) { self.reduced = false; self.misses = 0; }
        }
        self.next = self.reduced.then(|| now + Duration::from_secs_f64(1.7 / fps.max(1) as f64));
    }

    fn divisor(&self) -> u32 {
        if self.reduced { 2 } else { 1 }
    }
}

struct Sink {
    flags: Flags,
    budget: FrameBudget,
    region: Option<(u32, u32)>,
    canvas_base: Option<Size>,
    display_luid: Option<windows::Win32::Foundation::LUID>,
}

struct Handler(Sink);

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Flags;
    type Error = BoxError;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self(Sink::new(ctx.flags, None)))
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _control: InternalCaptureControl) -> Result<(), Self::Error> {
        self.0.frame(frame.device(), frame.device_context(), frame.as_raw_texture(), None, false).map(|_| ())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.0.ended();
        Ok(())
    }
}

struct WindowCapture {
    stop: Arc<AtomicBool>,
    thread_id: u32,
    thread: Option<JoinHandle<Result<(), String>>>,
}

struct WindowOptions {
    fps: u32,
    cursor: bool,
    game_priority: bool,
    game_capture: GameCaptureMode,
    game_capture_apps: Vec<String>,
    opengl_capture_mode: OpenGlCaptureMode,
    interval: MinimumUpdateIntervalSettings,
}

impl WindowCapture {
    fn start(window: isize, options: WindowOptions, flags: Flags) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (started, is_started) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("window-capture".into())
            .spawn({
                let stop = stop.clone();
                move || capture_window(HWND(window as *mut _), &options, Sink::new(flags, None), &stop, started)
            })
            .map_err(|e| e.to_string())?;
        match is_started.recv() {
            Ok(thread_id) => Ok(Self { stop, thread_id, thread: Some(thread) }),
            Err(_) => match thread.join() {
                Ok(Err(e)) => Err(e),
                Ok(Ok(())) => Ok(Self { stop, thread_id: 0, thread: None }),
                Err(_) => Err("window capture crashed".into()),
            },
        }
    }

    fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn stop(mut self) -> Result<(), String> {
        self.end()
    }

    fn end(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        let Some(thread) = self.thread.take() else { return Ok(()) };
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM::default(), LPARAM::default()) };
        thread.join().unwrap_or_else(|_| Err("window capture crashed".into()))
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

type NoDuplication = Option<(isize, Option<Instant>)>;

fn capture_window(window: HWND, options: &WindowOptions, mut sink: Sink, stop: &AtomicBool, started: mpsc::Sender<u32>) -> Result<(), String> {
    super::sys::init_com();
    let _mm = super::sys::boost_capture_thread(options.game_priority);
    let queue = DispatcherQueueOptions {
        dwSize: size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_NONE,
    };
    let controller = unsafe { CreateDispatcherQueueController(queue) }.map_err(|e| e.to_string())?;
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    let (device, context) = match device_for(monitor.0 as isize) {
        Ok(d) => {
            sink.display_luid = adapter_luid(&d.0).ok();
            d
        }
        Err(_) => create_d3d_device().map_err(|e| e.to_string())?,
    };
    let _ = unsafe { context.cast::<ID3D11Multithread>().map_err(|e| e.to_string())?.SetMultithreadProtected(true) };
    let thread_id = unsafe { GetCurrentThreadId() };
    let target_height = transfer_height(&sink.flags.record);
    let handler = Arc::new(parking_lot::Mutex::new(Handler(sink)));
    let mut started = Some(started);
    let hook_allowed = handler.lock().0.flags.record.as_ref().is_none_or(|r| r.region.is_none());
    if hook_allowed
        && let Some(candidate) = hook::check_window_candidate(window, options.game_capture, &options.game_capture_apps, true)
        && let Ok(mut conn) = HookConnection::connect(
            &candidate,
            options.fps,
            hook::gl_backend_from_config(options.opengl_capture_mode),
            target_height,
            &device,
        )
    {
        if let Some(s) = started.take() { let _ = s.send(thread_id); }
        let hook_res = run_window_hook_loop(window, &device, &context, options.cursor, &handler, &mut conn, stop);
        let (api, swaps) = conn.api_and_swaps();
        *handler.lock().0.flags.shared.hook_stats.lock().unwrap() = Some((hook_api_label(api), swaps));
        drop(conn);
        // A loaded hook is not proof that the game publishes images. Keep
        // the window target and fall back to the usual Windows path on timeout.
        if !matches!(hook_res, Ok(false)) {
            shut_down(&controller);
            return hook_res.map(|_| ());
        }
    }
    let unusable = Arc::new(Mutex::new(None));
    let mut on_frame: OnFrame = Box::new({
        let (handler, unusable) = (handler.clone(), unusable.clone());
        move |device: &_, context: &_, texture: &_, cursor: Option<CursorSample>| {
            let used = handler.lock().0.frame(device, context, texture, cursor, true);
            if let Err(e) = &used {
                *unusable.lock().unwrap() = Some(e.to_string());
            }
            used
        }
    });
    let timer = unsafe { SetTimer(None, 0, 250, None) };
    let mut no_duplication: NoDuplication = None;
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        if let Some(monitor) = fills_screen(window).filter(|&m| may_duplicate(no_duplication, m)) {
            match Screen::open_on(monitor, &device) {
                Ok(screen) => {
                    if let Some(s) = started.take() {
                        let _ = s.send(thread_id);
                    }
                    let ran = screen.run(options.fps, options.cursor, stop, &mut || fills_screen(window) == Some(monitor), &mut on_frame);
                    if let Some(e) = unusable.lock().unwrap().take() {
                        break Err(e);
                    }
                    if ran.is_err() {
                        no_duplication = Some((monitor, None));
                    }
                    continue;
                }
                Err(e) => {
                    let wait = if e.code() == DXGI_ERROR_UNSUPPORTED { 10 } else { 2 };
                    let again = (e.code() != E_INVALIDARG).then(|| Instant::now() + Duration::from_secs(wait));
                    no_duplication = Some((monitor, again));
                }
            }
        }
        if !window_open(window.0 as isize) {
            handler.lock().0.ended();
            break Ok(());
        }
        let failed = Arc::new(parking_lot::Mutex::new(None));
        let capture = match capture_with_border(window, options, &device, &context, &handler, thread_id, &failed) {
            Ok(c) => c,
            Err(_) if !window_open(window.0 as isize) || unsafe { !IsWindowVisible(window).as_bool() } => {
                handler.lock().0.ended();
                break Ok(());
            }
            Err(e) => break Err(e),
        };
        if let Some(s) = started.take() {
            let _ = s.send(thread_id);
        }
        let fills = pump(|| fills_screen(window).is_some_and(|m| may_duplicate(no_duplication, m)));
        let ended = capture.halt_handle().load(Ordering::Relaxed);
        capture.stop_capture();
        if let Some(e) = failed.lock().take() {
            break Err(e.to_string());
        }
        if ended && !fills && fills_screen(window).is_none_or(|m| !may_duplicate(no_duplication, m)) {
            handler.lock().0.ended();
            break Ok(());
        }
    };
    unsafe {
        let _ = KillTimer(None, timer);
    }
    shut_down(&controller);
    result
}

fn may_duplicate(no_duplication: NoDuplication, monitor: isize) -> bool {
    match no_duplication {
        Some((m, until)) if m == monitor => until.is_some_and(|t| Instant::now() >= t),
        _ => true,
    }
}

fn capture_with_border(
    window: HWND,
    options: &WindowOptions,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    handler: &Arc<parking_lot::Mutex<Handler>>,
    thread_id: u32,
    failed: &Arc<parking_lot::Mutex<Option<BoxError>>>,
) -> Result<GraphicsCaptureApi, String> {
    let cursor = if options.cursor { CursorCaptureSettings::WithCursor } else { CursorCaptureSettings::WithoutCursor };
    let start = |border| -> Result<GraphicsCaptureApi, String> {
        let item = Window::from_raw_hwnd(window.0).try_into().map_err(|e: windows::core::Error| e.to_string())?;
        let mut capture = GraphicsCaptureApi::new(
            device.clone(),
            context.clone(),
            item,
            handler.clone(),
            cursor,
            border,
            SecondaryWindowSettings::Default,
            options.interval,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            thread_id,
            failed.clone(),
        )
        .map_err(|e| e.to_string())?;
        capture.start_capture().map_err(|e| e.to_string())?;
        Ok(capture)
    };
    start(DrawBorderSettings::WithoutBorder).or_else(|_| start(DrawBorderSettings::Default))
}

fn pump(fills: impl Fn() -> bool) -> bool {
    let mut message = MSG::default();
    let mut looks = 0;
    loop {
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            -1 | 0 => return false,
            _ if message.message == WM_TIMER && message.hwnd.is_invalid() => {
                looks = if fills() { looks + 1 } else { 0 };
                if looks == 2 {
                    return true;
                }
            }
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    }
}

fn shut_down(controller: &DispatcherQueueController) {
    let mut message = MSG::default();
    while unsafe { PeekMessageW(&mut message, None, WM_QUIT, WM_QUIT, PM_REMOVE) }.as_bool() {}
    let Ok(done) = controller.ShutdownQueueAsync() else { return };
    let quit = AsyncActionCompletedHandler::new(|_, _| {
        unsafe { PostQuitMessage(0) };
        Ok(())
    });
    if done.SetCompleted(&quit).is_ok() {
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

fn fills_screen(window: HWND) -> Option<isize> {
    unsafe {
        if !shown(window) {
            return None;
        }
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if monitor.is_invalid() || !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        GetWindowRect(window, &mut rect).ok()?;
        if rect != info.rcMonitor {
            return None;
        }
        let mut above = GetWindow(window, GW_HWNDPREV);
        while let Ok(other) = above {
            if shown(other) && !owned_by(other, window) && !click_through(other) {
                let mut r = RECT::default();
                if GetWindowRect(other, &mut r).is_ok() && r.left < rect.right && r.right > rect.left && r.top < rect.bottom && r.bottom > rect.top {
                    return None;
                }
            }
            above = GetWindow(other, GW_HWNDPREV);
        }
        Some(monitor.0 as isize)
    }
}

fn shown(window: HWND) -> bool {
    unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() && !cloaked(&Window::from_raw_hwnd(window.0)) }
}

fn owned_by(other: HWND, window: HWND) -> bool {
    let mut owner = unsafe { GetWindow(other, GW_OWNER) };
    for _ in 0..8 {
        match owner {
            Ok(o) if o == window => return true,
            Ok(o) => owner = unsafe { GetWindow(o, GW_OWNER) },
            Err(_) => return false,
        }
    }
    false
}

fn click_through(window: HWND) -> bool {
    let style = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32;
    style & WS_EX_TRANSPARENT.0 != 0 && style & WS_EX_LAYERED.0 != 0
}

fn monitor_bounds(monitor: isize) -> Option<Size> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(HMONITOR(monitor as *mut _), &mut info).as_bool() } {
        let w = (info.rcMonitor.right - info.rcMonitor.left).max(0) as u32;
        let h = (info.rcMonitor.bottom - info.rcMonitor.top).max(0) as u32;
        (w >= 2 && h >= 2).then_some((w, h))
    } else {
        None
    }
}

// On integrated Intel graphics WGL ownership changes can stall the game for
// several ms even with a free texture. Keep the monitor route out of Java's
// render loop in Auto. An explicit window or transfer mode still opts in.
fn intel_integrated(device: &ID3D11Device) -> bool {
    let Ok(desc) = (unsafe { device.cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice>()
        .and_then(|d| d.GetAdapter()).and_then(|a| a.GetDesc()) }) else { return false };
    let name = String::from_utf16_lossy(&desc.Description).to_ascii_lowercase();
    desc.VendorId == 0x8086 && (name.contains("hd graphics") || name.contains("iris"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Foreground {
    hwnd: isize,
    pid: u32,
    tid: u32,
}

impl Foreground {
    fn current() -> Option<Self> {
        let hwnd = unsafe { GetForegroundWindow() };
        let mut pid = 0;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (tid != 0 && pid != 0).then_some(Self { hwnd: hwnd.0 as isize, pid, tid })
    }

    fn window(self) -> HWND { HWND(self.hwnd as *mut _) }
}

// Heavy process, service and module checks run on a separate worker. A focus
// transition invalidates even a still-fresh approval. Never reuse a late answer.
struct Discovery {
    request: mpsc::SyncSender<(Foreground, u64)>,
    response: mpsc::Receiver<(u64, bool)>,
    current: Option<Foreground>,
    serial: u64,
    pending: bool,
    checked: Option<(Instant, bool)>,
    geometry: Option<(Instant, bool)>,
    monitor: isize,
    small: bool,
}

impl Discovery {
    fn start(monitor: isize, mode: GameCaptureMode, small: bool, apps: Vec<String>, prefer_desktop: bool) -> Self {
        let (request, jobs) = mpsc::sync_channel::<(Foreground, u64)>(1);
        let (results, response) = mpsc::channel();
        let _ = thread::Builder::new().name("game-discovery".into()).spawn(move || {
            let _background = super::sys::BackgroundThreadGuard::new();
            while let Ok((key, serial)) = jobs.recv() {
                if Foreground::current() != Some(key) {
                    let _ = results.send((serial, false));
                    continue;
                }
                let desktop = prefer_desktop && process_exe(key.pid)
                    .is_some_and(|n| n.eq_ignore_ascii_case("javaw.exe") || n.eq_ignore_ascii_case("java.exe"));
                let ok = !desktop && hook::check_window_candidate(key.window(), mode, &apps, false)
                    .is_some_and(|c| c.pid == key.pid && c.tid == key.tid);
                if results.send((serial, ok)).is_err() { break; }
            }
        });
        Self { request, response, current: None, serial: 0, pending: false, checked: None, geometry: None, monitor, small }
    }

    fn candidate(&mut self, failed: &HashMap<u32, Instant>) -> Option<HookCandidate> {
        let key = Foreground::current();
        if self.current != key {
            self.current = key;
            self.invalidate();
            self.geometry = None;
        }
        let key = key?;
        let hwnd = key.window();
        if failed.get(&key.pid).is_some_and(|t| t.elapsed() < Duration::from_secs(5)) { return None; }
        if self.geometry.is_none_or(|(t, _)| t.elapsed() >= Duration::from_millis(100)) {
            let eligible = shown(hwnd)
                && unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) }.0 as isize == self.monitor
                && (self.small || unsafe { IsZoomed(hwnd).as_bool() } || fills_screen(hwnd) == Some(self.monitor));
            self.geometry = Some((Instant::now(), eligible));
            if !eligible { self.invalidate(); }
        }
        if !self.geometry?.1 { return None; }
        while let Ok((serial, ok)) = self.response.try_recv() {
            if serial == self.serial {
                self.checked = Some((Instant::now(), ok));
                self.pending = false;
            }
        }
        if !self.pending && self.checked.is_none_or(|(t, _)| t.elapsed() >= Duration::from_millis(750)) {
            self.pending = self.request.try_send((key, self.serial)).is_ok();
        }
        let (time, approved) = self.checked?;
        (approved && time.elapsed() < Duration::from_secs(2)).then_some(HookCandidate { hwnd, pid: key.pid, tid: key.tid })
    }

    fn invalidate(&mut self) {
        self.serial = self.serial.wrapping_add(1);
        self.pending = false;
        self.checked = None;
    }
}

fn hook_api_label(api: hook_ipc::HookApi) -> &'static str {
    match api {
        hook_ipc::HookApi::OpenGlInterop => "OpenGL WGL_NV_DX_interop2",
        hook_ipc::HookApi::OpenGlPbo => "OpenGL Triple-PBO",
        hook_ipc::HookApi::D3d1011 => "Direct3D 10/11",
        hook_ipc::HookApi::D3d12 => "Direct3D 12",
        hook_ipc::HookApi::Unknown => "Hook Initializing",
    }
}

fn drain_window_messages(stop: &AtomicBool) -> bool {
    let mut msg = MSG::default();
    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        if msg.message == WM_QUIT {
            stop.store(true, Ordering::Release);
            return false;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    !stop.load(Ordering::Acquire)
}

fn run_window_hook_loop(
    window: HWND,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    cursor: bool,
    handler: &Arc<parking_lot::Mutex<Handler>>,
    conn: &mut HookConnection,
    stop: &AtomicBool,
) -> Result<bool, String> {
    let mut last_frame = Instant::now();
    while !stop.load(Ordering::Acquire) {
        if !drain_window_messages(stop) {
            break;
        }
        if !window_open(window.0 as isize) {
            handler.lock().0.ended();
            return Ok(true);
        }
        if last_frame.elapsed() > Duration::from_secs(3) {
            return Ok(false);
        }
        let events = [conn.frame_event()];
        let _ = unsafe { MsgWaitForMultipleObjectsEx(Some(&events), 32, QS_ALLINPUT, MWMO_ALERTABLE) };
        conn.set_rate_divisor(handler.lock().0.budget.divisor());
        if let Err(e) = conn.poll(device, context, cursor, |active_dev, active_ctx, tex, size, cur, flip_y, q, pts| {
            last_frame = Instant::now();
            handler
                .lock()
                .0
                .frame_with_query(active_dev, active_ctx, tex, size, cur, flip_y, Some(q), pts, true)
                .map_err(|err| err.to_string())
        }) {
            return Err(e);
        }
    }
    Ok(true)
}

struct MonitorHookCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl MonitorHookCapture {
    fn start(monitor: isize, opts: &SessionOptions, shared: &Arc<Shared>) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (started, is_started) = mpsc::channel();
        let flag_cfg = flags(opts, shared);
        let fps = opts.fps;
        let cursor = opts.cursor;
        let game_priority = opts.game_priority;
        let game_capture = opts.game_capture;
        let small_windows = opts.game_capture_small_windows;
        let allowlist = opts.game_capture_apps.clone();
        let backend = hook::gl_backend_from_config(opts.opengl_capture_mode);
        let target_height = transfer_height(&opts.record);
        let region_set = opts.record.as_ref().is_some_and(|r| r.region.is_some());

        let thread = thread::Builder::new()
            .name("monitor-hook-capture".into())
            .spawn({
                let stop = stop.clone();
                let shared = shared.clone();
                move || {
                    super::sys::init_com();
                    let _mm = super::sys::boost_capture_thread(game_priority);
                    let Ok((device, context)) = device_for(monitor) else {
                        let _ = started.send(Err("display device unavailable".into()));
                        return Ok(());
                    };
                    if let Ok(lock) = context.cast::<ID3D11Multithread>() {
                        let _ = unsafe { lock.SetMultithreadProtected(true) };
                    }
                    super::sys::boost_gpu_device(&device, game_priority);
                    let prefer_desktop = game_priority && backend == hook_ipc::GlBackend::Auto && intel_integrated(&device);
                    let apps = allowlist.clone();
                    let mut discovery = Discovery::start(monitor, game_capture, small_windows, allowlist, prefer_desktop);
                    let initial_dup = match Screen::open_on(monitor, &device) {
                        Ok(s) => Some(s),
                        Err(e) => {
                            let _ = started.send(Err(e.to_string()));
                            return Ok(());
                        }
                    };
                    let _ = started.send(Ok(()));

                    let base = monitor_bounds(monitor);
                    let mut initial_sink = Sink::new(flag_cfg, base);
                    initial_sink.display_luid = adapter_luid(&device).ok();
                    let handler = Arc::new(parking_lot::Mutex::new(Handler(initial_sink)));
                    let mut cached_hooks: HashMap<u32, HookConnection> = HashMap::new();
                    let mut failed_pids: HashMap<u32, Instant> = HashMap::new();
                    let mut preopened_screen = initial_dup;

                    let res = loop {
                        if stop.load(Ordering::Acquire) {
                            break Ok(());
                        }
                        let candidate = if region_set {
                            None
                        } else {
                            discovery.candidate(&failed_pids)
                        };

                        if let Some(cand) = candidate {
                            cached_hooks.retain(|pid, c| window_open(c.hwnd.0 as isize) && (*pid != cand.pid || c.hwnd == cand.hwnd));
                            // Require a fresh safety check at the attachment/resume boundary.
                            if !hook::check_window_candidate(cand.hwnd, game_capture, &apps, false)
                                .is_some_and(|c| c.pid == cand.pid && c.tid == cand.tid)
                            {
                                discovery.invalidate();
                                continue;
                            }
                            let connected = if cached_hooks.contains_key(&cand.pid) {
                                Ok(())
                            } else {
                                match HookConnection::connect(&cand, fps, backend, target_height, &device) {
                                    Ok(c) => {
                                        cached_hooks.insert(cand.pid, c);
                                        Ok(())
                                    }
                                    Err(e) => Err(e),
                                }
                            };
                            if let Err(_) = connected {
                                failed_pids.insert(cand.pid, Instant::now());
                                discovery.invalidate();
                            } else if let Some(conn) = cached_hooks.get_mut(&cand.pid) {
                                conn.set_backend(backend);
                                conn.set_active(true);
                                let mut last_frame = Instant::now();
                                let mut err_out = Ok(());
                                while !stop.load(Ordering::Acquire) {
                                    let still_eligible = discovery.candidate(&failed_pids)
                                        .is_some_and(|c| c.pid == cand.pid && c.hwnd == cand.hwnd);
                                    if !still_eligible {
                                        break;
                                    }
                                    let _ = unsafe { WaitForSingleObject(conn.frame_event(), 32) };
                                    if Foreground::current().is_none_or(|k| k.hwnd != cand.hwnd.0 as isize || k.pid != cand.pid) {
                                        discovery.invalidate();
                                        break;
                                    }
                                    if last_frame.elapsed() > Duration::from_secs(3) {
                                        failed_pids.insert(cand.pid, Instant::now());
                                        discovery.invalidate();
                                        break;
                                    }
                                    conn.set_rate_divisor(handler.lock().0.budget.divisor());
                                    if let Err(e) = conn.poll(&device, &context, cursor, |active_dev, active_ctx, tex, size, cur, flip_y, q, pts| {
                                        last_frame = Instant::now();
                                        handler
                                            .lock()
                                            .0
                                            .frame_with_query(active_dev, active_ctx, tex, size, cur, flip_y, Some(q), pts, true)
                                            .map_err(|err| err.to_string())
                                    }) {
                                        err_out = Err(e);
                                        break;
                                    }
                                }
                                conn.set_active(false);
                                let (api, swaps) = conn.api_and_swaps();
                                *shared.hook_stats.lock().unwrap() = Some((hook_api_label(api), swaps));
                                if let Err(e) = err_out {
                                    break Err(e);
                                }
                                continue;
                            }
                        }

                        let next_screen = match preopened_screen.take() {
                            Some(s) => Ok(s),
                            None => Screen::open_on(monitor, &device),
                        };
                        match next_screen {
                            Ok(screen) => {
                                let unusable = Arc::new(Mutex::new(None));
                                let mut on_frame: OnFrame = Box::new({
                                    let (handler, unusable) = (handler.clone(), unusable.clone());
                                    move |dev: &_, ctx: &_, tex: &_, cur: Option<CursorSample>| {
                                        let r = handler.lock().0.frame(dev, ctx, tex, cur, true);
                                        if let Err(e) = &r {
                                            *unusable.lock().unwrap() = Some(e.to_string());
                                        }
                                        r
                                    }
                                });
                                let ran = screen.run(
                                    fps,
                                    cursor,
                                    &stop,
                                    &mut || region_set || discovery.candidate(&failed_pids).is_none(),
                                    &mut on_frame,
                                );
                                if let Some(e) = unusable.lock().unwrap().take() {
                                    break Err(e);
                                }
                                if ran.is_err() {
                                    std::thread::sleep(Duration::from_millis(200));
                                }
                            }
                            Err(_) => {
                                std::thread::sleep(Duration::from_millis(200));
                            }
                        }
                    };
                    cached_hooks.clear();
                    if let Some(cb) = &shared.on_end {
                        cb();
                    }
                    res
                }
            })
            .map_err(|e| e.to_string())?;

        match is_started.recv() {
            Ok(Ok(())) => Ok(Self { stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("monitor capture ended unexpectedly".into()),
        }
    }

    fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn stop(mut self) -> Result<(), String> {
        self.end()
    }

    fn end(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        match self.thread.take() {
            Some(t) => t.join().unwrap_or_else(|_| Err("monitor capture crashed".into())),
            None => Ok(()),
        }
    }
}

impl Drop for MonitorHookCapture {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

impl Sink {
    fn new(flags: Flags, canvas_base: Option<Size>) -> Self {
        let display_luid = flags.display_luid;
        Self { flags, budget: FrameBudget::default(), region: None, canvas_base, display_luid }
    }

    /// Forwards a captured D3D11 frame texture directly to the hardware encoder.
    fn frame(&mut self, device: &ID3D11Device, context: &ID3D11DeviceContext, texture: &ID3D11Texture2D, cursor: Option<CursorSample>, paced: bool) -> Result<u32, BoxError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let _ = self.frame_with_query(device, context, texture, (desc.Width, desc.Height), cursor, false, None, 0, paced)?;
        Ok(self.budget.divisor())
    }

    fn frame_with_query(
        &mut self,
        device: &ID3D11Device,
        _context: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        full: Size,
        cursor: Option<CursorSample>,
        flip_y: bool,
        done_query: Option<&ID3D11Query>,
        source_ns: u64,
        paced: bool,
    ) -> Result<bool, BoxError> {
        let shared = &self.flags.shared;
        shared.route.store(if source_ns != 0 { 3 } else if paced { 1 } else { 2 }, Ordering::Relaxed);
        shared.frames.fetch_add(1, Ordering::Relaxed);
        let init_size = self.canvas_base.unwrap_or(full);

        if let Some(rec) = &self.flags.record {
            if shared.encoder.read().unwrap().is_none() {
                let (area, is_region) = match crate::capture::recorded_area(rec.region, init_size)? {
                    Some(r) => {
                        self.region = Some((r.x, r.y));
                        ((r.width, r.height), true)
                    }
                    None => ((init_size.0 & !1, init_size.1 & !1), false),
                };
                let input = if is_region { area } else { crate::config::canvas_size(rec.stretch_16_9, area) };
                let output = rec.resolution.apply(input);
                let fps = self.flags.fps;
                let encode_device = select_encode_device(
                    device,
                    self.display_luid,
                    self.flags.is_window_capture,
                    rec.encoder_gpu,
                    rec.encoder_backend,
                    rec.codec,
                    rec.qsv_low_power,
                );
                let mut created = Encoder::new(
                    &encode_device,
                    EncoderSettings {
                        area,
                        input,
                        output,
                        fps,
                        codec: rec.codec,
                        quality: rec.quality,
                        gop_seconds: rec.keyframe_interval,
                        audio_tracks: rec.audio_tracks,
                        stretch_16_9: rec.stretch_16_9,
                        cfr: self.flags.cfr,
                        game_priority: self.flags.game_priority,
                        qsv_low_power: rec.qsv_low_power,
                        backend: rec.encoder_backend,
                        preset: rec.encoder_preset,
                    },
                    shared.clock.clone(),
                    shared.encoder_ready.clone(),
                    shared.outputs.clone(),
                    shared.on_end.clone(),
                )?;
                let active_codec = created.active_codec();
                let notice = created.take_fallback_notice();
                *shared.active_codec.lock().unwrap() = Some(active_codec);
                if let Some(msg) = notice {
                    *shared.fallback_notice.lock().unwrap() = Some(msg);
                    if let Some(cb) = &shared.on_end {
                        cb();
                    }
                }
                *shared.encoder.write().unwrap() = Some(created);
                *shared.sizes.lock().unwrap() = Some((input, output));
            }
            if let Some(enc) = shared.encoder.read().unwrap().as_ref() {
                let now = Instant::now();
                let adaptive = self.flags.game_priority && !self.flags.cfr && self.flags.fps >= 24;
                if adaptive && !paced && self.budget.next.is_some_and(|next| now < next) {
                    return Ok(false);
                }
                let age = if source_ns != 0 { hook::capture_age(source_ns) } else { Duration::ZERO };
                let accepted = enc.push_frame(texture, full, self.region, cursor, flip_y, done_query, age, paced);
                if let Some(timing) = &shared.timing {
                    Timing::add(&timing.conversion, now.elapsed());
                    if source_ns != 0 { Timing::add(&timing.arrival_age, age); }
                }
                if adaptive {
                    let interval = Duration::from_secs_f64(1.0 / self.flags.fps as f64);
                    self.budget.observe(enc.backlogged() || now.elapsed() + age > interval, now, self.flags.fps);
                }
                return Ok(accepted);
            }
        }
        Ok(false)
    }

    fn ended(&self) {
        if let Some(cb) = &self.flags.shared.on_end {
            cb();
        }
    }
}

enum Control {
    Wgc(CaptureControl<Handler, BoxError>),
    Duplication(Duplication),
    MonitorHook(MonitorHookCapture),
    Window(WindowCapture),
}

impl Control {
    fn is_finished(&self) -> bool {
        match self {
            Self::Wgc(c) => c.is_finished(),
            Self::Duplication(d) => d.is_finished(),
            Self::MonitorHook(m) => m.is_finished(),
            Self::Window(w) => w.is_finished(),
        }
    }

    fn stop(self) -> Result<(), String> {
        match self {
            Self::Wgc(c) if c.is_finished() => c.wait().map_err(|e| e.to_string()),
            Self::Wgc(c) => c.stop().map_err(|e| e.to_string()),
            Self::Duplication(d) => d.stop(),
            Self::MonitorHook(m) => m.stop(),
            Self::Window(w) => w.stop(),
        }
    }
}

pub struct Session {
    control: Option<Control>,
    pub shared: Arc<Shared>,
    _timer: super::sys::HighResTimer,
}

impl Session {
    pub fn start(opts: SessionOptions, on_end: Option<WakeCallback>) -> Result<Self, String> {
        super::sys::boost_daemon_process(opts.game_priority);
        let timer = super::sys::HighResTimer::new();
        let shared = Arc::new(Shared::new(on_end));
        if let SourceId::Monitor(monitor) = opts.source {
            if opts.game_capture != GameCaptureMode::Off {
                if let Ok(m) = MonitorHookCapture::start(monitor, &opts, &shared) {
                    return Ok(Self { control: Some(Control::MonitorHook(m)), shared, _timer: timer });
                }
            }
            let mut sink = Sink::new(flags(&opts, &shared), None);
            let on_frame = Box::new(move |device: &_, context: &_, texture: &_, cursor: Option<CursorSample>| sink.frame(device, context, texture, cursor, true));
            let wake = shared.on_end.clone();
            let on_end = Box::new(move || {
                if let Some(cb) = wake {
                    cb();
                }
            });
            if let Ok(d) = Duplication::start(monitor, opts.fps, opts.cursor, opts.game_priority, on_frame, on_end) {
                return Ok(Self { control: Some(Control::Duplication(d)), shared, _timer: timer });
            }
        }
        if let SourceId::Window(window) = opts.source {
            let options = WindowOptions {
                fps: opts.fps,
                cursor: opts.cursor,
                game_priority: opts.game_priority,
                game_capture: opts.game_capture,
                game_capture_apps: opts.game_capture_apps.clone(),
                opengl_capture_mode: opts.opengl_capture_mode,
                interval: update_interval(opts.fps),
            };
            let mut win_flags = flags(&opts, &shared);
            win_flags.is_window_capture = true;
            let capture = WindowCapture::start(window, options, win_flags)?;
            return Ok(Self { control: Some(Control::Window(capture)), shared, _timer: timer });
        }
        let control = match start_with_border(&opts, &shared, DrawBorderSettings::WithoutBorder) {
            Ok(c) => c,
            Err(_) => start_with_border(&opts, &shared, DrawBorderSettings::Default)?,
        };
        Ok(Self { control: Some(Control::Wgc(control)), shared, _timer: timer })
    }

    pub fn is_finished(&self) -> bool {
        self.control.as_ref().is_none_or(Control::is_finished)
    }

    pub fn stop(mut self) -> (Option<Encoder>, Option<String>) {
        let mut error = None;
        if let Some(control) = self.control.take()
            && let Err(e) = control.stop()
        {
            error = Some(e);
        }
        (self.shared.encoder.write().unwrap().take(), error)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let _ = control.stop();
        }
    }
}

fn flags(opts: &SessionOptions, shared: &Arc<Shared>) -> Flags {
    Flags {
        shared: shared.clone(),
        record: opts.record.clone(),
        fps: opts.fps,
        cfr: opts.cfr,
        game_priority: opts.game_priority,
        display_luid: None,
        is_window_capture: false,
    }
}

fn start_with_border(
    opts: &SessionOptions,
    shared: &Arc<Shared>,
    border: DrawBorderSettings,
) -> Result<CaptureControl<Handler, BoxError>, String> {
    let SourceId::Monitor(monitor) = opts.source else { unreachable!("windows are captured by WindowCapture") };
    let cursor = if opts.cursor { CursorCaptureSettings::WithCursor } else { CursorCaptureSettings::WithoutCursor };
    Handler::start_free_threaded(Settings::new(
        Monitor::from_raw_hmonitor(monitor as *mut _),
        cursor,
        border,
        SecondaryWindowSettings::Default,
        update_interval(opts.fps),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        flags(opts, shared),
    ))
    .map_err(|e| e.to_string())
}

fn update_interval(fps: u32) -> MinimumUpdateIntervalSettings {
    if min_interval_supported() {
        MinimumUpdateIntervalSettings::Custom(Duration::from_secs_f64(1.0 / fps.max(1) as f64))
    } else {
        MinimumUpdateIntervalSettings::Default
    }
}

fn min_interval_supported() -> bool {
    super::sys::init_com();
    GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false)
}

#[cfg(test)]
mod pacing_tests {
    use super::*;

    #[test]
    fn isolated_spike_does_not_throttle_and_sustained_pressure_recovers() {
        let mut budget = FrameBudget::default();
        let now = Instant::now();
        budget.observe(true, now, 60);
        budget.observe(false, now, 60);
        assert_eq!(budget.divisor(), 1);
        for _ in 0..3 { budget.observe(true, now, 60); }
        assert_eq!(budget.divisor(), 2);
        for _ in 0..60 { budget.observe(false, now, 60); }
        assert_eq!(budget.divisor(), 1);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

    use super::*;

    #[test]
    fn the_executable_of_a_process_is_named() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(process_exe(std::process::id()).as_deref(), exe.file_name().and_then(|n| n.to_str()));
        assert_eq!(process_exe(u32::MAX), None);
    }

    #[test]
    fn the_main_screen_comes_first() {
        let Ok(primary) = Monitor::primary() else {
            return eprintln!("skipped, no screen");
        };
        assert_eq!(list_sources().first().map(|s| s.id), Some(SourceId::Monitor(primary.as_raw_hmonitor() as isize)));
    }

    #[test]
    fn a_window_fills_its_screen_only_alone_on_it() {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_HIDE, SW_MINIMIZE, SW_RESTORE, ShowWindow, WINDOW_EX_STYLE,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::w;
        unsafe {
            let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            assert!(GetMonitorInfoW(monitor, &mut info).as_bool());
            let m = info.rcMonitor;
            let (w, h) = (m.right - m.left, m.bottom - m.top);
            let popup = |ex: WINDOW_EX_STYLE, owner: Option<HWND>, x, y, w, h| {
                CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | ex, w!("STATIC"), w!("fills_screen test"), WS_POPUP | WS_VISIBLE, x, y, w, h, owner, None, None, None)
            };
            let Ok(full) = popup(WINDOW_EX_STYLE(0), None, m.left, m.top, w, h) else {
                return eprintln!("skipped, no window can be made here");
            };
            let filled = fills_screen(full);
            if filled.is_none() {
                let _ = DestroyWindow(full);
                return eprintln!("skipped, another window stays on top here");
            }
            let own = popup(WINDOW_EX_STYLE(0), Some(full), m.left + 10, m.top + 10, 200, 100).unwrap();
            let with_own = fills_screen(full);
            let _ = DestroyWindow(own);
            let overlay = popup(WS_EX_LAYERED | WS_EX_TRANSPARENT, None, m.left + 10, m.top + 10, 200, 100).unwrap();
            let with_overlay = fills_screen(full);
            let _ = DestroyWindow(overlay);
            let other = popup(WINDOW_EX_STYLE(0), None, m.right - 50, m.bottom - 50, 40, 40).unwrap();
            let with_other = fills_screen(full);
            let other_fills = fills_screen(other);
            let _ = DestroyWindow(other);
            let wide = popup(WINDOW_EX_STYLE(0), None, m.left - 200, m.top, w + 400, h).unwrap();
            let wide_fills = fills_screen(wide);
            let _ = DestroyWindow(wide);
            let maximized = popup(WINDOW_EX_STYLE(0), None, m.left - 8, m.top - 8, w + 16, h + 16).unwrap();
            let maximized_fills = fills_screen(maximized);
            let _ = DestroyWindow(maximized);
            let _ = ShowWindow(full, SW_MINIMIZE);
            let minimized = fills_screen(full);
            let _ = ShowWindow(full, SW_RESTORE);
            let _ = ShowWindow(full, SW_HIDE);
            let hidden = fills_screen(full);
            let _ = DestroyWindow(full);
            let closed = fills_screen(full);
            let screen = Some(monitor.0 as isize);
            assert_eq!(filled, screen);
            assert_eq!(with_own, screen);
            assert_eq!(with_overlay, screen);
            assert_eq!(with_other, None);
            assert_eq!(other_fills, None);
            assert_eq!(wide_fills, None);
            assert_eq!(maximized_fills, None);
            assert_eq!(minimized, None);
            assert_eq!(hidden, None);
            assert_eq!(closed, None);
        }
    }

    #[test]
    fn a_closed_window_ends_its_capture() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_VISIBLE};
        use windows::core::w;
        let window = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("window capture test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 40, 40, 320, 200, None, None, None, None)
        };
        let Ok(window) = window else { return eprintln!("skipped, no window can be made here") };
        let options = SessionOptions {
            source: SourceId::Window(window.0 as isize),
            fps: 30,
            cursor: false,
            cfr: false,
            game_priority: true,
            game_capture: GameCaptureMode::Off,
            game_capture_small_windows: true,
            game_capture_apps: Vec::new(),
            opengl_capture_mode: OpenGlCaptureMode::Auto,
            record: None,
        };
        let session = match Session::start(options, None) {
            Ok(s) => s,
            Err(e) => {
                let _ = unsafe { DestroyWindow(window) };
                return eprintln!("skipped, the window cannot be captured here: {e}");
            }
        };
        thread::sleep(Duration::from_millis(300));
        assert!(!session.is_finished());
        let _ = unsafe { DestroyWindow(window) };
        let deadline = Instant::now() + Duration::from_secs(3);
        while !session.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(session.is_finished());
        assert_eq!(session.stop().1, None);
    }

    #[test]
    fn asking_windows_survives_another_thread_leaving_com() {
        let (up, is_up) = mpsc::channel();
        let (down, is_down) = mpsc::channel::<()>();
        let keeper = thread::spawn(move || unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            up.send(()).unwrap();
            is_down.recv().unwrap();
            CoUninitialize();
        });
        is_up.recv().unwrap();
        let asked = thread::spawn(move || {
            let first = min_interval_supported();
            down.send(()).unwrap();
            keeper.join().unwrap();
            assert_eq!(min_interval_supported(), first);
        });
        asked.join().unwrap();
    }
}
