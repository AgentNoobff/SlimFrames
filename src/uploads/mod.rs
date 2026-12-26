//! Optional clip sharing. The daemon only submits closed files and receives UI updates.
mod http;
mod providers;
mod queue;
mod s3;
mod store;
#[cfg(test)]
mod tests;

use http::{Request, Response, Transport};
pub use queue::{Queue, Row};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs::File,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use store::{Archive, Protected};
pub use store::{copy_link, defer, take_deferred};

const MB: u64 = 1_000_000;
const DAY: u64 = 86400;
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Selection {
    #[default]
    Auto,
    Custom,
    // Retired destinations must not silently opt users into anonymous hosting.
    #[serde(alias = "PixelStream", alias = "Vidlify")]
    NeedsChoice,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Settings {
    pub replays: bool,
    pub recordings: bool,
    pub copy_link: bool,
    pub provider: Selection,
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub prefix: String,
    pub delivery: String,
    pub access: Protected,
    pub secret: Protected,
    pub path_style: bool,
    pub presign: bool,
}
// Deserialize the persisted fields using the normal defaults, then enforce the
// migration invariant for every read (including deferred jobs).
#[derive(Deserialize)]
#[serde(default = "Settings::default", remote = "Settings")]
struct StoredSettings {
    replays: bool,
    recordings: bool,
    copy_link: bool,
    provider: Selection,
    endpoint: String,
    bucket: String,
    region: String,
    prefix: String,
    delivery: String,
    access: Protected,
    secret: Protected,
    path_style: bool,
    presign: bool,
}
impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let mut settings = StoredSettings::deserialize(deserializer)?;
        if settings.provider == Selection::NeedsChoice {
            settings.replays = false;
            settings.recordings = false;
        }
        Ok(settings)
    }
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            replays: false,
            recordings: false,
            copy_link: true,
            provider: Selection::Auto,
            endpoint: String::new(),
            bucket: String::new(),
            region: "auto".into(),
            prefix: String::new(),
            delivery: String::new(),
            access: Default::default(),
            secret: Default::default(),
            path_style: true,
            presign: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum Provider {
    Savedly,
    Scuttled,
    OkFile,
    Catbox,
    Gofile,
    Filebin,
    Tmpfiles,
    PixelVault,
    Custom,
}
use Provider::*;
const AUTO: [Provider; 8] = [Savedly, Scuttled, OkFile, Catbox, Gofile, Filebin, Tmpfiles, PixelVault];
impl Selection {
    fn providers(self) -> &'static [Provider] {
        match self {
            Self::Auto => &AUTO,
            Self::Custom => &[Custom],
            Self::NeedsChoice => &[],
        }
    }
}
struct Capabilities {
    name: &'static str,
    max: u64,
    lifetime: Option<u64>,
}
impl Provider {
    fn capabilities(self) -> Capabilities {
        let (name, max, lifetime) = match self {
            Savedly => ("SAVEDLY", 200_000 * MB, None),
            Scuttled => ("Scuttled", 50 * MB, None),
            OkFile => ("OkFile", 1 << 30, Some(DAY)),
            Catbox => ("Catbox", 200 * MB, None),
            Gofile => ("Gofile", u64::MAX, None),
            Filebin => ("Filebin", u64::MAX, Some(5 * DAY)),
            Tmpfiles => ("Tmpfiles", 100 * MB, Some(2 * DAY)),
            PixelVault => ("PixelVault", 25 * MB, Some(DAY)),
            Custom => ("Custom S3", 5 << 40, None),
        };
        Capabilities { name, max, lifetime }
    }
    fn eligible(self, clip: &Clip, archive: &Archive, t: u64) -> bool {
        clip.size > 0
            && clip.size <= self.capabilities().max
            && clip.name.to_ascii_lowercase().ends_with(".mp4")
            && archive.available(self, clip.size, t)
    }
}

struct Clip {
    file: File,
    name: String,
    size: u64,
}
#[derive(Clone, Serialize, Deserialize)]
struct UploadResult {
    local: Option<PathBuf>,
    name: String,
    provider: Provider,
    link: String,
    uploaded: u64,
    expires: Option<u64>,
    expiry_text: Option<String>,
    id: Option<String>,
    delete_token: Option<String>,
}
impl UploadResult {
    fn new(provider: Provider, clip: &Clip, link: String) -> Self {
        let uploaded = now();
        Self {
            local: None,
            name: clip.name.clone(),
            provider,
            link,
            uploaded,
            expires: provider.capabilities().lifetime.map(|s| s + uploaded),
            expiry_text: None,
            id: None,
            delete_token: None,
        }
    }
}

