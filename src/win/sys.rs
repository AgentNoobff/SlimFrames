//! Windows system helpers for the background daemon (time, single instance, Explorer/editor
//! launch, COM lifetime, native GDI flash HUD, and optional toast notifications).

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::HWND;

pub fn local_time() -> [u32; 6] {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond].map(u32::from)
}

/// Enables Per-Monitor V2 DPI awareness when not already set by the executable manifest.
pub fn ensure_per_monitor_dpi() {
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

fn personalize_dword(name: windows::core::PCWSTR) -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut val = 0u32;
    let mut size = size_of::<u32>() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut val).cast()),
            Some(&mut size),
        )
    };
    err.is_ok().then_some(val)
}

pub fn system_uses_light_theme() -> bool {
    personalize_dword(windows::core::w!("AppsUseLightTheme")).is_some_and(|v| v != 0)
}

/// Opens the native Windows Explorer folder picker initialized to `initial`.
pub fn pick_folder(owner: isize, initial: &Path) -> Option<PathBuf> {
    pick_path(owner, Some(initial), true)
}

pub fn pick_sound(owner: isize, current: Option<&Path>) -> Option<PathBuf> {
    pick_path(owner, current.and_then(Path::parent), false)
}

fn pick_path(owner: isize, initial: Option<&Path>, folders: bool) -> Option<PathBuf> {
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
        IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::core::{HSTRING, w};

    struct StaGuard(bool);
    impl Drop for StaGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    let _sta = StaGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok());
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let mut opts = dialog.GetOptions().ok()? | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR;
        if folders {
            opts |= FOS_PICKFOLDERS;
        } else {
            dialog.SetTitle(w!("Choose a hotkey sound")).ok()?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: w!("Sounds (MP4, M4A, MP3, WAV)"),
                pszSpec: w!("*.mp4;*.m4a;*.mp3;*.wav"),
            }]).ok()?;
        }
        dialog.SetOptions(opts).ok()?;
        if let Some(initial) = initial.filter(|p| p.is_dir()) {
            let folder = HSTRING::from(initial.as_os_str());
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&folder, None) {
                let _ = dialog.SetFolder(&item);
            }
        }
        let owner_hwnd = (owner != 0).then_some(HWND(owner as *mut _));
        if dialog.Show(owner_hwnd).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(pwstr.0.cast()));
        path
    }
}

/// Release builds use the GUI subsystem and reattach to the parent console for `--selftest`.
pub fn attach_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    unsafe {
        AttachConsole(u32::MAX);
    }
}

static SHOW_EVENT: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static EXITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SHOW_WAITER: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> = std::sync::Mutex::new(None);

pub const DAEMON_CLASS: windows::core::PCWSTR = windows::core::w!("SlimFramesDaemonWindow");

pub fn instance_name(settings: Option<&Path>) -> windows::core::HSTRING {
    let key = settings.map_or(String::new(), |p| p.to_string_lossy().to_lowercase());
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    windows::core::HSTRING::from(format!("Local\\slimframes-{hash:016x}"))
}

pub fn single_instance(settings: Option<&Path>) -> bool {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::{CreateEventW, SetEvent};
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowExW, GetWindowThreadProcessId, HWND_MESSAGE};
    let name = instance_name(settings);
    let Ok(event) = (unsafe { CreateEventW(None, false, false, &name) }) else { return true };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            // Transfer the launcher's foreground permission to this profile's running daemon.
            if let Ok(window) = FindWindowExW(Some(HWND_MESSAGE), None, DAEMON_CLASS, &name) {
                let mut pid = 0;
                GetWindowThreadProcessId(window, Some(&mut pid));
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
            }
            let _ = SetEvent(event);
            let _ = CloseHandle(event);
        }
        return false;
    }
    SHOW_EVENT.store(event.0 as isize, Ordering::Release);
    true
}

