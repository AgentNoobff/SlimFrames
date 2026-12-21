//! Host-side in-process game capture controller, safe injector, and async D3D11_QUERY_EVENT ring sync.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hook_ipc::{
    FrameKind, GlBackend, HookApi, HookBootBlock, HookControlBlock, RING_SLOTS, WM_HOOK_UNHOOK,
    boot_name, ctrl_name, frame_event_name, guard_name, shm_name, shm_slot_bytes,
    shm_total_bytes, to_wide_null, wake_name,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM, LUID, POINT, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BIND_SHADER_RESOURCE, D3D11_QUERY_DESC,
    D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, PROCESSENTRY32W,
    Process32FirstW, Process32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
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

/// Convert the producer QPC timestamp to a relative age, preserving the
/// session clock's audio alignment and sleep adjustment across source changes.
pub fn capture_age(ns: u64) -> Duration {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceCounter(time: *mut i64) -> i32;
        fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
    }
    static FREQ: OnceLock<u64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0;
        unsafe { QueryPerformanceFrequency(&mut f) };
        f.max(1) as u64
    });
    let mut now = 0;
    unsafe { QueryPerformanceCounter(&mut now) };
    let now_ns = (now as u128 * 1_000_000_000 / freq as u128) as u64;
    Duration::from_nanos(now_ns.saturating_sub(ns)).min(Duration::from_secs(1))
}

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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetectedGameEntry {
    pub name: String,
    pub exe: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetectedGamesReport {
    pub safe: Vec<DetectedGameEntry>,
    pub unsafe_games: Vec<DetectedGameEntry>,
}

const EXTRA_SCAN_AC_MODULES: &[(&str, &str)] = &[
    ("eaanticheat", "EA AntiCheat"),
    ("easyanticheat", "EasyAntiCheat"),
    ("beclient", "BattlEye"),
    ("beservice", "BattlEye"),
    ("battleye", "BattlEye"),
    ("vgk", "Riot Vanguard"),
    ("vgc", "Riot Vanguard"),
    ("vanguard", "Riot Vanguard"),
    ("ricochet", "RICOCHET"),
    ("randgrid", "RICOCHET"),
    ("hoyokprotect", "HoYoKProtect"),
    ("mhyprot", "HoYoKProtect"),
    ("neacsafe", "NeacSafe"),
    ("tenprotect", "ACE / TenProtect"),
    ("ace-base", "Anti-Cheat Expert"),
    ("ace-game", "Anti-Cheat Expert"),
    ("gameguard", "nProtect GameGuard"),
    ("npgg", "nProtect GameGuard"),
    ("nprotect", "nProtect GameGuard"),
    ("xigncode", "XIGNCODE3"),
    ("xhunter", "XIGNCODE3"),
    ("fairfight", "FairFight"),
    ("punkbuster", "PunkBuster"),
    ("pbcl", "PunkBuster"),
    ("wellbia", "XIGNCODE3 / Wellbia"),
    ("hackshield", "HackShield"),
    ("hyperion", "Hyperion anti-tamper"),
    ("byfron", "Hyperion anti-tamper"),
    ("bedrock_anticheat", "Anti-cheat"),
];

const LAUNCHER_OR_UTILITY_EXES: &[&str] = &[
    "steam.exe",
    "steamservice.exe",
    "steamerrorreporter.exe",
    "gameoverlayui.exe",
    "epicgameslauncher.exe",
    "epicwebhelper.exe",
    "riotclientservices.exe",
    "riotclientux.exe",
    "battle.net.exe",
    "eadesktop.exe",
    "eabackgroundservice.exe",
    "upc.exe",
    "ubisoftconnect.exe",
    "gog galaxy.exe",
    "galaxyclient.exe",
    "playnite.desktopapp.exe",
    "nvidia app.exe",
    "nvcontainer.exe",
    "nvidia overlay.exe",
    "geforce experience.exe",
    "obs64.exe",
    "obs32.exe",
    "rtss.exe",
    "msiafterburner.exe",
    "wallpaper32.exe",
    "wallpaper64.exe",
    "lively.exe",
    "losslessscaling.exe",
    "webview2.exe",
    "msedgewebview2.exe",
    "crashpad_handler.exe",
    "unitycrashhandler64.exe",
    "unitycrashhandler32.exe",
    "unins000.exe",
    "setup.exe",
    "vc_redist.x64.exe",
    "vc_redist.x86.exe",
    "dxsetup.exe",
    "ue4prereqsetup_x64.exe",
    "ueprereqsetup_x64.exe",
];

const KNOWN_UNSAFE_GAME_TITLES: &[(&str, &str)] = &[
    ("valorant", "Riot Vanguard"),
    ("league of legends", "Riot Vanguard"),
    ("teamfight tactics", "Riot Vanguard"),
    ("counter-strike 2", "VAC Trusted Mode blocks hooks"),
    ("fortnite", "EasyAntiCheat / BattlEye"),
    ("apex legends", "EasyAntiCheat"),
    ("pubg", "BattlEye / Wellbia"),
    ("call of duty", "RICOCHET"),
    ("rainbow six siege", "BattlEye / QB"),
    ("destiny 2", "BattlEye"),
    ("genshin impact", "HoYoKProtect"),
    ("honkai: star rail", "HoYoKProtect"),
    ("honkai star rail", "HoYoKProtect"),
    ("zenless zone zero", "HoYoKProtect"),
    ("wuthering waves", "Anti-Cheat Expert"),
    ("rust", "EasyAntiCheat"),
    ("dead by daylight", "EasyAntiCheat"),
    ("escape from tarkov", "BattlEye"),
    ("lost ark", "EasyAntiCheat"),
    ("halo infinite", "Arbiter / EasyAntiCheat"),
    ("naraka: bladepoint", "NeacSafe"),
    ("throne and liberty", "EasyAntiCheat"),
    ("helldivers 2", "nProtect GameGuard"),
    ("elden ring", "EasyAntiCheat"),
    ("armored core vi", "EasyAntiCheat"),
    ("vrchat", "EasyAntiCheat"),
    ("for honor", "EasyAntiCheat"),
    ("the finals", "EasyAntiCheat"),
    ("arc raiders", "EasyAntiCheat"),
    ("delta force", "Anti-Cheat Expert"),
    ("roblox", "Hyperion anti-tamper"),
    ("ea sports fc", "EA AntiCheat"),
    ("battlefield", "EA AntiCheat"),
    ("rocket league", "EOS / Protected"),
    ("fall guys", "EasyAntiCheat"),
    ("paladins", "EasyAntiCheat"),
    ("smite", "EasyAntiCheat"),
    ("black desert", "EasyAntiCheat"),
    ("new world", "EasyAntiCheat"),
    ("albion online", "BattlEye"),
    ("dayz", "BattlEye"),
    ("arma 3", "BattlEye"),
    ("hunt: showdown", "EasyAntiCheat"),
    ("chivalry 2", "EasyAntiCheat"),
    ("insurgency: sandstorm", "EasyAntiCheat"),
    ("squad", "EasyAntiCheat"),
    ("marauders", "EasyAntiCheat"),
    ("dark and darker", "Ironshield"),
];

pub fn detect_games() -> DetectedGamesReport {
    let mut safe_map: HashMap<String, DetectedGameEntry> = HashMap::new();
    let mut unsafe_map: HashMap<String, DetectedGameEntry> = HashMap::new();

    detect_running_games(&mut safe_map, &mut unsafe_map);
    detect_steam_games(&mut safe_map, &mut unsafe_map);
    detect_epic_games(&mut safe_map, &mut unsafe_map);
    detect_minecraft_games(&mut safe_map);
    detect_standalone_unsafe_games(&mut unsafe_map);

    for key in unsafe_map.keys() {
        safe_map.remove(key);
    }

    let mut safe: Vec<DetectedGameEntry> = safe_map.into_values().collect();
    let mut unsafe_games: Vec<DetectedGameEntry> = unsafe_map.into_values().collect();
    safe.sort_by_key(|g| g.name.to_ascii_lowercase());
    unsafe_games.sort_by_key(|g| g.name.to_ascii_lowercase());
    DetectedGamesReport { safe, unsafe_games }
}

fn push_safe(map: &mut HashMap<String, DetectedGameEntry>, name: impl Into<String>, exe: impl Into<String>) {
    let exe = exe.into();
    let key = exe.to_ascii_lowercase();
    if key.is_empty() || is_non_game_or_utility(&key) {
        return;
    }
    map.entry(key).or_insert_with(|| DetectedGameEntry {
        name: name.into(),
        exe,
        reason: None,
    });
}

fn push_unsafe(
    map: &mut HashMap<String, DetectedGameEntry>,
    name: impl Into<String>,
    exe: impl Into<String>,
    reason: impl Into<String>,
) {
    let name = name.into();
    let exe = exe.into();
    let key = if exe.is_empty() {
        format!("name:{}", name.to_ascii_lowercase())
    } else {
        exe.to_ascii_lowercase()
    };
    map.entry(key).or_insert_with(|| DetectedGameEntry {
        name,
        exe,
        reason: Some(reason.into()),
    });
}

fn is_non_game_or_utility(lower_exe: &str) -> bool {
    NON_GAME_EXES.iter().any(|b| *b == lower_exe)
        || LAUNCHER_OR_UTILITY_EXES.iter().any(|b| *b == lower_exe)
        || lower_exe.contains("unins")
        || lower_exe.contains("crashhandler")
        || lower_exe.contains("prereq")
        || lower_exe.contains("redist")
        || lower_exe.contains("setup")
}

fn match_known_unsafe_title(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    KNOWN_UNSAFE_GAME_TITLES
        .iter()
        .find(|(pat, _)| lower.contains(*pat))
        .map(|(_, reason)| *reason)
}

fn match_anti_cheat_module(module_or_name: &str) -> Option<&'static str> {
    let lower = module_or_name.to_ascii_lowercase();
    EXTRA_SCAN_AC_MODULES
        .iter()
        .find(|(pat, _)| lower.contains(*pat))
        .map(|(_, reason)| *reason)
}

