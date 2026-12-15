//! Host-side in-process game capture controller, safe injector, and async D3D11_QUERY_EVENT ring sync.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hook_ipc::{
    FrameKind, GlBackend, HookApi, HookBootBlock, HookControlBlock, RING_SLOTS, WM_HOOK_UNHOOK,
    boot_name, ctrl_name, frame_event_name, guard_name, shm_name, shm_slot_bytes,
    shm_total_bytes, to_wide_null, wake_name,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM, POINT, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BIND_SHADER_RESOURCE, D3D11_QUERY_DESC,
    D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
    MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_MANAGER_CONNECT,
    SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS_PROCESS,
};
use windows::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, IsWow64Process, OpenEventW, OpenProcess,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    SYNCHRONIZATION_ACCESS_RIGHTS, SetEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowThreadProcessId, HOOKPROC, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_GETMESSAGE,
};
use windows::core::{Interface, PCSTR, PCWSTR};

use super::cursor::CursorSample;
use super::duplication::Pointer;
use crate::config::{GameCaptureMode, OpenGlCaptureMode};

const HOOK_DLL_ZLIB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/slimframes_hook.dll.zlib"));
const HOOK_DLL_HASH: &str = include_str!(concat!(env!("OUT_DIR"), "/hook_dll_hash.txt"));
const INVALID_HANDLE: HANDLE = HANDLE(-1isize as *mut _);

static NEXT_NONCE: AtomicU64 = AtomicU64::new(1);

const GRAPHICS_MODULES: &[&str] = &["opengl32.dll", "d3d12.dll", "d3d11.dll", "d3d10.dll", "d3d10_1.dll", "dxgi.dll"];

const ANTI_CHEAT_MODULES: &[&str] = &[
    "easyanticheat",
    "beclient",
    "beservice",
    "vgk",
    "vgc",
    "vanguard",
    "ricochet",
    "gameguard",
    "npgg",
    "xigncode",
    "xhunter",
    "fairfight",
    "punkbuster",
    "pbcl",
    "wellbia",
    "ace-base",
    "ace-game",
    "nprotect",
    "hackshield",
    "mhyprot",
];

const ANTI_CHEAT_SERVICES: &[&str] = &["EasyAntiCheat", "EasyAntiCheat_EOS", "BEService"];

const NON_GAME_EXES: &[&str] = &[
    "dwm.exe",
    "explorer.exe",
    "applicationframehost.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "textinputhost.exe",
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "code.exe",
    "devenv.exe",
    "discord.exe",
    "obsidian.exe",
    "spotify.exe",
    "steamwebhelper.exe",
    "slimframes.exe",
    "taskmgr.exe",
    "windowsterminal.exe",
    "powershell.exe",
    "pwsh.exe",
    "cmd.exe",
    "mmc.exe",
];

pub fn gl_backend_from_config(mode: OpenGlCaptureMode) -> GlBackend {
    match mode {
        OpenGlCaptureMode::Auto => GlBackend::Auto,
        OpenGlCaptureMode::FastGpu => GlBackend::Interop,
        OpenGlCaptureMode::Compatible => GlBackend::Pbo,
    }
}

pub struct HookCandidate {
    pub hwnd: HWND,
    pub pid: u32,
    pub tid: u32,
}

pub fn check_window_candidate(
    hwnd: HWND,
    mode: GameCaptureMode,
    allowlist: &[String],
    explicit_window: bool,
) -> Option<HookCandidate> {
    if mode == GameCaptureMode::Off || hwnd.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if tid == 0 || pid == 0 || pid == std::process::id() {
        return None;
    }
    let exe = inspect_64bit_exe(pid)?;
    let lower = exe.to_ascii_lowercase();
    if !explicit_window {
        match mode {
            GameCaptureMode::Off => return None,
            GameCaptureMode::SafeList => {
                if !allowlist.iter().any(|a| a.eq_ignore_ascii_case(&exe)) {
                    return None;
                }
            }
            GameCaptureMode::AllGames => {
                if NON_GAME_EXES.iter().any(|b| *b == lower) {
                    return None;
                }
            }
        }
    }
    if anti_cheat_service_active() {
        return None;
    }
    let modules = list_process_modules(pid)?;
    if !modules_eligible(&modules) {
        return None;
    }
    Some(HookCandidate { hwnd, pid, tid })
}

