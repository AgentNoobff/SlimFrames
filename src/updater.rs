//! GitHub Releases updater with SemVer comparison, SHA-256 verification, ZIP extraction,
//! and detached self-replacement for Windows.

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use crate::platform::http;

pub const GITHUB_REPO: &str = "AgentNoobff/SlimFrames";
const MAX_API_BYTES: usize = 512 * 1024;
const MAX_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreId {
    Num(u64),
    Alpha(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Num(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pre: Vec<PreId>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().strip_prefix('v').or_else(|| raw.trim().strip_prefix('V')).unwrap_or(raw.trim());
        let no_build = s.split('+').next()?.trim();
        if no_build.is_empty() {
            return None;
        }
        let (core, pre_str) = match no_build.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (no_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = match parts.next() {
            Some(p) => p.parse::<u64>().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }

        let mut pre = Vec::new();
        if let Some(p) = pre_str {
            if p.is_empty() {
                return None;
            }
            for seg in p.split('.') {
                if seg.is_empty() {
                    return None;
                }
                if seg.bytes().all(|b| b.is_ascii_digit()) {
                    pre.push(PreId::Num(seg.parse::<u64>().ok()?));
                } else {
                    pre.push(PreId::Alpha(seg.to_ascii_lowercase()));
                }
            }
        }

        Some(Self { major, minor, patch, pre })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn current_version_str() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn is_newer_tag(remote_tag: &str, local_version: &str) -> bool {
    let Some(remote) = SemVer::parse(remote_tag) else {
        return false;
    };
    let Some(local) = SemVer::parse(local_version) else {
        return false;
    };
    remote > local
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub zip_url: Option<String>,
    pub zip_sha256_url: Option<String>,
    pub exe_url: Option<String>,
    pub exe_sha256_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate { latest_tag: String },
    UpdateAvailable(ReleaseInfo),
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

pub fn parse_tag_from_redirect_location(location: &str) -> Option<String> {
    let before_query = location.split(['?', '#']).next()?.trim_end_matches('/');
    let (_, tag) = before_query.rsplit_once("/releases/tag/")?;
    let tag = tag.trim();
    if tag.is_empty() || SemVer::parse(tag).is_none() {
        return None;
    }
    Some(tag.to_owned())
}

pub fn parse_github_release_json(bytes: &[u8]) -> Result<Option<ReleaseInfo>, String> {
    let rel: GhRelease = serde_json::from_slice(bytes).map_err(|e| format!("invalid release JSON: {e}"))?;
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let mut zip_name = None;
    let mut zip_url = None;
    let mut exe_url = None;
    let mut exe_sha256_url = None;

    for a in &rel.assets {
        let lower = a.name.to_ascii_lowercase();
        if lower.ends_with("-windows-x86_64.zip") || (zip_url.is_none() && lower.ends_with(".zip")) {
            zip_name = Some(a.name.clone());
            zip_url = Some(a.browser_download_url.clone());
        } else if lower == "slimframes.exe" {
            exe_url = Some(a.browser_download_url.clone());
        } else if lower == "slimframes.exe.sha256" {
            exe_sha256_url = Some(a.browser_download_url.clone());
        }
    }

    let zip_sha256_url = zip_name.as_ref().and_then(|zn| {
        let target = format!("{zn}.sha256").to_ascii_lowercase();
        rel.assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase() == target)
            .map(|a| a.browser_download_url.clone())
    });

    Ok(Some(ReleaseInfo {
        tag: rel.tag_name,
        zip_url,
        zip_sha256_url,
        exe_url,
        exe_sha256_url,
    }))
}

pub fn fallback_release_info(tag: &str) -> ReleaseInfo {
    let base = format!("https://github.com/{GITHUB_REPO}/releases/download/{tag}");
    ReleaseInfo {
        tag: tag.to_owned(),
        zip_url: Some(format!("{base}/slimframes-{tag}-windows-x86_64.zip")),
        zip_sha256_url: Some(format!("{base}/slimframes-{tag}-windows-x86_64.zip.sha256")),
        exe_url: Some(format!("{base}/slimframes.exe")),
        exe_sha256_url: None,
    }
}

/// Checks GitHub Releases for a newer release using the zero-quota redirect check first.
pub fn check_latest_release() -> Result<CheckOutcome, String> {
    if cfg!(test) {
        return Err("update check disabled in unit tests".into());
    }

    let latest_web_url = format!("https://github.com/{GITHUB_REPO}/releases/latest");
    let mut redirect_tag: Option<String> = None;

    if let Ok(resp) = http::head_no_redirect(&latest_web_url, 10_000)
        && (300..400).contains(&resp.status)
        && let Some(loc) = resp.location.as_deref()
        && let Some(tag) = parse_tag_from_redirect_location(loc)
    {
        if !is_newer_tag(&tag, current_version_str()) {
            return Ok(CheckOutcome::UpToDate { latest_tag: tag });
        }
        redirect_tag = Some(tag);
    }

    let api_url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    match http::get_bytes(&api_url, &["Accept: application/vnd.github+json"], MAX_API_BYTES, 15_000) {
        Ok(resp) if resp.status == 200 => {
            if let Some(info) = parse_github_release_json(&resp.body)? {
                if is_newer_tag(&info.tag, current_version_str()) {
                    return Ok(CheckOutcome::UpdateAvailable(info));
                }
                return Ok(CheckOutcome::UpToDate { latest_tag: info.tag });
            }
            if let Some(tag) = redirect_tag {
                return Ok(CheckOutcome::UpdateAvailable(fallback_release_info(&tag)));
            }
            Ok(CheckOutcome::UpToDate {
                latest_tag: format!("v{}", current_version_str()),
            })
        }
        Ok(resp) => {
            if let Some(tag) = redirect_tag {
                return Ok(CheckOutcome::UpdateAvailable(fallback_release_info(&tag)));
            }
            Err(format!("GitHub returned HTTP {}", resp.status))
        }
        Err(err) => {
            if let Some(tag) = redirect_tag {
                return Ok(CheckOutcome::UpdateAvailable(fallback_release_info(&tag)));
            }
            Err(err)
        }
    }
}

pub fn parse_sha256_file(text: &str) -> Option<String> {
    let token = text.split_whitespace().next()?.trim();
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(token.to_ascii_lowercase())
    } else {
        None
    }
}

/// Extracts `slimframes.exe` from a PKZIP buffer (supports Store=0 and Deflate=8).
pub fn extract_exe_from_zip(zip: &[u8]) -> Result<Vec<u8>, String> {
    let eocd_pos = find_eocd(zip).ok_or_else(|| "missing ZIP end of central directory".to_owned())?;
    let total_entries = read_u16_le(zip, eocd_pos + 10)? as usize;
    let cd_offset = read_u32_le(zip, eocd_pos + 16)? as usize;

    let mut pos = cd_offset;
    for _ in 0..total_entries {
        if pos + 46 > zip.len() || &zip[pos..pos + 4] != b"PK\x01\x02" {
            return Err("corrupt ZIP central directory".into());
        }
        let method = read_u16_le(zip, pos + 10)?;
        let expected_crc = read_u32_le(zip, pos + 16)?;
        let comp_size = read_u32_le(zip, pos + 20)? as usize;
        let uncomp_size = read_u32_le(zip, pos + 24)? as usize;
        let name_len = read_u16_le(zip, pos + 28)? as usize;
        let extra_len = read_u16_le(zip, pos + 30)? as usize;
        let comment_len = read_u16_le(zip, pos + 32)? as usize;
        let local_off = read_u32_le(zip, pos + 42)? as usize;

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        if name_end > zip.len() {
            return Err("truncated ZIP filename".into());
        }
        let name = String::from_utf8_lossy(&zip[name_start..name_end]);
        let base = name.rsplit(['/', '\\']).next().unwrap_or(&name);
        if base.eq_ignore_ascii_case("slimframes.exe") {
            if local_off + 30 > zip.len() || &zip[local_off..local_off + 4] != b"PK\x03\x04" {
                return Err("corrupt ZIP local file header".into());
            }
            let l_name_len = read_u16_le(zip, local_off + 26)? as usize;
            let l_extra_len = read_u16_le(zip, local_off + 28)? as usize;
            let data_start = local_off + 30 + l_name_len + l_extra_len;
            let data_end = data_start.checked_add(comp_size).ok_or("ZIP size overflow")?;
            if data_end > zip.len() {
                return Err("truncated ZIP entry data".into());
            }
            let compressed = &zip[data_start..data_end];
            let out = match method {
                0 => compressed.to_vec(),
                8 => miniz_oxide::inflate::decompress_to_vec(compressed)
                    .map_err(|e| format!("ZIP inflate failed: {e:?}"))?,
                other => return Err(format!("unsupported ZIP compression method {other}")),
            };
            if out.len() != uncomp_size {
                return Err("ZIP uncompressed size mismatch".into());
            }
            if crc32(&out) != expected_crc {
                return Err("ZIP CRC-32 mismatch".into());
            }
            return Ok(out);
        }

        pos = name_end + extra_len + comment_len;
    }

    Err("slimframes.exe not found inside release archive".into())
}

fn find_eocd(zip: &[u8]) -> Option<usize> {
    if zip.len() < 22 {
        return None;
    }
    let min_pos = zip.len().saturating_sub(22 + 65_535);
    (min_pos..=zip.len() - 22)
        .rev()
        .find(|&i| &zip[i..i + 4] == b"PK\x05\x06")
}

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, String> {
    let b: [u8; 2] = buf.get(off..off + 2).ok_or("unexpected EOF")?.try_into().unwrap();
    Ok(u16::from_le_bytes(b))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let b: [u8; 4] = buf.get(off..off + 4).ok_or("unexpected EOF")?.try_into().unwrap();
    Ok(u32::from_le_bytes(b))
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Verifies minimal PE x64 signature so HTML error pages or corrupt files are rejected.
pub fn validate_pe_x64(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 64 * 1024 {
        return Err("downloaded executable is too small".into());
    }
    if bytes.get(0..2) != Some(b"MZ") {
        return Err("downloaded file is not a valid Windows executable".into());
    }
    let pe_off = read_u32_le(bytes, 0x3C)? as usize;
    if bytes.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
        return Err("missing PE signature".into());
    }
    let machine = read_u16_le(bytes, pe_off + 4)?;
    if machine != 0x8664 {
        return Err(format!("unexpected executable architecture {machine:#x}"));
    }
    Ok(())
}

pub fn update_staging_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("slimframes")
        .join("update")
}

pub fn staged_exe_path(tag: &str) -> PathBuf {
    let safe_tag: String = tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect();
    update_staging_dir().join(format!("slimframes-{safe_tag}.exe"))
}

/// Downloads, verifies, and stages the new executable on disk.
pub fn download_and_stage(release: &ReleaseInfo) -> Result<PathBuf, String> {
    if cfg!(test) {
        return Err("download disabled in unit tests".into());
    }

    let staged = staged_exe_path(&release.tag);
    if staged.is_file()
        && let Ok(existing) = fs::read(&staged)
        && validate_pe_x64(&existing).is_ok()
    {
        return Ok(staged);
    }

    let exe_bytes = download_verified_exe(release)?;
    validate_pe_x64(&exe_bytes)?;

    let dir = update_staging_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("create staging dir: {e}"))?;
    let tmp = staged.with_extension("exe.part");
    let res = File::create(&tmp).and_then(|mut f| {
        f.write_all(&exe_bytes)?;
        f.sync_all()
    });
    match res.and_then(|()| fs::rename(&tmp, &staged)) {
        Ok(()) => Ok(staged),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(format!("stage update executable: {e}"))
        }
    }
}

