//! Minimal HTTPS client over Windows WinHTTP and SHA-256 hashing over CNG BCrypt.

use std::ffi::c_void;

use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WINHTTP_QUERY_FLAG_NUMBER,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_OBJECT_LENGTH,
    BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider,
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptGetProperty, BCryptHashData,
    BCryptOpenAlgorithmProvider,
};
use windows::core::{HSTRING, PCWSTR, w};

pub struct HttpResponse {
    pub status: u32,
    pub location: Option<String>,
    pub body: Vec<u8>,
}

pub(crate) struct InternetHandle(pub(crate) *mut c_void);

impl Drop for InternetHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Parses an HTTPS URL into `(host, port, path_and_query)`.
pub fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("unsupported URL scheme in {url}"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(format!("missing host in {url}"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.contains(']') => {
            let port = p.parse::<u16>().map_err(|_| format!("invalid port in {url}"))?;
            (h.to_owned(), port)
        }
        _ => (authority.to_owned(), 443),
    };
    Ok((host, port, path.to_owned()))
}

pub fn head_no_redirect(url: &str, timeout_ms: i32) -> Result<HttpResponse, String> {
    request("HEAD", url, &[], false, 0, timeout_ms)
}

pub fn get_bytes(url: &str, headers: &[&str], max_bytes: usize, timeout_ms: i32) -> Result<HttpResponse, String> {
    request("GET", url, headers, true, max_bytes, timeout_ms)
}

fn request(
    verb: &str,
    url: &str,
    headers: &[&str],
    follow_redirects: bool,
    max_bytes: usize,
    timeout_ms: i32,
) -> Result<HttpResponse, String> {
    if cfg!(test) {
        return Err("network disabled in unit tests".into());
    }
    let (host, port, path) = parse_https_url(url)?;
    let agent = HSTRING::from(format!("SlimFrames/{}", env!("CARGO_PKG_VERSION")));

    let session_ptr = unsafe {
        let mut h = WinHttpOpen(
            &agent,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h.is_null() {
            h = WinHttpOpen(
                &agent,
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
        }
        h
    };
    if session_ptr.is_null() {
        return Err(format!("WinHttpOpen failed ({})", std::io::Error::last_os_error()));
    }
    let session = InternetHandle(session_ptr);
    unsafe {
        let _ = WinHttpSetTimeouts(session.0, 5_000, 10_000, 15_000, timeout_ms);
    }

    let host_w = HSTRING::from(host.as_str());
    let conn_ptr = unsafe { WinHttpConnect(session.0, &host_w, port, 0) };
    if conn_ptr.is_null() {
        return Err(format!("WinHttpConnect failed ({})", std::io::Error::last_os_error()));
    }
    let conn = InternetHandle(conn_ptr);

    let verb_w = HSTRING::from(verb);
    let path_w = HSTRING::from(path.as_str());
    let req_ptr = unsafe {
        WinHttpOpenRequest(
            conn.0,
            &verb_w,
            &path_w,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if req_ptr.is_null() {
        return Err(format!("WinHttpOpenRequest failed ({})", std::io::Error::last_os_error()));
    }
    let req = InternetHandle(req_ptr);

    if !follow_redirects {
        let flag = WINHTTP_DISABLE_REDIRECTS.to_ne_bytes();
        unsafe {
            WinHttpSetOption(Some(req.0), WINHTTP_OPTION_DISABLE_FEATURE, Some(&flag))
                .map_err(|e| format!("WinHttpSetOption failed: {e}"))?;
        }
    }

    let header_block: Vec<u16> = if headers.is_empty() {
        Vec::new()
    } else {
        let joined = format!("{}\r\n", headers.join("\r\n"));
        joined.encode_utf16().collect()
    };
    let header_slice = (!header_block.is_empty()).then_some(header_block.as_slice());

    unsafe {
        WinHttpSendRequest(req.0, header_slice, None, 0, 0, 0)
            .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;
    }

    let mut status = 0u32;
    let mut status_len = size_of::<u32>() as u32;
    let mut idx = 0u32;
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut status_len,
            &mut idx,
        )
        .map_err(|e| format!("WinHttpQueryHeaders status failed: {e}"))?;
    }

    let location = query_header_string(req.0, WINHTTP_QUERY_LOCATION);

    let mut body = Vec::new();
    if max_bytes > 0 && verb != "HEAD" {
        loop {
            let mut avail = 0u32;
            unsafe {
                WinHttpQueryDataAvailable(req.0, &mut avail)
                    .map_err(|e| format!("WinHttpQueryDataAvailable failed: {e}"))?;
            }
            if avail == 0 {
                break;
            }
            let chunk_len = avail as usize;
            if body.len().saturating_add(chunk_len) > max_bytes {
                return Err(format!("response exceeded limit of {max_bytes} bytes"));
            }
            let start = body.len();
            body.resize(start + chunk_len, 0);
            let mut read = 0u32;
            unsafe {
                WinHttpReadData(req.0, body[start..].as_mut_ptr().cast(), avail, &mut read)
                    .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
            }
            body.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }
    }

    Ok(HttpResponse { status, location, body })
}

pub(crate) fn query_header_string(req: *mut c_void, level: u32) -> Option<String> {
    let mut bytes = 0u32;
    let mut idx = 0u32;
    let _ = unsafe { WinHttpQueryHeaders(req, level, PCWSTR::null(), None, &mut bytes, &mut idx) };
    if bytes < 2 || bytes > 16 * 1024 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize) / 2 + 1];
    let mut out_bytes = (buf.len() * 2) as u32;
    idx = 0;
    unsafe {
        WinHttpQueryHeaders(
            req,
            level,
            PCWSTR::null(),
            Some(buf.as_mut_ptr().cast()),
            &mut out_bytes,
            &mut idx,
        )
        .ok()?;
    }
    let units = (out_bytes as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..units]);
    let trimmed = s.trim_end_matches('\0').trim().to_owned();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Computes lowercase hex SHA-256 digest of `data` using Windows CNG BCrypt.
pub fn sha256_hex(data: &[u8]) -> Result<String, String> {
    struct AlgGuard(BCRYPT_ALG_HANDLE);
    impl Drop for AlgGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
    struct HashGuard(BCRYPT_HASH_HANDLE);
    impl Drop for HashGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = BCryptDestroyHash(self.0);
            }
        }
    }

    let mut alg = BCRYPT_ALG_HANDLE::default();
    let st = unsafe {
        BCryptOpenAlgorithmProvider(
            &mut alg,
            BCRYPT_SHA256_ALGORITHM,
            PCWSTR::null(),
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
    };
    if st.is_err() {
        return Err(format!("BCryptOpenAlgorithmProvider failed: {:?}", st));
    }
    let _alg = AlgGuard(alg);

    let mut obj_len = 0u32;
    let mut cb_res = 0u32;
    let obj_slice = unsafe { std::slice::from_raw_parts_mut((&raw mut obj_len).cast::<u8>(), size_of::<u32>()) };
    let st = unsafe {
        BCryptGetProperty(
            BCRYPT_HANDLE(alg.0),
            BCRYPT_OBJECT_LENGTH,
            Some(obj_slice),
            &mut cb_res,
            0,
        )
    };
    if st.is_err() {
        return Err(format!("BCryptGetProperty failed: {:?}", st));
    }

    let mut hash_obj = vec![0u8; obj_len as usize];
    let mut hash = BCRYPT_HASH_HANDLE::default();
    let st = unsafe { BCryptCreateHash(alg, &mut hash, Some(&mut hash_obj), None, 0) };
    if st.is_err() {
        return Err(format!("BCryptCreateHash failed: {:?}", st));
    }
    let _hash = HashGuard(hash);

    if !data.is_empty() {
        let st = unsafe { BCryptHashData(hash, data, 0) };
        if st.is_err() {
            return Err(format!("BCryptHashData failed: {:?}", st));
        }
    }

    let mut digest = [0u8; 32];
    let st = unsafe { BCryptFinishHash(hash, &mut digest, 0) };
    if st.is_err() {
        return Err(format!("BCryptFinishHash failed: {:?}", st));
    }

    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    let _ = w!("");
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_url_parses_host_port_and_path() {
        assert_eq!(
            parse_https_url("https://github.com/AgentNoobff/SlimFrames/releases/latest").unwrap(),
            ("github.com".into(), 443, "/AgentNoobff/SlimFrames/releases/latest".into())
        );
        assert_eq!(
            parse_https_url("https://api.github.com:8443/repos/a/b").unwrap(),
            ("api.github.com".into(), 8443, "/repos/a/b".into())
        );
        assert!(parse_https_url("http://github.com/a").is_err());
    }

    #[test]
    fn bcrypt_sha256_matches_standard_vectors() {
        assert_eq!(
            sha256_hex(b"").unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