fn inspect_64bit_exe(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut wow64 = windows::Win32::Foundation::FALSE;
    let wow_ok = unsafe { IsWow64Process(process, &mut wow64) }.is_ok();
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let name_ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok();
    let _ = unsafe { CloseHandle(process) };
    if !wow_ok || wow64.as_bool() || !name_ok {
        return None;
    }
    let path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
    Some(path.file_name()?.to_string_lossy().into_owned())
}

fn list_process_modules(pid: u32) -> Option<Vec<String>> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) }.ok()?;
    let mut entry = MODULEENTRY32W { dwSize: size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
    let mut modules = Vec::new();
    let mut has = unsafe { Module32FirstW(snap, &mut entry) }.is_ok();
    while has {
        let len = entry.szModule.iter().position(|&c| c == 0).unwrap_or(entry.szModule.len());
        modules.push(String::from_utf16_lossy(&entry.szModule[..len]));
        has = unsafe { Module32NextW(snap, &mut entry) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snap) };
    if modules.is_empty() { None } else { Some(modules) }
}

fn modules_eligible(modules: &[String]) -> bool {
    let mut has_gfx = false;
    for m in modules {
        let lower = m.to_ascii_lowercase();
        if ANTI_CHEAT_MODULES.iter().any(|ac| lower.contains(ac)) {
            return false;
        }
        if GRAPHICS_MODULES.iter().any(|gfx| lower == *gfx) {
            has_gfx = true;
        }
    }
    has_gfx
}

fn anti_cheat_service_active() -> bool {
    let Ok(scm) = (unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }) else {
        return false;
    };
    let mut running = false;
    for svc_name in ANTI_CHEAT_SERVICES {
        let w = to_wide_null(svc_name);
        if let Ok(svc) = unsafe { OpenServiceW(scm, PCWSTR(w.as_ptr()), SERVICE_QUERY_STATUS) } {
            let mut ssp = SERVICE_STATUS_PROCESS::default();
            let mut needed = 0u32;
            let bytes = unsafe {
                std::slice::from_raw_parts_mut((&raw mut ssp).cast::<u8>(), size_of::<SERVICE_STATUS_PROCESS>())
            };
            if unsafe { QueryServiceStatusEx(svc, SC_STATUS_PROCESS_INFO, Some(bytes), &mut needed) }.is_ok()
                && ssp.dwCurrentState == SERVICE_RUNNING
            {
                running = true;
            }
            let _ = unsafe { CloseServiceHandle(svc) };
            if running {
                break;
            }
        }
    }
    let _ = unsafe { CloseServiceHandle(scm) };
    running
}

fn ensure_hook_dll_path() -> Result<PathBuf, String> {
    static CACHED: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let raw = miniz_oxide::inflate::decompress_to_vec(HOOK_DLL_ZLIB)
                .map_err(|e| format!("failed to decompress hook DLL: {e:?}"))?;
            let base = dirs::data_local_dir().unwrap_or_else(std::env::temp_dir);
            let dir = base.join("slimframes").join("hook");
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let hash = HOOK_DLL_HASH.trim();
            let filename = format!("slimframes_hook_{hash}.dll");
            let dest = dir.join(&filename);
            let already_valid = fs::metadata(&dest).is_ok_and(|m| m.len() == raw.len() as u64);
            if !already_valid {
                let tmp = dir.join(format!("{filename}.{}.tmp", std::process::id()));
                let mut f = File::create(&tmp).map_err(|e| e.to_string())?;
                f.write_all(&raw).map_err(|e| e.to_string())?;
                f.sync_all().map_err(|e| e.to_string())?;
                drop(f);
                if let Err(err) = fs::rename(&tmp, &dest) {
                    let _ = fs::remove_file(&tmp);
                    if !fs::metadata(&dest).is_ok_and(|m| m.len() == raw.len() as u64) {
                        return Err(err.to_string());
                    }
                }
            }
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with("slimframes_hook_") && name.ends_with(".dll") && name != filename {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
            Ok(dest)
        })
        .clone()
}