pub fn on_show_request(show: impl Fn() + Send + 'static) {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    let event = SHOW_EVENT.load(Ordering::Acquire);
    if event == 0 {
        return;
    }
    let waiter = std::thread::Builder::new().name("show-request".into()).stack_size(64 * 1024).spawn(move || {
        let event = HANDLE(event as *mut _);
        while unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 && !EXITING.load(Ordering::Acquire) {
            show();
        }
    });
    *SHOW_WAITER.lock().unwrap_or_else(|e| e.into_inner()) = waiter.ok();
}

pub fn stop_show_requests() {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::SetEvent;
    let event = SHOW_EVENT.swap(0, Ordering::AcqRel);
    if event == 0 {
        return;
    }
    let event = HANDLE(event as *mut _);
    EXITING.store(true, Ordering::Release);
    let _ = unsafe { SetEvent(event) };
    if let Some(waiter) = SHOW_WAITER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = waiter.join();
    }
    let _ = unsafe { CloseHandle(event) };
}

pub fn open_folder(dir: &Path) {
    let _ = fs_ensure_and_open(dir);
}

fn fs_ensure_and_open(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let _ = explorer().raw_arg(quoted(dir)).spawn();
    Ok(())
}

fn explorer() -> Command {
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    let mut dir = [0u16; 260];
    let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut dir)) } as usize;
    match dir.get(..len).filter(|d| !d.is_empty()) {
        Some(dir) => Command::new(PathBuf::from(OsString::from_wide(dir)).join("explorer.exe")),
        None => Command::new("explorer"),
    }
}

fn quoted(path: &Path) -> OsString {
    let mut arg = OsString::from("\"");
    arg.push(path);
    arg.push("\"");
    arg
}

/// Keeps MTA COM alive for the process lifetime so WinRT APIs stay safe across threads.
pub fn init_com() {
    use std::sync::Once;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx};
    static KEEP_MTA: Once = Once::new();
    KEEP_MTA.call_once(|| {
        let _ = unsafe { CoIncrementMTAUsage() };
    });
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// Prevents Windows 11 from throttling this windowless background daemon's timer resolution
/// or CPU scheduling while a game is focused, and sets process + GPU scheduling priority.
pub fn boost_daemon_process(game_priority: bool) {
    use std::sync::Once;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, NORMAL_PRIORITY_CLASS,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetPriorityClass, SetProcessInformation,
    };
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn D3DKMTSetProcessSchedulingPriorityClass(hprocess: HANDLE, priority: i32) -> i32;
    }
    static POWER_THROTTLE_OFF: Once = Once::new();
    POWER_THROTTLE_OFF.call_once(|| unsafe {
        let process = GetCurrentProcess();
        let mut state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        if SetProcessInformation(
            process,
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
        .is_err()
        {
            state.ControlMask = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
            let _ = SetProcessInformation(
                process,
                ProcessPowerThrottling,
                (&raw const state).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            );
        }
    });
    unsafe {
        let process = GetCurrentProcess();
        if game_priority {
            let _ = SetPriorityClass(process, NORMAL_PRIORITY_CLASS);
            // D3DKMT_SCHEDULINGPRIORITYCLASS_NORMAL (2), never 0 (IDLE).
            let _ = D3DKMTSetProcessSchedulingPriorityClass(process, 2);
        } else {
            let _ = SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS);
            // D3DKMT_SCHEDULINGPRIORITYCLASS_REALTIME (5) -> HIGH (4) -> ABOVE_NORMAL (3)
            // so WDDM preempts an uncapped game's 3D queue for capture/conversion/QuickSync.
            for gpu_prio in [5, 4, 3] {
                if D3DKMTSetProcessSchedulingPriorityClass(process, gpu_prio) == 0 {
                    break;
                }
            }
        }
    }
}

/// Sets DXGI GPU thread priority on `device` (`0` in game-first mode, `7 -> 2 -> 1` otherwise).
pub fn boost_gpu_device(device: &windows::Win32::Graphics::Direct3D11::ID3D11Device, game_priority: bool) {
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::core::Interface;
    if let Ok(dxgi) = device.cast::<IDXGIDevice>() {
        if game_priority {
            let _ = unsafe { dxgi.SetGPUThreadPriority(0) };
        } else {
            for prio in [7, 2, 1] {
                if unsafe { dxgi.SetGPUThreadPriority(prio) }.is_ok() {
                    break;
                }
            }
        }
    }
}

