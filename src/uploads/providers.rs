use super::*;
use serde_json::{Value, json};

const VIDEO: &str = "video/mp4";
const BINARY: &str = "application/octet-stream";
const OK: &str = "https://www.okfile.com/api/upload";

fn encoded(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}
fn post(url: &str) -> Request {
    Request::new("POST", url)
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .ok_or(Error::Unknown)
}
fn optional(v: &Value, key: &str) -> Option<String> {
    field(v, key).ok().map(str::to_owned)
}
fn number(v: &Value, key: &str) -> Result<u64> {
    v[key].as_u64().filter(|n| *n != 0).ok_or(Error::Unknown)
}
fn part_size(v: &Value, key: &str, total: u64) -> Result<u64> {
    number(v, key)
        .ok()
        .filter(|&n| total.div_ceil(n) <= 10000)
        .ok_or(Error::Invalid("Unsupported multipart layout"))
}
fn check_success(v: &Value) -> Result<()> {
    if v["success"] == false || v["ok"] == false || (!v["error"].is_null() && v["error"] != false) {
        return Err(Error::Invalid("Provider rejected the upload"));
    }
    Ok(())
}

// A preparation can reserve an ID, but the host has received no video bytes.
// A malformed preparation must not strand Auto on a changed website API.
fn prepare(ctx: &mut Context, r: Request) -> Result<Value> {
    match ctx.send(r).and_then(|r| r.json()) {
        Err(Error::Unknown) => Err(Error::Invalid("Upload preparation unavailable")),
        result => result,
    }
}

impl Provider {
    pub(super) fn upload(self, ctx: &mut Context) -> Result<UploadResult> {
        let c = ctx.clip.ok_or(Error::Local)?;
        let form = |url: &str| post(url).form(c, "file", &[]);
        let (data, key) = match self {
            Savedly => (savedly(ctx, c)?, "url"),
            Scuttled => (
                ctx.send(
                    post("https://scuttled.net/paste/")
                        .header("Accept", "application/json")
                        .form(c, "file", &[("token", "1")])?,
                )?
                .json()?,
                "url",
            ),
            OkFile => (okfile(ctx, c)?, "playUrl"),
            Catbox => {
                let r = ctx.send(post("https://catbox.moe/user/api.php").form(
                    c,
                    "fileToUpload",
                    &[("reqtype", "fileupload")],
                )?)?;
                let link = r.text()?;
                if link.starts_with("The file") || link.starts_with("Error") {
                    return Err(Error::Invalid("Catbox rejected the upload"));
                }
                (json!({"url":link}), "url")
            }
            Gofile => {
                let mut req = form("https://upload.gofile.io/uploadfile")?;
                if !ctx.archive.guest.is_empty() {
                    req = req.header("Authorization", &format!("Bearer {}", ctx.archive.guest))
                }
                let mut v = ctx.send(req)?.json()?;
                match v["status"].as_str() {
                    Some("ok") => {}
                    Some("error-limits") => return Err(Error::Limited(DAY)),
                    Some("error-rateLimit") => return Err(Error::Limited(60)),
                    Some(s) if s.starts_with("error-") => return Err(Error::Invalid("Gofile rejected the upload")),
                    _ => return Err(Error::Unknown),
                }
                if let Ok(token) = field(&v["data"], "guestToken").or_else(|_| field(&v, "guestToken")) {
                    ctx.archive.guest = token.to_owned()
                } else if ctx.archive.guest.is_empty() {
                    // A successful guest upload without a token cannot safely be repeated.
                    ctx.archive.gofile_items = 10_000;
                }
                (v["data"].take(), "downloadPage")
            }
            Filebin => {
                let bin = store::random_id()?;
                let link = format!("https://filebin.net/{bin}");
                let v = ctx
                    .send(
                        post(&format!("{link}/{}", encoded(&c.name)))
                            .header("Accept", "application/json")
                            .raw(0, c.size, VIDEO),
                    )?
                    .json()?;
                if v["bin"]["id"] != bin || v["file"]["bytes"] != c.size {
                    return Err(Error::Unknown);
                }
                let expiry = v["bin"].get("expired_at").unwrap_or(&v["bin"]["expired"]);
                (json!({"url":link,"id":bin,"expires":expiry}), "url")
            }
            Tmpfiles => {
                let mut v = ctx
                    .send(post("https://tmpfiles.org/api/v1/upload").form(c, "file", &[("expire", "172800")])?)?
                    .json()?;
                if v["status"] != "success" {
                    return Err(Error::Unknown);
                }
                (v["data"].take(), "url")
            }
            PixelVault => {
                let mut v = ctx
                    .send(
                        post("https://api.pixelvault.dev/v1/playground/video")
                            .header("X-PixelVault-Filename", &c.name)
                            .raw(0, c.size, VIDEO),
                    )?
                    .json()?;
                check_success(&v)?;
                (v["data"].take(), "url")
            }
            Custom => return s3::upload(ctx, c),
        };
        check_success(&data)?;
        if data["size"].as_u64().is_some_and(|n| n != c.size) {
            return Err(Error::Unknown);
        }
        let link = field(&data, key)?;
        let mut result = UploadResult::new(self, c, self.share_link(link)?);
        result.id = optional(&data, "id").or_else(|| optional(&data, "slug"));
        result.delete_token = optional(&data, "deleteToken")
            .or_else(|| optional(&data, "token"))
            .or_else(|| optional(&data, "delete_url"));
        for k in ["expires", "expires_at", "expiresAt"] {
            if let Some(n) = data[k].as_u64() {
                result.expires = Some(if n > 10_000_000_000 { n / 1000 } else { n });
                break;
            }
            if let Some(s) = optional(&data, k) {
                if s.len() <= 40 && s.chars().all(|a| a.is_ascii_digit() || "-:+. TZ".contains(a)) {
                    result.expiry_text = Some(s)
                }
                break;
            }
        }
        Ok(result)
    }