fn host_hook_module() -> Result<(HMODULE, HOOKPROC), String> {
    static MOD: OnceLock<Result<(usize, usize), String>> = OnceLock::new();
    let res = MOD.get_or_init(|| {
        let path = ensure_hook_dll_path()?;
        let w = to_wide_null(path.to_string_lossy().as_ref());
        let hmod = unsafe { LoadLibraryW(PCWSTR(w.as_ptr())) }.map_err(|e| e.to_string())?;
        let proc = unsafe { GetProcAddress(hmod, PCSTR(c"get_msg_proc".as_ptr().cast())) }
            .ok_or_else(|| "missing get_msg_proc in slimframes_hook.dll".to_owned())?;
        Ok((hmod.0 as usize, proc as usize))
    });
    match res {
        Ok((m, p)) => Ok((HMODULE(*m as *mut _), Some(unsafe { std::mem::transmute(*p) }))),
        Err(e) => Err(e.clone()),
    }
}

struct SharedMem {
    handle: HANDLE,
    view: *mut c_void,
}

unsafe impl Send for SharedMem {}

impl SharedMem {
    fn create_rw(name: &str, size: usize) -> Result<Self, String> {
        let w = to_wide_null(name);
        let hi = (size >> 32) as u32;
        let lo = size as u32;
        let handle = unsafe { CreateFileMappingW(INVALID_HANDLE, None, PAGE_READWRITE, hi, lo, PCWSTR(w.as_ptr())) }
            .map_err(|e| e.to_string())?;
        let mapped = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, size) };
        if mapped.Value.is_null() {
            let _ = unsafe { CloseHandle(handle) };
            return Err("MapViewOfFile failed".into());
        }
        Ok(Self { handle, view: mapped.Value })
    }

    fn open_ro(name: &str, size: usize) -> Option<Self> {
        let w = to_wide_null(name);
        let handle = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(w.as_ptr())) }.ok()?;
        let mapped = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, size) };
        if mapped.Value.is_null() {
            let _ = unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Self { handle, view: mapped.Value })
    }
}

impl Drop for SharedMem {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view });
            let _ = CloseHandle(self.handle);
        }
    }
}

pub unsafe fn query_done(context: &ID3D11DeviceContext, query: &ID3D11Query, flush: bool) -> bool {
    let mut signaled: i32 = 0;
    let flags = if flush { 0 } else { D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32 };
    let hr = unsafe {
        (Interface::vtable(context).GetData)(
            context.as_raw(),
            query.as_raw(),
            (&raw mut signaled).cast(),
            size_of::<i32>() as u32,
            flags,
        )
    };
    hr == S_OK && signaled != 0
}

fn guard_exists(pid: u32) -> bool {
    let w = to_wide_null(&guard_name(pid));
    match unsafe { OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), false, PCWSTR(w.as_ptr())) } {
        Ok(h) => {
            let _ = unsafe { CloseHandle(h) };
            true
        }
        Err(_) => false,
    }
}

pub struct HookConnection {
    pid: u32,
    pub hwnd: HWND,
    nonce: u64,
    boot: SharedMem,
    ctrl: SharedMem,
    frame_event: HANDLE,
    generation: u32,
    kind: FrameKind,
    width: u32,
    height: u32,
    dxgi_format: u32,
    flip_y: bool,
    shared_textures: [Option<ID3D11Texture2D>; RING_SLOTS],
    shm: Option<SharedMem>,
    shm_flip_buf: Vec<u8>,
    upload_tex: Option<ID3D11Texture2D>,
    queries: [Option<ID3D11Query>; RING_SLOTS],
    in_flight: [Option<Instant>; RING_SLOTS],
    pointer: Pointer,
}

unsafe impl Send for HookConnection {}