/// Keeps MMCSS ("Capture") and above-normal CPU thread priority active until dropped.
pub struct MmThreadGuard(Option<isize>);

impl Drop for MmThreadGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            #[link(name = "avrt")]
            unsafe extern "system" {
                fn AvRevertMmThreadCharacteristics(avrt_handle: windows::Win32::Foundation::HANDLE) -> i32;
            }
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(windows::Win32::Foundation::HANDLE(handle as *mut _));
            }
        }
    }
}

/// Raises the calling capture/encoding thread via MMCSS ("Capture") and thread priority
/// when `game_priority` is `false`. Keep normal priority in game-first mode to avoid capture starvation.
pub fn boost_capture_thread(game_priority: bool) -> MmThreadGuard {
    if game_priority {
        return MmThreadGuard(None);
    }
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    use windows::core::w;
    #[link(name = "avrt")]
    unsafe extern "system" {
        fn AvSetMmThreadCharacteristicsW(task_name: windows::core::PCWSTR, task_index: *mut u32) -> windows::Win32::Foundation::HANDLE;
    }
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    let mut task_idx = 0u32;
    let handle = unsafe { AvSetMmThreadCharacteristicsW(w!("Capture"), &mut task_idx) };
    MmThreadGuard((!handle.is_invalid()).then_some(handle.0 as isize))
}

/// Drops the calling thread to Windows background CPU, memory, and disk I/O priority
/// (`THREAD_MODE_BACKGROUND_BEGIN`) so background replay saves never preempt active games.
pub struct BackgroundThreadGuard(bool);

impl BackgroundThreadGuard {
    pub fn new() -> Self {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_LOWEST,
        };
        unsafe {
            let thread = GetCurrentThread();
            if SetThreadPriority(thread, THREAD_MODE_BACKGROUND_BEGIN).is_ok() {
                Self(true)
            } else {
                let _ = SetThreadPriority(thread, THREAD_PRIORITY_LOWEST);
                Self(false)
            }
        }
    }
}

impl Drop for BackgroundThreadGuard {
    fn drop(&mut self) {
        if self.0 {
            use windows::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_END,
            };
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
        }
    }
}

#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

/// Requests 1 ms Windows sleep/timer precision while an active capture/encode session runs.
pub struct HighResTimer(bool);

impl HighResTimer {
    pub fn new() -> Self {
        Self(unsafe { timeBeginPeriod(1) } == 0)
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if self.0 {
            unsafe { timeEndPeriod(1) };
        }
    }
}

/// Shows `text` for two seconds in a tiny GDI box excluded from every screen capture.
pub fn flash(text: &str, on: bool) {
    if cfg!(test) {
        return;
    }
    let text: Vec<u16> = text.encode_utf16().collect();
    let number = FLASHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        let _ = show_flash(text, on, number);
    });
}

static FLASHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FLASH: std::sync::Mutex<(u64, isize)> = std::sync::Mutex::new((0, 0));

struct Flash {
    text: Vec<u16>,
    font: windows::Win32::Graphics::Gdi::HFONT,
    on: bool,
    dpi: i32,
}