fn detect_running_games(
    safe: &mut HashMap<String, DetectedGameEntry>,
    unsafe_games: &mut HashMap<String, DetectedGameEntry>,
) {
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return;
    };
    let mut pe = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut has = unsafe { Process32FirstW(snap, &mut pe) }.is_ok();
    let self_pid = std::process::id();
    while has {
        let pid = pe.th32ProcessID;
        if pid != 0 && pid != self_pid
            && let Some(path) = inspect_64bit_exe_path(pid)
            && let Some(exe) = path.file_name().map(|n| n.to_string_lossy().into_owned())
        {
            let lower_exe = exe.to_ascii_lowercase();
            let path_lower = path.to_string_lossy().to_ascii_lowercase();
            let system_path = path_lower.contains("\\windows\\") || path_lower.contains("\\system32\\");
            if !system_path && !is_non_game_or_utility(&lower_exe)
                && let Some(mods) = list_process_modules(pid)
            {
                let mut ac_reason = mods.iter().find_map(|m| match_anti_cheat_module(m));
                if ac_reason.is_none() {
                    ac_reason = match_known_unsafe_title(&lower_exe);
                }
                if let Some(reason) = ac_reason {
                    let display = exe.trim_end_matches(".exe").to_owned();
                    push_unsafe(unsafe_games, display, exe, reason);
                } else if running_modules_look_like_game(&lower_exe, &path_lower, &mods) {
                    let display = if lower_exe == "javaw.exe" {
                        "Java / Minecraft".to_owned()
                    } else {
                        exe.trim_end_matches(".exe").to_owned()
                    };
                    push_safe(safe, display, exe);
                }
            }
        }
        has = unsafe { Process32NextW(snap, &mut pe) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snap) };
}