impl HookConnection {
    pub fn connect(
        candidate: &HookCandidate,
        fps: u32,
        backend: GlBackend,
        device: &ID3D11Device,
    ) -> Result<Self, String> {
        let pid = candidate.pid;
        let hwnd_u64 = candidate.hwnd.0 as usize as u64;
        let nonce = NEXT_NONCE.fetch_add(1, Ordering::Relaxed)
            ^ ((std::process::id() as u64) << 32);

        let ctrl_mem = SharedMem::create_rw(&ctrl_name(pid, nonce), size_of::<HookControlBlock>())?;
        let ctrl_blk = unsafe { &mut *ctrl_mem.view.cast::<HookControlBlock>() };
        ctrl_blk.init(hwnd_u64, fps, backend, true);

        let frame_w = to_wide_null(&frame_event_name(pid, nonce));
        let frame_event = unsafe { CreateEventW(None, false, false, PCWSTR(frame_w.as_ptr())) }
            .map_err(|e| e.to_string())?;

        let boot_mem = SharedMem::create_rw(&boot_name(pid), size_of::<HookBootBlock>())?;
        let already_injected = guard_exists(pid);

        if already_injected {
            let boot = unsafe { &*boot_mem.view.cast::<HookBootBlock>() };
            if boot.magic == hook_ipc::BOOT_MAGIC && boot.version == hook_ipc::IPC_VERSION {
                boot.update_session(nonce, hwnd_u64, fps, backend, true);
            } else {
                let boot_mut = unsafe { &mut *boot_mem.view.cast::<HookBootBlock>() };
                boot_mut.init(nonce, hwnd_u64, fps, backend, true);
            }
            let wake_w = to_wide_null(&wake_name(pid));
            if let Ok(wake) = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wake_w.as_ptr())) } {
                let _ = unsafe { SetEvent(wake) };
                let _ = unsafe { CloseHandle(wake) };
            }
        } else {
            let boot_mut = unsafe { &mut *boot_mem.view.cast::<HookBootBlock>() };
            boot_mut.init(nonce, hwnd_u64, fps, backend, true);
            let (hmod, proc) = host_hook_module()?;
            let hhook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, proc, Some(hmod.into()), candidate.tid) }
                .map_err(|e| format!("SetWindowsHookExW failed: {e}"))?;
            let deadline = Instant::now() + Duration::from_millis(800);
            while !guard_exists(pid) && Instant::now() < deadline {
                let _ = unsafe {
                    PostThreadMessageW(candidate.tid, WM_HOOK_UNHOOK, WPARAM(0), LPARAM(hhook.0 as isize))
                };
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = unsafe { UnhookWindowsHookEx(hhook) };
            if !guard_exists(pid) {
                let _ = unsafe { CloseHandle(frame_event) };
                return Err("target did not load hook DLL in time".into());
            }
        }

        let q_desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
        let mut queries: [Option<ID3D11Query>; RING_SLOTS] = Default::default();
        for q_slot in &mut queries {
            let mut q = None;
            unsafe { device.CreateQuery(&q_desc, Some(&mut q)) }.map_err(|e| e.to_string())?;
            *q_slot = q;
        }

        Ok(Self {
            pid,
            hwnd: candidate.hwnd,
            nonce,
            boot: boot_mem,
            ctrl: ctrl_mem,
            frame_event,
            generation: 0,
            kind: FrameKind::None,
            width: 0,
            height: 0,
            dxgi_format: 0,
            flip_y: false,
            shared_textures: Default::default(),
            shm: None,
            shm_flip_buf: Vec::new(),
            upload_tex: None,
            queries,
            in_flight: [None; RING_SLOTS],
            pointer: Pointer::default(),
        })
    }

    pub fn api_and_swaps(&self) -> (HookApi, u64) {
        let ctrl = self.ctrl();
        let api = match ctrl.api_used.load(Ordering::Acquire) {
            1 => HookApi::OpenGlInterop,
            2 => HookApi::OpenGlPbo,
            3 => HookApi::D3d1011,
            4 => HookApi::D3d12,
            _ => HookApi::Unknown,
        };
        (api, ctrl.swap_count.load(Ordering::Relaxed))
    }

    pub fn frame_event(&self) -> HANDLE {
        self.frame_event
    }

    pub fn set_active(&self, active: bool) {
        self.ctrl().active.store(u32::from(active), Ordering::Release);
    }

    pub fn set_backend(&self, backend: GlBackend) {
        self.ctrl().gl_backend.store(backend as u32, Ordering::Relaxed);
    }

    fn ctrl(&self) -> &HookControlBlock {
        unsafe { &*self.ctrl.view.cast::<HookControlBlock>() }
    }

    fn release_completed_slots(&mut self, context: &ID3D11DeviceContext, force_drain: bool) {
        for slot in 0..RING_SLOTS {
            let Some(started) = self.in_flight[slot] else { continue };
            let Some(query) = self.queries[slot].as_ref() else { continue };
            let need_flush = force_drain || started.elapsed() >= Duration::from_millis(12);
            if unsafe { query_done(context, query, need_flush) } || (force_drain && started.elapsed() >= Duration::from_millis(25)) {
                self.in_flight[slot] = None;
                self.ctrl().mark_free(slot);
            }
        }
    }

    fn refresh_topology(&mut self, device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<(), String> {
        let generation = self.ctrl().generation.load(Ordering::Acquire);
        if generation == 0 || generation == self.generation {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_millis(25);
        while self.in_flight.iter().any(Option::is_some) && Instant::now() < deadline {
            self.release_completed_slots(context, true);
            if self.in_flight.iter().any(Option::is_some) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        for slot in 0..RING_SLOTS {
            self.shared_textures[slot] = None;
            self.in_flight[slot] = None;
        }
        self.shm = None;

        let (kind, w, h, fmt, flip_y, handles) = {
            let ctrl = self.ctrl();
            let kind = match ctrl.kind.load(Ordering::Acquire) {
                1 => FrameKind::DxgiSharedHandle,
                2 => FrameKind::ShmemBgra,
                _ => FrameKind::None,
            };
            let handles = std::array::from_fn::<_, RING_SLOTS, _>(|i| ctrl.slot_handles[i].load(Ordering::Acquire));
            (
                kind,
                ctrl.width.load(Ordering::Acquire),
                ctrl.height.load(Ordering::Acquire),
                ctrl.dxgi_format.load(Ordering::Acquire),
                ctrl.flip_y.load(Ordering::Acquire) != 0,
                handles,
            )
        };

        match kind {
            FrameKind::DxgiSharedHandle => {
                for (slot, &raw) in handles.iter().enumerate() {
                    if raw != 0 {
                        let mut tex: Option<ID3D11Texture2D> = None;
                        unsafe { device.OpenSharedResource(HANDLE(raw as usize as *mut _), &raw mut tex) }
                            .map_err(|e| format!("OpenSharedResource failed: {e}"))?;
                        self.shared_textures[slot] = tex;
                    }
                }
            }
            FrameKind::ShmemBgra => {
                let total = shm_total_bytes(w, h).ok_or_else(|| "invalid shmem dimensions".to_owned())?;
                let shm = SharedMem::open_ro(&shm_name(self.pid, self.nonce, generation), total)
                    .ok_or_else(|| "failed to open hook shmem ring".to_owned())?;
                self.shm = Some(shm);
                let reuse_tex = self.upload_tex.as_ref().is_some_and(|_| self.width == w && self.height == h && self.dxgi_format == fmt);
                if !reuse_tex {
                    let desc = D3D11_TEXTURE2D_DESC {
                        Width: w,
                        Height: h,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT(fmt as i32),
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                        CPUAccessFlags: 0,
                        MiscFlags: 0,
                    };
                    let mut tex = None;
                    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }.map_err(|e| e.to_string())?;
                    self.upload_tex = tex;
                }
            }
            FrameKind::None => {}
        }

        self.kind = kind;
        self.width = w;
        self.height = h;
        self.dxgi_format = fmt;
        self.flip_y = flip_y;
        self.generation = generation;
        Ok(())
    }

    pub fn poll(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        cursor: bool,
        mut on_frame: impl FnMut(&ID3D11Texture2D, (u32, u32), Option<CursorSample>, bool, &ID3D11Query) -> Result<bool, String>,
    ) -> Result<(), String> {
        self.release_completed_slots(context, false);
        self.refresh_topology(device, context)?;
        if self.kind == FrameKind::None || self.width < 2 || self.height < 2 {
            return Ok(());
        }

        let Some((slot, _pts)) = self.ctrl().try_acquire_latest_ready() else {
            return Ok(());
        };
        let tex_owned: Option<ID3D11Texture2D> = match self.kind {
            FrameKind::DxgiSharedHandle => self.shared_textures[slot].clone(),
            FrameKind::ShmemBgra => {
                if let (Some(shm), Some(upload)) = (self.shm.as_ref(), self.upload_tex.as_ref())
                    && let Some(slot_bytes) = shm_slot_bytes(self.width, self.height)
                {
                    let src = unsafe { std::slice::from_raw_parts(shm.view.cast::<u8>().add(slot * slot_bytes), slot_bytes) };
                    let upload_ptr = if self.flip_y {
                        if self.shm_flip_buf.len() != slot_bytes {
                            self.shm_flip_buf.resize(slot_bytes, 0);
                        }
                        let row_bytes = self.width as usize * 4;
                        let h = self.height as usize;
                        for (y, dst_row) in self.shm_flip_buf.chunks_exact_mut(row_bytes).enumerate() {
                            let src_off = (h - 1 - y) * row_bytes;
                            dst_row.copy_from_slice(&src[src_off..src_off + row_bytes]);
                        }
                        self.shm_flip_buf.as_ptr()
                    } else {
                        src.as_ptr()
                    };
                    unsafe { context.UpdateSubresource(upload, 0, None, upload_ptr.cast(), self.width * 4, 0) };
                    Some(upload.clone())
                } else {
                    None
                }
            }
            FrameKind::None => None,
        };
        let frame_flip_y = self.flip_y && self.kind != FrameKind::ShmemBgra;
        let Some(tex) = tex_owned else {
            self.ctrl().mark_free(slot);
            return Ok(());
        };

        let sample = if cursor {
            let mut origin = POINT::default();
            let mut rc = RECT::default();
            if unsafe { ClientToScreen(self.hwnd, &mut origin).as_bool() && GetClientRect(self.hwnd, &mut rc).is_ok() } {
                let cw = (rc.right - rc.left).max(1) as u32;
                let ch = (rc.bottom - rc.top).max(1) as u32;
                self.pointer.sample_at((origin.x, origin.y), (cw, ch))
            } else {
                None
            }
        } else {
            None
        };

        let query = self.queries[slot].clone().ok_or_else(|| "missing ring query".to_owned())?;
        match on_frame(&tex, (self.width, self.height), sample, frame_flip_y, &query) {
            Ok(true) => {
                self.in_flight[slot] = Some(Instant::now());
            }
            Ok(false) => {
                self.ctrl().mark_free(slot);
            }
            Err(e) => {
                self.ctrl().mark_free(slot);
                return Err(e);
            }
        }
        Ok(())
    }
}

impl Drop for HookConnection {
    fn drop(&mut self) {
        self.ctrl().active.store(0, Ordering::Release);
        self.ctrl().host_alive.store(0, Ordering::Release);
        let boot = unsafe { &*self.boot.view.cast::<HookBootBlock>() };
        if boot.magic == hook_ipc::BOOT_MAGIC && boot.version == hook_ipc::IPC_VERSION {
            boot.stop.store(1, Ordering::Release);
        }
        let wake_w = to_wide_null(&wake_name(self.pid));
        if let Ok(wake) = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wake_w.as_ptr())) } {
            let _ = unsafe { SetEvent(wake) };
            let _ = unsafe { CloseHandle(wake) };
        }
        unsafe {
            let _ = CloseHandle(self.frame_event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::mf::{Converter, Media};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    #[test]
    fn anti_cheat_module_and_graphics_api_filters_match_safely() {
        let lunar = vec!["lwjgl64.dll".into(), "opengl32.dll".into(), "owe-client-x64.dll".into()];
        assert!(modules_eligible(&lunar));

        let eac = vec!["opengl32.dll".into(), "EasyAntiCheat_EOS.dll".into()];
        assert!(!modules_eligible(&eac));

        let vanguard = vec!["d3d11.dll".into(), "vgk.dll".into()];
        assert!(!modules_eligible(&vanguard));

        let console_java = vec!["jvm.dll".into(), "java.dll".into()];
        assert!(!modules_eligible(&console_java));

        let d3d12_only = vec!["d3d12.dll".into(), "dxgi.dll".into()];
        assert!(modules_eligible(&d3d12_only));
    }

    #[test]
    fn d3d11_query_event_requires_exact_s_ok_after_videoprocessor_blt() {
        unsafe {
            let _media = Media::start().unwrap();
            let mut device = None;
            let mut context = None;
            if D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .is_err()
            {
                return eprintln!("skipped, no D3D11 hardware");
            }
            let device = device.unwrap();
            let context = context.unwrap();

            let desc = D3D11_TEXTURE2D_DESC {
                Width: 320,
                Height: 180,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut canvas = None;
            device.CreateTexture2D(&desc, None, Some(&mut canvas)).unwrap();
            let canvas = canvas.unwrap();
            let mut converter = Converter::new(&device, &canvas, (320, 180), (320, 180), 4, false).unwrap();
            let src_rect = RECT { left: 0, top: 0, right: 320, bottom: 180 };
            converter.convert_direct(0, &canvas, (320, 180), src_rect, src_rect, false).unwrap();

            let mut query = None;
            device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut query)).unwrap();
            let query = query.unwrap();
            context.End(&query);
            context.Flush();

            let mut ready = false;
            for _ in 0..500 {
                if query_done(&context, &query, false) {
                    ready = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(ready, "D3D11_QUERY_EVENT never reached S_OK after VideoProcessorBlt");
        }
    }
}