type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, PartialEq)]
enum Error {
    Cancelled,
    Local,
    Storage,
    Connect,
    Unknown,
    Invalid(&'static str),
    Rejected(u32),
    Limited(u64),
    Unavailable(u64),
}
impl Error {
    fn message(&self) -> String {
        match self {
            Self::Cancelled => "Cancelled".into(),
            Self::Local => "Cannot read the finalized MP4".into(),
            Self::Storage => "Cannot access encrypted upload data".into(),
            Self::Connect => "Connection or TLS failed".into(),
            Self::Unknown => "Upload unconfirmed. Stopped to avoid a duplicate.".into(),
            Self::Invalid(msg) => (*msg).into(),
            Self::Rejected(401 | 403) => "Access denied. Check credentials or permissions.".into(),
            Self::Rejected(413) => "File exceeds the provider limit".into(),
            Self::Rejected(415 | 422) => "Unsupported file or format".into(),
            Self::Rejected(507) => "Provider storage full".into(),
            Self::Rejected(n) => format!("Upload rejected (HTTP {n})"),
            Self::Limited(n) => format!("Quota or rate limit. Retry after {n}s."),
            Self::Unavailable(n) => format!("Service unavailable. Retry after {n}s."),
        }
    }
}
struct Context<'a> {
    clip: Option<&'a Clip>,
    settings: &'a Settings,
    archive: &'a mut Archive,
    transport: &'a dyn Transport,
    cancelled: &'a AtomicBool,
    progress: &'a dyn Fn(u64),
    provider: Provider,
}
impl Context<'_> {
    fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
    fn pause(&self, seconds: u64) -> Result<()> {
        for _ in 0..seconds * 10 {
            self.check()?;
            std::thread::sleep(Duration::from_millis(100))
        }
        self.check()
    }
    fn send(&mut self, r: Request) -> Result<Response> {
        for retry in 0..=2 {
            self.check()?;
            let err = match self.transport.send(&r, self) {
                Ok(resp) => match resp.status {
                    200..=299 => return Ok(resp),
                    429 => Error::Limited(resp.retry.unwrap_or(60).max(1)),
                    507 => {
                        self.archive
                            .cooldown
                            .insert(self.provider, now().saturating_add(resp.retry.unwrap_or(300)));
                        return Err(Error::Rejected(507));
                    }
                    408 | 500..=599 if r.repeatable => Error::Unavailable(resp.retry.unwrap_or(1 << retry).max(1)),
                    408 | 500..=599 => {
                        self.archive
                            .cooldown
                            .insert(self.provider, now().saturating_add(resp.retry.unwrap_or(60)));
                        return Err(Error::Unknown);
                    }
                    n => return Err(Error::Rejected(n)),
                },
                Err(e) => e,
            };
            let wait = match err {
                Error::Connect => 1 << retry,
                Error::Unknown if r.repeatable => 1 << retry,
                Error::Unavailable(s) if s <= 4 => s.max(1 << retry),
                _ => return Err(err),
            };
            if retry == 2 {
                // A failed read or numbered part cannot itself publish the file.
                return Err(if r.repeatable && err == Error::Unknown {
                    Error::Unavailable(60)
                } else {
                    err
                });
            }
            self.pause(wait)?;
        }
        unreachable!()
    }
}

// A single provider interface for both manual selection and ordered Auto dispatch.
fn dispatch(
    ctx: &mut Context,
    mut attempt: impl FnMut(Provider, &mut Context) -> Result<UploadResult>,
) -> Result<UploadResult> {
    if ctx.settings.provider == Selection::NeedsChoice {
        return Err(Error::Invalid("Choose an upload provider in Settings."));
    }
    let clip = ctx.clip.ok_or(Error::Local)?;
    let mut last = Error::Invalid("No eligible host. Check size, format and quotas.");
    for &p in ctx.settings.provider.providers() {
        ctx.check()?;
        if !p.eligible(clip, ctx.archive, now()) {
            if ctx.settings.provider != Selection::Auto {
                return Err(if clip.size > p.capabilities().max {
                    Error::Rejected(413)
                } else if !ctx.archive.available(p, clip.size, now()) {
                    match ctx.archive.cooldown.get(&p).filter(|&&until| until > now()) {
                        Some(until) => Error::Limited(until.saturating_sub(now())),
                        None => Error::Invalid("Provider upload quota reached. Try later."),
                    }
                } else {
                    Error::Rejected(415)
                });
            }
            continue;
        }
        ctx.provider = p;
        // Preparations and temporary playground uploads count against request limits.
        if matches!(p, OkFile | PixelVault) {
            ctx.archive.record(p, clip.size, now())
        }
        let result = attempt(p, ctx);
        match result {
            Ok(done) => {
                if !matches!(p, OkFile | PixelVault) {
                    ctx.archive.record(p, clip.size, now())
                }
                if p == Gofile {
                    ctx.archive.gofile_items += 1
                }
                return Ok(done);
            }
            Err(e @ (Error::Cancelled | Error::Unknown | Error::Storage | Error::Local)) => return Err(e),
            Err(e) => {
                if let Error::Limited(seconds) | Error::Unavailable(seconds) = e {
                    ctx.archive.cooldown.insert(p, now().saturating_add(seconds));
                }
                last = e;
            }
        }
    }
    Err(last)
}