fn running_modules_look_like_game(lower_exe: &str, path_lower: &str, mods: &[String]) -> bool {
    let mut has_gfx = false;
    let mut has_engine = false;
    for m in mods {
        let lm = m.to_ascii_lowercase();
        if matches!(
            lm.as_str(),
            "libcef.dll"
                | "chrome_elf.dll"
                | "wpfgfx_cor3.dll"
                | "wpfgfx_v0400.dll"
                | "presentationcore.ni.dll"
                | "microsoft.web.webview2.core.dll"
                | "qt5gui.dll"
                | "qt6gui.dll"
                | "node.dll"
        ) {
            return false;
        }
        if GRAPHICS_MODULES.iter().any(|g| lm == *g) || lm == "vulkan-1.dll" {
            has_gfx = true;
        }
        if lm.contains("unityplayer")
            || lm.contains("lwjgl")
            || lm.contains("steam_api")
            || lm.contains("eossdk")
            || lm.contains("bink2w64")
            || lm.contains("fmod")
            || lm.contains("wwise")
        {
            has_engine = true;
        }
    }
    if !has_gfx {
        return false;
    }
    let game_path = path_lower.contains("\\steamapps\\common\\")
        || path_lower.contains("\\epic games\\")
        || path_lower.contains("\\xboxgames\\")
        || path_lower.contains("\\gog galaxy\\games\\")
        || path_lower.contains("\\.minecraft\\")
        || path_lower.contains("\\prismlauncher\\")
        || path_lower.contains("\\modrinthapp\\");
    if lower_exe == "javaw.exe" {
        return mods.iter().any(|m| {
            let lm = m.to_ascii_lowercase();
            lm == "opengl32.dll" || lm.contains("lwjgl")
        });
    }
    game_path || has_engine
}