fn show_flash(text: Vec<u16>, on: bool, number: u64) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{LPARAM, POINT, SIZE, WPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DeleteObject, FW_SEMIBOLD, GetDC, GetMonitorInfoW,
        GetTextExtentPoint32W, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, OUT_DEFAULT_PRECIS, ReleaseDC, SelectObject,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, LWA_ALPHA, MSG, PostMessageW,
        RegisterClassW, SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, ShowWindow,
        WDA_EXCLUDEFROMCAPTURE, WM_CLOSE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    let instance = unsafe { GetModuleHandleW(None) }?;
    let class = w!("SlimFramesFlash");
    let window_class = WNDCLASSW { lpfnWndProc: Some(flash_procedure), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
    unsafe { RegisterClassW(&window_class) };

    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor) }?;
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.ok()?;
    let (mut dpi, mut dpi_y) = (96, 96);
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) };
    let dpi = dpi as i32;
    let px = |points: i32| points * dpi / 96;

    let font = unsafe {
        CreateFontW(
            -px(15), 0, 0, 0, FW_SEMIBOLD.0 as i32, 0, 0, 0,
            DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"),
        )
    };
    let mut size = SIZE::default();
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font.into());
        let _ = GetTextExtentPoint32W(dc, &text, &mut size);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
    }
    let (width, height) = (px(16 + 10 + 10 + 18) + size.cx, px(20) + size.cy);
    let work = info.rcWork;
    let (x, y) = (work.left + (work.right - work.left - width) / 2, work.top + px(24));

    let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
    let window = unsafe { CreateWindowExW(style, class, PCWSTR::null(), WS_POPUP, x, y, width, height, None, None, Some(instance.into()), None) };
    let window = match window {
        Ok(window) => window,
        Err(e) => {
            let _ = unsafe { DeleteObject(font.into()) };
            return Err(e);
        }
    };
    let mut flash = Flash { text, font, on, dpi };
    let shown = unsafe { SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE) }.is_ok()
        && unsafe { SetLayeredWindowAttributes(window, Default::default(), 240, LWA_ALPHA) }.is_ok();
    let newest = shown && {
        let mut newest = FLASH.lock().unwrap_or_else(|e| e.into_inner());
        if number > newest.0 {
            if newest.1 != 0 {
                let _ = unsafe { PostMessageW(Some(HWND(newest.1 as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            *newest = (number, window.0 as isize);
            true
        } else {
            false
        }
    };
    if newest {
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, &mut flash as *mut Flash as isize);
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, size_of_val(&round) as u32);
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            SetTimer(Some(window), 1, 2000, None);
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                DispatchMessageW(&message);
            }
        }
        let mut newest = FLASH.lock().unwrap_or_else(|e| e.into_inner());
        if newest.1 == window.0 as isize {
            newest.1 = 0;
        }
    } else {
        let _ = unsafe { DestroyWindow(window) };
    }
    let _ = unsafe { DeleteObject(flash.font.into()) };
    Ok(())
}

fn round_dot(size: i32, background: [u8; 3], colour: [u8; 3]) -> Vec<u32> {
    const SAMPLES: i32 = 4;
    let radius = size as f32 / 2.0;
    let mut pixels = Vec::with_capacity((size * size).max(0) as usize);
    for y in 0..size {
        for x in 0..size {
            let mut inside = 0;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let dx = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32 - radius;
                    let dy = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32 - radius;
                    inside += i32::from(dx * dx + dy * dy <= radius * radius);
                }
            }
            let cover = inside as f32 / (SAMPLES * SAMPLES) as f32;
            let mix = |i: usize| (f32::from(background[i]) + (f32::from(colour[i]) - f32::from(background[i])) * cover).round() as u32;
            pixels.push(mix(0) << 16 | mix(1) << 8 | mix(2));
        }
    }
    pixels
}

const HUD_BG: [u8; 3] = [0x04, 0x09, 0x0D];
const HUD_DOT_ON: [u8; 3] = [0xFF, 0x3D, 0x4B];
const HUD_DOT_OFF: [u8; 3] = [0xA5, 0xBE, 0xCA];
const HUD_TEXT: [u8; 3] = [0xEB, 0xFA, 0xFF];

