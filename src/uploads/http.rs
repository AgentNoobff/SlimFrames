//! Synchronous, no-redirect WinHTTP transport used only on the upload worker.
//! Never include headers, URLs or arbitrary response text in an error.
use super::*;
use crate::platform::http::{InternetHandle, query_header_string};
use serde_json::Value;
use std::{
    ffi::c_void,
    io::{Read, Seek, SeekFrom},
};
use windows::{
    Win32::Networking::WinHttp::*,
    core::{HSTRING, PCWSTR},
};

pub(super) struct Request {
    pub verb: &'static str,
    pub url: String,
    pub headers: Vec<String>,
    pub prefix: Vec<u8>,
    pub span: Option<(u64, u64)>,
    pub suffix: Vec<u8>,
    // Only reads and replaceable numbered parts may be replayed after sending.
    pub repeatable: bool,
}
impl Request {
    pub fn new(verb: &'static str, url: &str) -> Self {
        Self {
            verb,
            url: url.into(),
            headers: vec![],
            prefix: vec![],
            span: None,
            suffix: vec![],
            repeatable: matches!(verb, "GET" | "HEAD"),
        }
    }
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push(format!("{name}: {value}"));
        self
    }
    pub fn raw(mut self, start: u64, len: u64, mime: &str) -> Self {
        self.span = Some((start, len));
        self.header("Content-Type", mime)
    }
    pub fn bytes(mut self, data: Vec<u8>, mime: &str) -> Self {
        self.prefix = data;
        self.header("Content-Type", mime)
    }
    pub fn json(self, data: Value) -> Self {
        self.bytes(data.to_string().into_bytes(), "application/json")
    }
    pub fn part(mut self) -> Self {
        self.repeatable = true;
        self
    }
    pub fn form(mut self, c: &Clip, field: &str, values: &[(&str, &str)]) -> Result<Self> {
        let b = store::random_id()?;
        for (key, value) in values {
            self.prefix
                .extend(format!("--{b}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n").bytes());
        }
        self.prefix.extend(format!("--{b}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{}\"\r\nContent-Type: video/mp4\r\n\r\n",c.name).bytes());
        self.span = Some((0, c.size));
        self.suffix = format!("\r\n--{b}--\r\n").into_bytes();
        Ok(self.header("Content-Type", &format!("multipart/form-data; boundary={b}")))
    }
    pub fn stream(&self, ctx: &Context, mut write: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        ctx.check()?;
        write(&self.prefix)?;
        if let Some((start, len)) = self.span {
            let mut file = &ctx.clip.ok_or(Error::Local)?.file;
            file.seek(SeekFrom::Start(start)).map_err(|_| Error::Local)?;
            let mut buffer = vec![0; 128 * 1024];
            let mut done = 0;
            while done < len {
                ctx.check()?;
                let n = (len - done).min(buffer.len() as u64) as usize;
                file.read_exact(&mut buffer[..n]).map_err(|_| Error::Local)?;
                write(&buffer[..n])?;
                done += n as u64;
                (ctx.progress)(start + done);
            }
        }
        write(&self.suffix)
    }
}
#[derive(Default)]
pub(super) struct Response {
    pub status: u32,
    pub etag: Option<String>,
    pub retry: Option<u64>,
    pub length: Option<u64>,
    pub body: Vec<u8>,
}
impl Response {
    pub fn json(&self) -> Result<Value> {
        serde_json::from_slice(&self.body).map_err(|_| Error::Unknown)
    }
    pub fn text(&self) -> Result<&str> {
        std::str::from_utf8(&self.body)
            .map(str::trim)
            .map_err(|_| Error::Unknown)
    }
}
pub(super) trait Transport {
    fn send(&self, request: &Request, ctx: &Context) -> Result<Response>;
}