fn inspect_64bit_exe_path(pid: u32) -> Option<PathBuf> {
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
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

fn reg_read_string(root: windows::Win32::System::Registry::HKEY, subkey: &str, value: &str) -> Option<String> {
    let sub_w = to_wide_null(subkey);
    let val_w = to_wide_null(value);
    let mut buf = [0u16; 512];
    let mut bytes = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(sub_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status.is_err() || bytes < 2 {
        return None;
    }
    let chars = (bytes as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..chars]))
}

fn detect_steam_games(
    safe: &mut HashMap<String, DetectedGameEntry>,
    unsafe_games: &mut HashMap<String, DetectedGameEntry>,
) {
    let mut steam_roots = Vec::new();
    if let Some(p) = reg_read_string(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath") {
        steam_roots.push(PathBuf::from(p));
    }
    if let Some(p) = reg_read_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath") {
        steam_roots.push(PathBuf::from(p));
    }
    steam_roots.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));

    let mut libraries = HashSet::new();
    for root in steam_roots {
        if !root.exists() {
            continue;
        }
        libraries.insert(root.clone());
        let vdf = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&vdf) {
            for lib in parse_steam_library_paths(&text) {
                libraries.insert(lib);
            }
        }
    }

    for lib in libraries {
        let steamapps = lib.join("steamapps");
        let Ok(entries) = fs::read_dir(&steamapps) else { continue };
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !(fname.starts_with("appmanifest_") && fname.ends_with(".acf")) {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else { continue };
            let Some((appid, name, installdir)) = parse_steam_manifest(&text) else { continue };
            if appid == "228980" || name.to_ascii_lowercase().contains("redistributable") || name.to_ascii_lowercase().contains("proton") {
                continue;
            }
            let game_dir = steamapps.join("common").join(&installdir);
            if !game_dir.exists() {
                continue;
            }
            classify_game_directory(&name, &game_dir, None, safe, unsafe_games);
        }
    }
}

fn parse_steam_library_paths(vdf: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in vdf.lines() {
        if let Some((k, v)) = parse_vdf_kv(line)
            && k.eq_ignore_ascii_case("path")
        {
            out.push(PathBuf::from(v.replace("\\\\", "\\")));
        }
    }
    out
}

fn parse_steam_manifest(acf: &str) -> Option<(String, String, String)> {
    let mut appid = None;
    let mut name = None;
    let mut installdir = None;
    for line in acf.lines() {
        if let Some((k, v)) = parse_vdf_kv(line) {
            match k.to_ascii_lowercase().as_str() {
                "appid" => appid = Some(v),
                "name" => name = Some(v),
                "installdir" => installdir = Some(v),
                _ => {}
            }
        }
    }
    Some((appid?, name?, installdir?))
}

fn parse_vdf_kv(line: &str) -> Option<(String, String)> {
    let mut parts = Vec::new();
    let mut in_quote = false;
    let mut cur = String::new();
    for ch in line.chars() {
        if ch == '"' {
            if in_quote {
                parts.push(std::mem::take(&mut cur));
                in_quote = false;
            } else {
                in_quote = true;
            }
        } else if in_quote {
            cur.push(ch);
        }
    }
    if parts.len() >= 2 {
        Some((parts[0].clone(), parts[1].clone()))
    } else {
        None
    }
}