unsafe extern "system" fn flash_procedure(
    window: HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::{COLORREF, LRESULT, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateSolidBrush, DIB_RGB_COLORS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteObject,
        DrawTextW, EndPaint, FillRect, PAINTSTRUCT, SelectObject, SetBkMode, SetDIBitsToDevice, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, PostQuitMessage, WM_CLOSE, WM_DESTROY, WM_PAINT, WM_TIMER,
    };
    let rgb = |r: u8, g: u8, b: u8| COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
    match message {
        WM_TIMER | WM_CLOSE => {
            let _ = unsafe { DestroyWindow(window) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_PAINT => {
            let flash = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut Flash;
            let mut paint = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(window, &mut paint) };
            if let Some(flash) = unsafe { flash.as_mut() } {
                let px = |points: i32| points * flash.dpi / 96;
                let mut area = RECT::default();
                let _ = unsafe { GetClientRect(window, &mut area) };
                unsafe {
                    let background = CreateSolidBrush(rgb(HUD_BG[0], HUD_BG[1], HUD_BG[2]));
                    FillRect(dc, &area, background);
                    let _ = DeleteObject(background.into());
                    let size = px(10);
                    let colour = if flash.on { HUD_DOT_ON } else { HUD_DOT_OFF };
                    let dot = round_dot(size, HUD_BG, colour);
                    let header = BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: size,
                        biHeight: -size,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    };
                    let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
                    let top = (area.top + area.bottom - size) / 2;
                    let rows = size as u32;
                    SetDIBitsToDevice(dc, px(16), top, rows, rows, 0, 0, 0, rows, dot.as_ptr().cast(), &info, DIB_RGB_COLORS);
                    let old_font = SelectObject(dc, flash.font.into());
                    SetTextColor(dc, rgb(HUD_TEXT[0], HUD_TEXT[1], HUD_TEXT[2]));
                    SetBkMode(dc, TRANSPARENT);
                    let mut text_area = RECT { left: px(36), ..area };
                    DrawTextW(dc, &mut flash.text, &mut text_area, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
                    SelectObject(dc, old_font);
                }
            }
            let _ = unsafe { EndPaint(window, &paint) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

pub fn notify(text: &str) {
    if cfg!(test) {
        return;
    }
    let text = text.to_owned();
    std::thread::spawn(move || {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        let _ = show_toast(&text);
    });
}

fn show_toast(text: &str) -> windows::core::Result<()> {
    use std::sync::Once;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::core::HSTRING;

    const AUMID: &str = "app.slimframes.SlimFrames";
    static REGISTERED: Once = Once::new();
    REGISTERED.call_once(|| register_aumid(AUMID, "SlimFrames"));

    // Windows plays toast audio outside our process, bypassing capture exclusion.
    let xml = format!("<toast><visual><binding template=\"ToastGeneric\"><text>{}</text></binding></visual><audio silent=\"true\"/></toast>", escape_xml(text));
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?;
    notifier.Show(&toast)
}

fn register_aumid(aumid: &str, display_name: &str) {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };
    use windows::core::{PCWSTR, w};

    let sub_key: Vec<u16> = format!("SOFTWARE\\Classes\\AppUserModelId\\{aumid}\0").encode_utf16().collect();
    let name: Vec<u16> = format!("{display_name}\0").encode_utf16().collect();
    let mut hkey = HKEY::default();
    unsafe {
        if RegCreateKeyExW(
            HKEY_CURRENT_USER, PCWSTR(sub_key.as_ptr()), Some(0), None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut hkey, None,
        ).is_ok() {
            let bytes = std::slice::from_raw_parts(name.as_ptr() as *const u8, name.len() * 2);
            let _ = RegSetValueExW(hkey, w!("DisplayName"), Some(0), REG_SZ, Some(bytes));
            let _ = RegCloseKey(hkey);
        }
    }
}

fn quoted_exe_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

fn files_identical(a: &Path, b: &Path) -> bool {
    use std::io::Read;
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let (Ok(ma), Ok(mb)) = (fa.metadata(), fb.metadata()) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    let (mut ba, mut bb) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let (Ok(na), Ok(nb)) = (fa.read(&mut ba), fb.read(&mut bb)) else {
            return false;
        };
        if na != nb || ba[..na] != bb[..nb] {
            return false;
        }
        if na == 0 {
            return true;
        }
    }
}

fn copy_exe_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    if same_path(src, dst) || files_identical(src, dst) {
        return Ok(());
    }
    let dir = dst.parent().ok_or("missing install directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("create install folder: {e}"))?;

    let tmp = dst.with_extension("exe.new");
    let old = dst.with_extension("exe.old");
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(src, &tmp).map_err(|e| format!("copy executable: {e}"))?;

    let moved_old = if dst.exists() {
        let _ = std::fs::remove_file(&old);
        match std::fs::rename(dst, &old) {
            Ok(()) => true,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("replace existing executable: {e}"));
            }
        }
    } else {
        false
    };

    if let Err(e) = std::fs::rename(&tmp, dst) {
        let _ = std::fs::remove_file(&tmp);
        if moved_old && !dst.exists() {
            let _ = std::fs::rename(&old, dst);
        }
        return Err(format!("finalize executable: {e}"));
    }
    let _ = std::fs::remove_file(&old);
    Ok(())
}

/// Writes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\SlimFrames`.
pub fn register_startup(exe: &Path) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };
    use windows::core::w;

    let cmd = quoted_exe_command(exe);
    let wide: Vec<u16> = cmd.encode_utf16().chain([0]).collect();
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if status.is_err() {
        return Err(format!("open startup registry key: {}", status.0));
    }
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };
    let write_res = unsafe { RegSetValueExW(hkey, w!("SlimFrames"), Some(0), REG_SZ, Some(bytes)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if write_res.is_err() {
        return Err(format!("write startup registry value: {}", write_res.0));
    }
    Ok(())
}

/// Copies the executable to `%LOCALAPPDATA%\slimframes\slimframes.exe` (unless portable)
/// and registers it under the current user's Windows Startup Run key.
pub fn install_and_register_startup(portable: bool) -> Result<PathBuf, String> {
    if cfg!(test) {
        return Ok(PathBuf::from("slimframes.exe"));
    }
    let current = std::env::current_exe().map_err(|e| format!("locate current exe: {e}"))?;
    let target = if portable {
        current.clone()
    } else {
        dirs::data_local_dir()
            .ok_or("local app data folder unavailable")?
            .join("slimframes")
            .join("slimframes.exe")
    };
    if !portable {
        copy_exe_atomic(&current, &target)?;
    }
    register_startup(&target)?;
    Ok(target)
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_shows_the_first_window_until_it_closes() {
        let dir = std::env::temp_dir().join(format!("slimframes-instance-{}", std::process::id()));
        let (settings, portable) = (dir.join("settings.json"), dir.join("portable").join("settings.json"));
        assert!(single_instance(Some(&settings)));
        let (tx, rx) = std::sync::mpsc::channel();
        on_show_request(move || tx.send(()).unwrap());
        assert!(!single_instance(Some(&PathBuf::from(settings.to_string_lossy().to_ascii_uppercase()))));
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        stop_show_requests();
        assert!(single_instance(Some(&settings)));
        assert!(rx.try_recv().is_err());
        assert!(single_instance(Some(&portable)));
    }

    #[test]
    fn the_notice_dot_is_round_with_a_smoothed_edge() {
        let (back, red) = ([0x27, 0x2A, 0x33], [0xE3, 0x3B, 0x57]);
        let bgr = |[r, g, b]: [u8; 3]| u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b);
        for size in [10, 15, 20] {
            let dot = round_dot(size, back, red);
            let at = |x: i32, y: i32| dot[(y * size + x) as usize];
            assert_eq!(at(size / 2, size / 2), bgr(red));
            assert_eq!(at(0, 0), bgr(back));
        }
    }

    #[test]
    fn explorer_is_started_from_the_windows_folder_with_the_path_in_quotes() {
        let program = PathBuf::from(explorer().get_program());
        assert!(program.is_absolute() && program.ends_with("explorer.exe") && program.exists());
        assert_eq!(quoted(Path::new(r"D:\Videos, games\a.mp4")), OsString::from(r#""D:\Videos, games\a.mp4""#));
    }

    #[test]
    fn background_thread_guard_enters_and_exits_cleanly() {
        std::thread::spawn(|| {
            let guard = BackgroundThreadGuard::new();
            assert!(guard.0);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn startup_command_quotes_executable_path() {
        assert_eq!(
            quoted_exe_command(Path::new(r"C:\Users\me\AppData\Local\slimframes\slimframes.exe")),
            r#""C:\Users\me\AppData\Local\slimframes\slimframes.exe""#
        );
    }
}