fn download_verified_exe(release: &ReleaseInfo) -> Result<Vec<u8>, String> {
    if let (Some(zip_url), Some(sha_url)) = (&release.zip_url, &release.zip_sha256_url)
        && let Ok(sha_resp) = http::get_bytes(sha_url, &[], 4096, 20_000)
        && sha_resp.status == 200
        && let Some(expected_hash) = parse_sha256_file(&String::from_utf8_lossy(&sha_resp.body))
    {
        let zip_resp = http::get_bytes(zip_url, &[], MAX_DOWNLOAD_BYTES, 120_000)?;
        if zip_resp.status != 200 {
            return Err(format!("download archive failed with HTTP {}", zip_resp.status));
        }
        let actual_hash = http::sha256_hex(&zip_resp.body)?;
        if actual_hash != expected_hash {
            return Err("release archive SHA-256 verification failed".into());
        }
        return extract_exe_from_zip(&zip_resp.body);
    }

    let exe_url = release
        .exe_url
        .as_deref()
        .ok_or_else(|| "no Windows download asset found on release".to_owned())?;
    let exe_resp = http::get_bytes(exe_url, &[], MAX_DOWNLOAD_BYTES, 120_000)?;
    if exe_resp.status != 200 {
        return Err(format!("download executable failed with HTTP {}", exe_resp.status));
    }
    if let Some(sha_url) = &release.exe_sha256_url
        && let Ok(sha_resp) = http::get_bytes(sha_url, &[], 4096, 20_000)
        && sha_resp.status == 200
        && let Some(expected) = parse_sha256_file(&String::from_utf8_lossy(&sha_resp.body))
    {
        let actual = http::sha256_hex(&exe_resp.body)?;
        if actual != expected {
            return Err("executable SHA-256 verification failed".into());
        }
    }
    Ok(exe_resp.body)
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".slimframes-probe-{}", std::process::id()));
    match File::create(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Spawns the staged executable in `--apply-update` mode so it replaces the running exe once it exits.
pub fn launch_apply_helper(staged_exe: &Path, new_tag: &str) -> Result<(), String> {
    let current_exe = std::env::current_exe().map_err(|e| format!("locate current exe: {e}"))?;
    let parent_dir = current_exe.parent().ok_or("missing exe directory")?;
    let pid = std::process::id().to_string();

    if dir_is_writable(parent_dir) {
        Command::new(staged_exe)
            .args(["--apply-update", &pid])
            .arg(&current_exe)
            .arg(new_tag)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("launch updater helper: {e}"))?;
        return Ok(());
    }

    // Elevated fallback when SlimFrames lives in a UAC-protected folder such as Program Files.
    let params = format!(
        "--apply-update {} \"{}\" \"{}\"",
        pid,
        current_exe.display(),
        new_tag.replace('"', "")
    );
    shell_execute_runas(staged_exe, &params)
}