fn detect_epic_games(
    safe: &mut HashMap<String, DetectedGameEntry>,
    unsafe_games: &mut HashMap<String, DetectedGameEntry>,
) {
    let Ok(prog_data) = std::env::var("ProgramData") else { return };
    let manifests = Path::new(&prog_data).join("Epic").join("EpicGamesLauncher").join("Data").join("Manifests");
    let Ok(entries) = fs::read_dir(&manifests) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()).is_none_or(|e| !e.eq_ignore_ascii_case("item")) {
            continue;
        }
        let Ok(text) = fs::read_to_string(&p) else { continue };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        if let Some(cats) = val.get("AppCategories").and_then(|v| v.as_array())
            && !cats.is_empty()
            && !cats.iter().any(|c| c.as_str().is_some_and(|s| s.eq_ignore_ascii_case("games")))
        {
            continue;
        }
        let Some(name) = val.get("DisplayName").and_then(|v| v.as_str()) else { continue };
        let Some(loc) = val.get("InstallLocation").and_then(|v| v.as_str()) else { continue };
        let launch = val.get("LaunchExecutable").and_then(|v| v.as_str());
        let dir = Path::new(loc);
        if !dir.exists() {
            continue;
        }
        let preferred_exe = launch.and_then(|l| Path::new(l).file_name()).map(|f| f.to_string_lossy().into_owned());
        classify_game_directory(name, dir, preferred_exe, safe, unsafe_games);
    }
}

fn detect_minecraft_games(safe: &mut HashMap<String, DetectedGameEntry>) {
    let has_java = std::env::var_os("APPDATA").is_some_and(|ad| {
        let p = PathBuf::from(ad);
        p.join(".minecraft").exists()
            || p.join("ModrinthApp").exists()
            || p.join("PrismLauncher").exists()
            || p.join(".tlauncher").exists()
    }) || std::env::var_os("USERPROFILE").is_some_and(|home| {
        let p = PathBuf::from(home);
        p.join(".lunarclient").exists() || p.join(".feather").exists()
    });
    if has_java {
        push_safe(safe, "Minecraft: Java Edition", "javaw.exe");
    }

    if let Some(la) = std::env::var_os("LOCALAPPDATA") {
        let bedrock = PathBuf::from(la).join("Packages").join("Microsoft.MinecraftUWP_8wekyb3d8bbwe");
        if bedrock.exists() {
            push_safe(safe, "Minecraft for Windows", "Minecraft.Windows.exe");
        }
    }
}

fn detect_standalone_unsafe_games(unsafe_games: &mut HashMap<String, DetectedGameEntry>) {
    if let Some(pd) = std::env::var_os("ProgramData") {
        let riot_meta = PathBuf::from(pd).join("Riot Games").join("Metadata");
        if riot_meta.join("valorant.live").exists() {
            push_unsafe(unsafe_games, "VALORANT", "VALORANT-Win64-Shipping.exe", "Riot Vanguard");
        }
        if riot_meta.join("league_of_legends.live").exists() {
            push_unsafe(unsafe_games, "League of Legends", "League of Legends.exe", "Riot Vanguard");
        }
    }
    if Path::new(r"C:\Riot Games\VALORANT").exists() {
        push_unsafe(unsafe_games, "VALORANT", "VALORANT-Win64-Shipping.exe", "Riot Vanguard");
    }
    if Path::new(r"C:\Riot Games\League of Legends").exists() {
        push_unsafe(unsafe_games, "League of Legends", "League of Legends.exe", "Riot Vanguard");
    }
    if let Some(la) = std::env::var_os("LOCALAPPDATA") {
        let roblox = PathBuf::from(la).join("Roblox").join("Versions");
        if roblox.exists() {
            push_unsafe(unsafe_games, "Roblox", "RobloxPlayerBeta.exe", "Hyperion anti-tamper");
        }
    }
}

fn classify_game_directory(
    name: &str,
    dir: &Path,
    preferred_exe: Option<String>,
    safe: &mut HashMap<String, DetectedGameEntry>,
    unsafe_games: &mut HashMap<String, DetectedGameEntry>,
) {
    let mut ac_reason = match_known_unsafe_title(name);
    let mut candidate_exes: Vec<PathBuf> = Vec::new();
    scan_dir_shallow(dir, 0, &mut ac_reason, &mut candidate_exes);

    let chosen_exe = preferred_exe
        .filter(|e| !is_non_game_or_utility(&e.to_ascii_lowercase()))
        .or_else(|| pick_best_64bit_game_exe(dir, &candidate_exes));

    if let Some(reason) = ac_reason {
        push_unsafe(unsafe_games, name.to_owned(), chosen_exe.unwrap_or_default(), reason);
    } else if let Some(exe) = chosen_exe {
        push_safe(safe, name.to_owned(), exe);
    }
}