pub(super) fn https(s: &str) -> Result<url::Url> {
    let u = url::Url::parse(s).map_err(|_| Error::Invalid("Invalid HTTPS address"))?;
    if u.scheme() != "https"
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
        || s.contains(['\\', '\r', '\n', '\0'])
    {
        return Err(Error::Invalid("Use HTTPS without embedded credentials"));
    }
    Ok(u)
}
pub(super) fn retry_seconds(s: &str) -> Option<u64> {
    s.parse().ok().or_else(|| {
        httpdate::parse_http_date(s)
            .ok()
            .map(|t| t.duration_since(SystemTime::now()).unwrap_or_default().as_secs() + 1)
    })
}
fn handle(raw: *mut c_void) -> Result<InternetHandle> {
    if raw.is_null() {
        Err(Error::Connect)
    } else {
        Ok(InternetHandle(raw))
    }
}
pub(super) struct WinHttp;
impl Transport for WinHttp {
    fn send(&self, r: &Request, ctx: &Context) -> Result<Response> {
        if cfg!(test) {
            return Err(Error::Connect);
        }
        let url = https(&r.url)?;
        if r.headers.iter().any(|s| s.contains(['\r', '\n', '\0'])) {
            return Err(Error::Invalid("Invalid request header"));
        }
        let agent = HSTRING::from(concat!("SlimFrames/", env!("CARGO_PKG_VERSION")));
        let host = HSTRING::from(url.host_str().ok_or(Error::Connect)?);
        let path = HSTRING::from(&url[url::Position::BeforePath..]);
        let verb = HSTRING::from(r.verb);
        let null = PCWSTR::null();
        unsafe {
            let session = handle(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null, null, 0))?;
            WinHttpSetTimeouts(session.0, 5000, 10000, 20000, 30000).map_err(|_| Error::Connect)?;
            let conn = handle(WinHttpConnect(session.0, &host, url.port().unwrap_or(443), 0))?;
            let req = handle(WinHttpOpenRequest(
                conn.0,
                &verb,
                &path,
                null,
                null,
                std::ptr::null(),
                WINHTTP_FLAG_SECURE | WINHTTP_FLAG_ESCAPE_DISABLE,
            ))?;
            let flags = WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
            WinHttpSetOption(Some(req.0), WINHTTP_OPTION_DISABLE_FEATURE, Some(&flags.to_ne_bytes()))
                .map_err(|_| Error::Connect)?;
            let len = r.prefix.len() as u64 + r.span.map_or(0, |s| s.1) + r.suffix.len() as u64;
            let mut headers = r.headers.join("\r\n");
            if !headers.is_empty() {
                headers.push_str("\r\n")
            }
            if len > u32::MAX as u64 {
                headers.push_str(&format!("Content-Length: {len}\r\n"))
            }
            let wide: Vec<_> = headers.encode_utf16().collect();
            ctx.check()?;
            WinHttpSendRequest(
                req.0,
                (!wide.is_empty()).then_some(wide.as_slice()),
                None,
                0,
                len.try_into().unwrap_or(WINHTTP_IGNORE_REQUEST_TOTAL_LENGTH),
                0,
            )
            .map_err(|_| {
                if len == 0 && !r.repeatable {
                    Error::Unknown
                } else {
                    Error::Connect
                }
            })?;
            r.stream(ctx, |mut bytes| {
                while !bytes.is_empty() {
                    let mut n = 0;
                    WinHttpWriteData(req.0, Some(bytes.as_ptr().cast()), bytes.len() as u32, &mut n)
                        .map_err(|_| Error::Unknown)?;
                    if n == 0 {
                        return Err(Error::Unknown);
                    }
                    bytes = &bytes[n as usize..];
                }
                Ok(())
            })?;
            WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|_| Error::Unknown)?;
            let status = query_header_string(req.0, WINHTTP_QUERY_STATUS_CODE)
                .and_then(|s| s.parse().ok())
                .ok_or(Error::Unknown)?;
            let mut response = Response {
                status,
                etag: query_header_string(req.0, WINHTTP_QUERY_ETAG),
                retry: query_header_string(req.0, WINHTTP_QUERY_RETRY_AFTER).and_then(|s| retry_seconds(&s)),
                length: query_header_string(req.0, WINHTTP_QUERY_CONTENT_LENGTH).and_then(|s| s.parse().ok()),
                body: vec![],
            };
            if status < 300 && r.verb != "HEAD" && !r.headers.iter().any(|s| s.starts_with("Range:")) {
                let mut buf = [0u8; 8192];
                loop {
                    let mut n = 0;
                    WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n)
                        .map_err(|_| Error::Unknown)?;
                    if n == 0 {
                        break;
                    }
                    if response.body.len() + n as usize > 1024 * 1024 {
                        return Err(Error::Unknown);
                    }
                    response.body.extend_from_slice(&buf[..n as usize]);
                }
            }
            Ok(response)
        }
    }
}
