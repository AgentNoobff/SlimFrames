//! The regular config only holds DPAPI ciphertext for credential fields.
//! The sidecar also protects share links (including signed GETs) and deletion tokens.
use super::*;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::*;
use windows::core::PCWSTR;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Protected(Vec<u8>);

fn dpapi(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(|_| Error::Storage)?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        }
        .map_err(|_| Error::Storage)?;
        let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        Ok(data)
    }
}
impl Protected {
    pub fn is_set(&self) -> bool {
        !self.0.is_empty()
    }
    pub fn set(&mut self, value: &str) -> bool {
        if value.is_empty() {
            self.0.clear();
            return true;
        }
        if value.len() > 4096 || value.chars().any(char::is_control) {
            return false;
        }
        let Ok(bytes) = dpapi(value.as_bytes(), true) else {
            return false;
        };
        self.0 = bytes;
        true
    }
    pub(super) fn reveal(&self) -> Result<String> {
        if !self.is_set() {
            return Err(Error::Invalid("Enter credentials in Uploads"));
        }
        String::from_utf8(dpapi(&self.0, false)?).map_err(|_| Error::Storage)
    }
}

pub(super) fn random_id() -> Result<String> {
    let mut bytes = [0; 16];
    unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(|_| Error::Storage)?;
    Ok(format!("{:032x}", u128::from_ne_bytes(bytes)))
}

// Only for files finalized as the application exits. Never replay an in-flight POST.
#[derive(Serialize, Deserialize)]
struct Deferred {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

pub fn defer(settings: &Settings, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let Some(file) = crate::config::path().map(|p| p.with_file_name("uploads-pending.dat")) else {
        return;
    };
    let pending: Vec<_> = paths
        .into_iter()
        .filter_map(|path| {
            let meta = path.metadata().ok()?;
            Some(Deferred {
                path,
                size: meta.len(),
                modified: meta.modified().ok()?,
            })
        })
        .collect();
    if let Ok(json) = serde_json::to_vec(&(settings, pending))
        && let Ok(bytes) = dpapi(&json, true)
    {
        let _ = crate::config::write_replacing(&file, &bytes);
    }
}

pub fn take_deferred(settings: &Settings) -> Vec<PathBuf> {
    let Some(file) = crate::config::path().map(|p| p.with_file_name("uploads-pending.dat")) else {
        return vec![];
    };
    let Ok(bytes) = std::fs::read(&file) else { return vec![] };
    if std::fs::remove_file(file).is_err() {
        return vec![];
    }
    let Ok(json) = dpapi(&bytes, false) else { return vec![] };
    let Ok((original, paths)) = serde_json::from_slice::<(Settings, Vec<Deferred>)>(&json) else {
        return vec![];
    };
    if &original != settings || !(settings.replays || settings.recordings) {
        return vec![];
    }
    paths
        .into_iter()
        .filter_map(|d| {
            let meta = d.path.metadata().ok()?;
            (meta.len() == d.size && meta.modified().ok()? == d.modified).then_some(d.path)
        })
        .collect()
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Archive {
    pub history: VecDeque<UploadResult>,
    pub guest: String,
    pub usage: VecDeque<(Provider, u64, u64)>,
    pub cooldown: std::collections::HashMap<Provider, u64>,
    pub gofile_items: u32,
}
impl Archive {
    fn path() -> Result<PathBuf> {
        crate::config::path()
            .map(|p| p.with_file_name("uploads.dat"))
            .ok_or(Error::Storage)
    }
    pub fn load() -> Result<Self> {
        match std::fs::read(Self::path()?) {
            Ok(data) => serde_json::from_slice(&dpapi(&data, false)?).map_err(|_| Error::Storage),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            _ => Err(Error::Storage),
        }
    }
    pub fn save(&self) -> Result<()> {
        let plain = serde_json::to_vec(self).map_err(|_| Error::Storage)?;
        crate::config::write_replacing(&Self::path()?, &dpapi(&plain, true)?).map_err(|_| Error::Storage)
    }
    pub fn record(&mut self, p: Provider, size: u64, t: u64) {
        self.usage.retain(|(_, when, _)| t.saturating_sub(*when) < 86400);
        self.usage.push_back((p, t, size));
    }
    pub fn available(&self, p: Provider, size: u64, t: u64) -> bool {
        if self.cooldown.get(&p).is_some_and(|until| *until > t) {
            return false;
        }
        let (mut hour, mut day, mut bytes, mut recent) = (0, 0, 0u64, 0);
        for &(provider, when, n) in &self.usage {
            let age = t.saturating_sub(when);
            if provider == p && age < 86400 {
                hour += i32::from(age < 3600);
                recent += i32::from(age < 600);
                day += 1;
                bytes = bytes.saturating_add(n);
            }
        }
        match p {
            Provider::Savedly => hour < 500 && day < 3000 && bytes.saturating_add(size) <= 200_000 * MB,
            Provider::Scuttled => bytes.saturating_add(size) <= 200 * MB,
            Provider::OkFile => recent < 80,
            Provider::Gofile => self.gofile_items < 10_000,
            Provider::PixelVault => hour < 3,
            _ => true,
        }
    }
}

pub fn copy_link(hwnd: isize, link: &str) -> bool {
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE, HWND},
        System::{DataExchange::*, Memory::*},
    };
    let wide: Vec<u16> = link.encode_utf16().chain([0]).collect();
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) else {
            return false;
        };
        let dst = GlobalLock(mem);
        if !dst.is_null() {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dst.cast(), wide.len());
            let _ = GlobalUnlock(mem);
            if OpenClipboard(Some(HWND(hwnd as *mut _))).is_ok() {
                let ok = EmptyClipboard().is_ok() && SetClipboardData(13, Some(HANDLE(mem.0))).is_ok();
                let _ = CloseClipboard();
                if ok {
                    return true;
                }
            }
        }
        let _ = GlobalFree(Some(mem));
    }
    false
}