fn scan_dir_shallow(dir: &Path, depth: usize, ac_reason: &mut Option<&'static str>, exes: &mut Vec<PathBuf>) {
    if depth > 2 || exes.len() > 64 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let fname = entry.file_name().to_string_lossy().into_owned();
        if ac_reason.is_none() {
            *ac_reason = match_anti_cheat_module(&fname);
        }
        if path.is_dir() {
            let lower = fname.to_ascii_lowercase();
            if lower == "easyanticheat" {
                *ac_reason = Some("EasyAntiCheat");
            } else if lower == "battleye" {
                *ac_reason = Some("BattlEye");
            } else if lower == "__anticheat" || lower == "eaanticheat" {
                *ac_reason = Some("EA AntiCheat");
            }
            if depth < 2 && !matches!(lower.as_str(), "_commonredist" | "directx" | "redist" | "content" | "assets" | "data" | "movies" | "videos" | "logs" | "saves") {
                scan_dir_shallow(&path, depth + 1, ac_reason, exes);
            }
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
            let lower = fname.to_ascii_lowercase();
            if !is_non_game_or_utility(&lower) {
                exes.push(path);
            }
        }
    }
}

fn pick_best_64bit_game_exe(root: &Path, exes: &[PathBuf]) -> Option<String> {
    let mut best: Option<(i32, u64, String)> = None;
    let folder_hint = root
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    for p in exes {
        if !is_pe_64bit(p) {
            continue;
        }
        let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let lower = name.to_ascii_lowercase();
        let size = fs::metadata(p).map_or(0, |m| m.len());
        let mut score = 0i32;
        if p.parent() == Some(root) {
            score += 4;
        }
        if lower.contains("-win64-shipping") {
            score += 6;
        }
        if !folder_hint.is_empty() && lower.contains(&folder_hint.replace(' ', "")) {
            score += 5;
        }
        if lower.contains("launcher") {
            score -= 4;
        }
        let better = best
            .as_ref()
            .is_none_or(|(bs, bsz, _)| score > *bs || (score == *bs && size > *bsz));
        if better {
            best = Some((score, size, name));
        }
    }
    best.map(|(_, _, n)| n)
}

fn is_pe_64bit(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else { return false };
    let mut hdr = [0u8; 4096];
    let Ok(n) = f.read(&mut hdr) else { return false };
    if n < 0x40 || &hdr[0..2] != b"MZ" {
        return false;
    }
    let pe_off = u32::from_le_bytes([hdr[0x3c], hdr[0x3d], hdr[0x3e], hdr[0x3f]]) as usize;
    if pe_off + 6 > n || &hdr[pe_off..pe_off + 4] != b"PE\0\0" {
        return false;
    }
    let machine = u16::from_le_bytes([hdr[pe_off + 4], hdr[pe_off + 5]]);
    machine == 0x8664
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
    upload_tex: [Option<ID3D11Texture2D>; RING_SLOTS],
    interval_ns: u64,
    queries: [Option<ID3D11Query>; RING_SLOTS],
    in_flight: [Option<Instant>; RING_SLOTS],
    capture_luid: LUID,
    active_luid: LUID,
    hook_device: Option<(ID3D11Device, ID3D11DeviceContext)>,
    pointer: Pointer,
}

unsafe impl Send for HookConnection {}