fn shell_execute_runas(exe: &Path, params: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, w};

    let exe_w = HSTRING::from(exe.as_os_str());
    let params_w = HSTRING::from(params);
    let inst = unsafe { ShellExecuteW(None, w!("runas"), &exe_w, &params_w, None, SW_HIDE) };
    if (inst.0 as isize) <= 32 {
        return Err("administrator permission declined or failed".into());
    }
    Ok(())
}

/// Runs inside the staged executable (`--apply-update <pid> <target_exe> <new_tag>`).
pub fn run_apply_update(args: &[String]) -> Result<(), String> {
    let pid: u32 = args.first().ok_or("missing parent pid")?.parse().map_err(|_| "invalid pid")?;
    let target_exe = PathBuf::from(args.get(1).ok_or("missing target exe path")?);
    let new_tag = args.get(2).cloned().unwrap_or_else(|| format!("v{}", current_version_str()));

    wait_for_pid_exit(pid, 25_000);

    let staged_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let new_bytes = fs::read(&staged_exe).map_err(|e| format!("read staged update: {e}"))?;
    validate_pe_x64(&new_bytes)?;

    let old_backup = target_exe.with_extension("exe.old");
    let temp_target = target_exe.with_extension("exe.new");

    let mut last_err = String::new();
    let mut replaced = false;
    for _ in 0..30 {
        let _ = fs::remove_file(&old_backup);
        let _ = fs::remove_file(&temp_target);

        let moved_old = if target_exe.exists() {
            match fs::rename(&target_exe, &old_backup) {
                Ok(()) => true,
                Err(e) => {
                    last_err = e.to_string();
                    std::thread::sleep(Duration::from_millis(150));
                    continue;
                }
            }
        } else {
            false
        };

        let wrote = File::create(&temp_target).and_then(|mut f| {
            f.write_all(&new_bytes)?;
            f.sync_all()
        });
        match wrote.and_then(|()| fs::rename(&temp_target, &target_exe)) {
            Ok(()) => {
                replaced = true;
                break;
            }
            Err(e) => {
                last_err = e.to_string();
                let _ = fs::remove_file(&temp_target);
                if moved_old && !target_exe.exists() {
                    let _ = fs::rename(&old_backup, &target_exe);
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }

    if !replaced {
        return Err(format!("could not replace {}: {last_err}", target_exe.display()));
    }

    Command::new(&target_exe)
        .arg("--updated")
        .arg(&staged_exe)
        .arg(&new_tag)
        .spawn()
        .map_err(|e| format!("relaunch updated SlimFrames: {e}"))?;
    Ok(())
}

fn wait_for_pid_exit(pid: u32, timeout_ms: u32) {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

    unsafe {
        if let Ok(proc) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(proc, timeout_ms) == WAIT_OBJECT_0;
            let _ = CloseHandle(proc);
        }
    }
}

/// Cleans up staged files and `.old` backup on startup, returning the updated tag if launched after an update.
pub fn cleanup_after_startup(args: &[String]) -> Option<String> {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("exe.old");
        if old.exists() {
            let _ = fs::remove_file(&old);
        }
    }

    if args.get(1).map(String::as_str) != Some("--updated") {
        return None;
    }

    let staged = args.get(2).map(PathBuf::from);
    let tag = args.get(3).cloned();
    if let Some(staged_path) = staged {
        std::thread::spawn(move || {
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(250));
                if !staged_path.exists() || fs::remove_file(&staged_path).is_ok() {
                    break;
                }
            }
            if let Ok(exe) = std::env::current_exe() {
                let _ = fs::remove_file(exe.with_extension("exe.old"));
            }
        });
    }
    tag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_handles_stable_and_prerelease_test_versions() {
        assert!(is_newer_tag("v0.5.0", "0.4.0"));
        assert!(is_newer_tag("0.4.1", "0.4.0"));
        assert!(!is_newer_tag("v0.3.0", "0.4.0"));
        assert!(!is_newer_tag("v0.4.0", "0.4.0"));

        assert!(is_newer_tag("v0.4.1-test.1", "0.4.0"));
        assert!(is_newer_tag("v0.4.1-beta.2", "0.4.1-beta.1"));
        assert!(is_newer_tag("v0.4.1", "0.4.1-rc.1"));
        assert!(!is_newer_tag("v0.4.0-rc.1", "0.4.0"));
        assert!(!is_newer_tag("not-a-version", "0.4.0"));
    }

    #[test]
    fn parses_redirect_location_and_release_json() {
        assert_eq!(
            parse_tag_from_redirect_location("https://github.com/AgentNoobff/SlimFrames/releases/tag/v0.5.0").as_deref(),
            Some("v0.5.0")
        );
        assert_eq!(
            parse_tag_from_redirect_location("https://github.com/AgentNoobff/SlimFrames/releases/tag/v0.5.0-test/").as_deref(),
            Some("v0.5.0-test")
        );
        assert_eq!(parse_tag_from_redirect_location("https://github.com/AgentNoobff/SlimFrames/releases"), None);

        let json = br#"{
            "tag_name": "v0.5.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {"name": "slimframes-v0.5.0-windows-x86_64.zip", "browser_download_url": "https://example.com/app.zip"},
                {"name": "slimframes-v0.5.0-windows-x86_64.zip.sha256", "browser_download_url": "https://example.com/app.zip.sha256"},
                {"name": "slimframes.exe", "browser_download_url": "https://example.com/slimframes.exe"}
            ]
        }"#;
        let parsed = parse_github_release_json(json).unwrap().unwrap();
        assert_eq!(parsed.tag, "v0.5.0");
        assert_eq!(parsed.zip_url.as_deref(), Some("https://example.com/app.zip"));
        assert_eq!(parsed.zip_sha256_url.as_deref(), Some("https://example.com/app.zip.sha256"));
        assert_eq!(parsed.exe_url.as_deref(), Some("https://example.com/slimframes.exe"));
    }

    #[test]
    fn parses_sha256_file_and_validates_pe() {
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(parse_sha256_file(&format!("{digest}  slimframes-v0.5.0-windows-x86_64.zip\r\n")).as_deref(), Some(digest));
        assert_eq!(parse_sha256_file("short"), None);
        assert!(validate_pe_x64(b"<html>404</html>").is_err());

        let mut pe = vec![0u8; 64 * 1024];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        assert!(validate_pe_x64(&pe).is_ok());

        let fb = fallback_release_info("v0.5.0");
        assert!(fb.zip_url.as_deref().unwrap().ends_with("slimframes-v0.5.0-windows-x86_64.zip"));
        assert!(fb.zip_sha256_url.as_deref().unwrap().ends_with(".sha256"));
        assert!(fb.exe_url.as_deref().unwrap().ends_with("/slimframes.exe"));
    }

    #[test]
    fn zip_extractor_unpacks_deflated_slimframes_exe() {
        let payload = b"MZ-test-binary-payload-repeated-repeated-repeated";
        let compressed = miniz_oxide::deflate::compress_to_vec(payload, 6);
        let crc = crc32(payload);
        let name = b"slimframes.exe";

        let mut zip = Vec::new();
        // Local file header
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&8u16.to_le_bytes()); // Deflate
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(&compressed);

        let cd_offset = zip.len() as u32;
        // Central directory header
        zip.extend_from_slice(b"PK\x01\x02");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&8u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(name);
        let cd_size = (zip.len() as u32) - cd_offset;

        // End of central directory
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_offset.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());

        assert_eq!(extract_exe_from_zip(&zip).unwrap(), payload);
    }
}