    // No redirects, query credentials, private transfer hosts or signed playback URLs.
    fn share_link(self, s: &str) -> Result<String> {
        let u = http::https(s).map_err(|_| Error::Unknown)?;
        let host = u.host_str().unwrap_or_default();
        let path = u.path();
        let good = match self {
            Savedly => host == "savedly.net" && path.starts_with("/f/"),
            Scuttled => host == "scuttled.net" && path.starts_with("/paste/"),
            OkFile => matches!(host, "ok26.org" | "www.okfile.com" | "okfile.com") && path.starts_with("/i/"),
            Catbox => host == "files.catbox.moe" && path.ends_with(".mp4"),
            Gofile => host == "gofile.io" && path.starts_with("/d/"),
            Filebin => host == "filebin.net",
            Tmpfiles => host == "tmpfiles.org",
            PixelVault => host == "img.pixelvault.dev" && path.starts_with("/playground/") && path.ends_with(".mp4"),
            Custom => false,
        };
        if !good || u.port().is_some() || u.query().is_some() || path.ends_with('/') || path.contains("/api/") {
            return Err(Error::Unknown);
        }
        Ok(u.into())
    }
}

fn savedly(ctx: &mut Context, c: &Clip) -> Result<Value> {
    let base = "https://savedly.net/api/upload";
    if c.size <= 90 * MB {
        return ctx
            .send(post(base).header("X-Filename", &encoded(&c.name)).raw(0, c.size, VIDEO))?
            .json();
    }
    // Website protocol, not part of the published API. Validate the negotiated layout.
    let init = prepare(
        ctx,
        post(&format!("{base}/init")).json(json!({"name":c.name,"size":c.size,"type":VIDEO})),
    )?;
    check_success(&init)?;
    let changed = || Error::Invalid("SAVEDLY multipart protocol changed");
    let (id, upload) = (
        field(&init, "id").map_err(|_| changed())?,
        field(&init, "uploadId").map_err(|_| changed())?,
    );
    let size = part_size(&init, "partSize", c.size)?;
    let count = c.size.div_ceil(size);
    if number(&init, "parts") != Ok(count) {
        return Err(changed());
    }
    let mut parts = Vec::new();
    for n in 1..=count {
        let url = format!("{base}/part?id={}&uploadId={}&n={n}", encoded(id), encoded(upload));
        let start = (n - 1) * size;
        let v = ctx
            .send(
                Request::new("PUT", &url)
                    .raw(start, size.min(c.size - start), BINARY)
                    .part(),
            )?
            .json()?;
        if v["partNumber"] != n {
            return Err(Error::Unknown);
        }
        parts.push(json!({"partNumber":n,"etag":field(&v,"etag")?}));
    }
    ctx.send(post(&format!("{base}/complete")).json(json!({"id":id,"uploadId":upload,"parts":parts})))?
        .json()
}