impl HookConnection {
    pub fn connect(
        candidate: &HookCandidate,
        fps: u32,
        backend: GlBackend,
        transfer_height: u32,
        device: &ID3D11Device,
    ) -> Result<Self, String> {
        let pid = candidate.pid;
        let hwnd_u64 = candidate.hwnd.0 as usize as u64;
        let nonce = NEXT_NONCE.fetch_add(1, Ordering::Relaxed)
            ^ ((std::process::id() as u64) << 32);

        let ctrl_mem = SharedMem::create_rw(&ctrl_name(pid, nonce), size_of::<HookControlBlock>())?;
        let ctrl_blk = unsafe { &mut *ctrl_mem.view.cast::<HookControlBlock>() };
        ctrl_blk.init(hwnd_u64, fps, backend, true);
        ctrl_blk.transfer_height.store(transfer_height, Ordering::Release);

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

        let queries = Self::create_queries(device)?;
        let capture_luid = super::duplication::adapter_luid(device).unwrap_or_default();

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
            upload_tex: Default::default(),
            interval_ns: hook_ipc::frame_interval_ns(fps),
            queries,
            in_flight: [None; RING_SLOTS],
            capture_luid,
            active_luid: capture_luid,
            hook_device: None,
            pointer: Pointer::default(),
        })
    }

    fn create_queries(device: &ID3D11Device) -> Result<[Option<ID3D11Query>; RING_SLOTS], String> {
        let q_desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
        let mut queries: [Option<ID3D11Query>; RING_SLOTS] = Default::default();
        for q_slot in &mut queries {
            let mut q = None;
            unsafe { device.CreateQuery(&q_desc, Some(&mut q)) }.map_err(|e| e.to_string())?;
            *q_slot = q;
        }
        Ok(queries)
    }

    fn active_context<'a>(&'a self, capture_context: &'a ID3D11DeviceContext) -> &'a ID3D11DeviceContext {
        self.hook_device.as_ref().map_or(capture_context, |(_, c)| c)
    }

    fn active_device<'a>(&'a self, capture_device: &'a ID3D11Device) -> &'a ID3D11Device {
        self.hook_device.as_ref().map_or(capture_device, |(d, _)| d)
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

    pub fn set_rate_divisor(&self, divisor: u32) {
        let ns = self.interval_ns * u64::from(divisor);
        if self.ctrl().interval_ns.load(Ordering::Relaxed) != ns {
            self.ctrl().interval_ns.store(ns, Ordering::Release);
        }
    }

    pub fn set_backend(&self, backend: GlBackend) {
        self.ctrl().gl_backend.store(backend as u32, Ordering::Relaxed);
    }

    fn ctrl(&self) -> &HookControlBlock {
        unsafe { &*self.ctrl.view.cast::<HookControlBlock>() }
    }

    fn release_completed_slots(&mut self, capture_context: &ID3D11DeviceContext) {
        let context = self.hook_device.as_ref().map_or(capture_context, |(_, c)| c).clone();
        for slot in 0..RING_SLOTS {
            let Some(started) = self.in_flight[slot] else { continue };
            let Some(query) = self.queries[slot].as_ref() else { continue };
            let need_flush = started.elapsed() >= Duration::from_millis(12);
            if unsafe { query_done(&context, query, need_flush) } {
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
        // Retire the old generation without spinning or freeing its slot
        // numbers in the new ring. The D3D runtime retains submitted resources.
        if self.in_flight.iter().any(Option::is_some) {
            unsafe { self.active_context(context).Flush() };
            self.queries = Self::create_queries(self.active_device(device))?;
        }
        for slot in 0..RING_SLOTS {
            self.shared_textures[slot] = None;
            self.in_flight[slot] = None;
        }
        self.shm = None;

        let (kind, w, h, fmt, flip_y, game_luid, handles) = {
            let ctrl = self.ctrl();
            let kind = match ctrl.kind.load(Ordering::Acquire) {
                1 => FrameKind::DxgiSharedHandle,
                2 => FrameKind::ShmemBgra,
                _ => FrameKind::None,
            };
            let luid = LUID {
                LowPart: ctrl.adapter_luid_low.load(Ordering::Acquire),
                HighPart: ctrl.adapter_luid_high.load(Ordering::Acquire),
            };
            let handles = std::array::from_fn::<_, RING_SLOTS, _>(|i| ctrl.slot_handles[i].load(Ordering::Acquire));
            (
                kind,
                ctrl.width.load(Ordering::Acquire),
                ctrl.height.load(Ordering::Acquire),
                ctrl.dxgi_format.load(Ordering::Acquire),
                ctrl.flip_y.load(Ordering::Acquire) != 0,
                luid,
                handles,
            )
        };

        let want_game_dev = kind == FrameKind::DxgiSharedHandle
            && (game_luid.LowPart != 0 || game_luid.HighPart != 0)
            && game_luid != self.capture_luid;
        if want_game_dev {
            if self.active_luid != game_luid || self.hook_device.is_none() {
                match super::duplication::device_for_luid(game_luid) {
                    Ok((dev, ctx)) => {
                        self.queries = Self::create_queries(&dev)?;
                        self.hook_device = Some((dev, ctx));
                        self.active_luid = game_luid;
                    }
                    Err(_) => {
                        if self.hook_device.is_some() || self.active_luid != self.capture_luid {
                            self.hook_device = None;
                            self.queries = Self::create_queries(device)?;
                            self.active_luid = self.capture_luid;
                        }
                    }
                }
            }
        } else if self.hook_device.is_some() || self.active_luid != self.capture_luid {
            self.hook_device = None;
            self.queries = Self::create_queries(device)?;
            self.active_luid = self.capture_luid;
        }

        let target_device = self.active_device(device).clone();
        match kind {
            FrameKind::DxgiSharedHandle => {
                for (slot, &raw) in handles.iter().enumerate() {
                    if raw != 0 {
                        let mut tex: Option<ID3D11Texture2D> = None;
                        unsafe { target_device.OpenSharedResource(HANDLE(raw as usize as *mut _), &raw mut tex) }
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
                let reuse_tex = self.upload_tex[0].as_ref().is_some_and(|_| self.width == w && self.height == h && self.dxgi_format == fmt);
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
                    for tex in &mut self.upload_tex {
                        *tex = None;
                        unsafe { target_device.CreateTexture2D(&desc, None, Some(tex)) }.map_err(|e| e.to_string())?;
                    }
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
        mut on_frame: impl FnMut(&ID3D11Device, &ID3D11DeviceContext, &ID3D11Texture2D, (u32, u32), Option<CursorSample>, bool, &ID3D11Query, u64) -> Result<bool, String>,
    ) -> Result<(), String> {
        self.refresh_topology(device, context)?;
        if self.generation == 0 || self.ctrl().generation.load(Ordering::Acquire) != self.generation {
            return Ok(());
        }
        self.release_completed_slots(context);
        if self.kind == FrameKind::None || self.width < 2 || self.height < 2 {
            return Ok(());
        }

        let Some((slot, pts)) = self.ctrl().try_acquire_latest_ready() else {
            return Ok(());
        };
        if self.ctrl().generation.load(Ordering::Acquire) != self.generation {
            self.ctrl().mark_free(slot);
            return Ok(());
        }
        let active_dev = self.active_device(device).clone();
        let active_ctx = self.active_context(context).clone();
        let tex_owned: Option<ID3D11Texture2D> = match self.kind {
            FrameKind::DxgiSharedHandle => self.shared_textures[slot].clone(),
            FrameKind::ShmemBgra => {
                if let (Some(shm), Some(upload)) = (self.shm.as_ref(), self.upload_tex[slot].as_ref())
                    && let Some(slot_bytes) = shm_slot_bytes(self.width, self.height)
                {
                    let src = unsafe { std::slice::from_raw_parts(shm.view.cast::<u8>().add(slot * slot_bytes), slot_bytes) };
                    // Rotate by ownership slot. The converter handles orientation
                    // directly in the video processor or its shader fallback.
                    unsafe { active_ctx.UpdateSubresource(upload, 0, None, src.as_ptr().cast(), self.width * 4, 0) };
                    Some(upload.clone())
                } else {
                    None
                }
            }
            FrameKind::None => None,
        };
        let frame_flip_y = self.flip_y;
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
        match on_frame(&active_dev, &active_ctx, &tex, (self.width, self.height), sample, frame_flip_y, &query, pts) {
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
            let mut converter = match Converter::new(&device, &canvas, (320, 180), (320, 180), 4, false) {
                Ok(c) => c,
                Err(e) => return eprintln!("skipped, no GPU video processor: {e}"),
            };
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

    #[test]
    fn game_detection_parses_steam_files_and_flags_anti_cheat_titles() {
        let vdf = r#"
"libraryfolders"
{
    "0"
    {
        "path"        "C:\\Program Files (x86)\\Steam"
    }
    "1"
    {
        "path"        "D:\\SteamLibrary"
    }
}
"#;
        let libs = parse_steam_library_paths(vdf);
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[1], PathBuf::from(r"D:\SteamLibrary"));

        let acf = r#"
"AppState"
{
    "appid"     "413150"
    "name"      "Stardew Valley"
    "installdir" "Stardew Valley"
}
"#;
        let parsed = parse_steam_manifest(acf).unwrap();
        assert_eq!(parsed.0, "413150");
        assert_eq!(parsed.1, "Stardew Valley");
        assert_eq!(parsed.2, "Stardew Valley");

        assert_eq!(match_known_unsafe_title("VALORANT"), Some("Riot Vanguard"));
        assert_eq!(match_known_unsafe_title("Apex Legends"), Some("EasyAntiCheat"));
        assert_eq!(match_known_unsafe_title("Stardew Valley"), None);
        assert_eq!(match_anti_cheat_module("EasyAntiCheat_EOS_Setup.exe"), Some("EasyAntiCheat"));
    }
}