fn okfile(ctx: &mut Context, c: &Clip) -> Result<Value> {
    let cfg = ctx
        .send(Request::new("GET", &format!("{OK}/config")))?
        .json()
        .map_err(|_| Error::Invalid("OkFile config unavailable"))?;
    check_success(&cfg)?;
    if c.size > number(&cfg, "maxSize").map_err(|_| Error::Invalid("Missing OkFile size limit"))? {
        return Err(Error::Rejected(413));
    }
    if c.size <= cfg["quickUploadMaxSize"].as_u64().unwrap_or(0) {
        return ctx.send(post(&format!("{OK}/quick")).form(c, "file", &[])?)?.json();
    }
    let prepared = prepare(
        ctx,
        post(&format!("{OK}/prepare")).json(json!({"filename":c.name,"size":c.size,"contentType":VIDEO})),
    )?;
    check_success(&prepared)?;
    let id = field(&prepared, "id")?;
    let mut body = json!({"id":id});
    let put = |ctx: &mut Context, v: &Value, start, len, mime| -> Result<String> {
        let url = field(v, "uploadUrl")?;
        let u = http::https(url)?;
        if !u
            .host_str()
            .is_some_and(|h| h == "www.okfile.com" || h.ends_with(".r2.cloudflarestorage.com"))
        {
            return Err(Error::Invalid("Unrecognized OkFile upload host"));
        }
        let response = ctx.send(Request::new("PUT", url).raw(start, len, mime).part())?;
        let tag = response.etag.ok_or(Error::Unknown)?;
        let tag = tag.trim_start_matches("W/").trim_matches('"');
        if tag.is_empty() {
            return Err(Error::Unknown);
        }
        Ok(tag.into())
    };
    match prepared["mode"].as_str() {
        Some("single") => body["etag"] = json!(put(ctx, &prepared, 0, c.size, VIDEO)?),
        Some("multipart") => {
            let size = part_size(&prepared, "partSize", c.size)?;
            let list = prepared["parts"].as_array().ok_or(Error::Unknown)?;
            if list.len() as u64 != c.size.div_ceil(size) {
                return Err(Error::Unknown);
            }
            let mut parts = vec![];
            for (i, part) in list.iter().enumerate() {
                if part["partNumber"] != i + 1 {
                    return Err(Error::Unknown);
                }
                let offset = i as u64 * size;
                let tag = put(ctx, part, offset, size.min(c.size - offset), BINARY)?;
                parts.push(json!({"partNumber":i+1,"etag":tag}));
            }
            body["parts"] = Value::Array(parts);
        }
        _ => return Err(Error::Invalid("Unsupported OkFile upload mode")),
    }
    let result = ctx
        .send(post(&format!("{OK}/complete")).json(body))
        .and_then(|r| r.json());
    let mut v = match result {
        Ok(v) => v,
        Err(Error::Unknown) => {
            let status = ctx
                .send(Request::new("GET", &format!("{OK}/status/{}", encoded(id))))
                .and_then(|r| r.json())
                .map_err(|_| Error::Unknown)?;
            if status["completed"] != true && status["status"] != "completed" {
                return Err(Error::Unknown);
            }
            status
        }
        Err(e) => return Err(e),
    };
    if v["success"] != true || v["missingParts"].as_array().is_some_and(|a| !a.is_empty()) {
        return Err(Error::Unknown);
    }
    if v["playUrl"].is_null() {
        v["playUrl"] = prepared["playUrl"].clone()
    }
    v["id"] = json!(id);
    Ok(v)
}
