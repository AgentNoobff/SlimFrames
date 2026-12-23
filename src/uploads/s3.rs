//! rusty-s3 handles SigV4, XML and URL construction. WinHTTP streams the parts.
use super::*;
use rusty_s3::{Bucket, Credentials, UrlStyle, actions::*};
const TTL: Duration = Duration::from_secs(3600);
const PART: u64 = 32 * 1024 * 1024;

fn client(s: &Settings) -> Result<(Bucket, Credentials)> {
    let endpoint = http::https(&s.endpoint)?;
    let valid = |v: &str| {
        !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)) && v != "." && v != ".."
    };
    if endpoint.query().is_some()
        || !valid(&s.bucket)
        || !valid(&s.region)
        || s.bucket.len() > 63
        || s.prefix.len() > 950
        || s.prefix.split('/').any(|seg| matches!(seg, "." | ".."))
        || s.prefix.contains('\\')
    {
        return Err(Error::Invalid("Check endpoint, bucket, region and prefix"));
    }
    let style = if s.path_style {
        UrlStyle::Path
    } else {
        UrlStyle::VirtualHost
    };
    let bucket = Bucket::new(endpoint, style, s.bucket.clone(), s.region.clone())
        .map_err(|_| Error::Invalid("Invalid bucket or URL style"))?;
    Ok((bucket, Credentials::new(s.access.reveal()?, s.secret.reveal()?)))
}
pub(super) fn test(ctx: &mut Context) -> Result<()> {
    let (bucket, keys) = client(ctx.settings)?;
    let url = bucket.head_bucket(Some(&keys)).sign(TTL);
    ctx.send(Request::new("HEAD", url.as_str()))?;
    Ok(())
}

fn multipart(ctx: &mut Context, c: &Clip, b: &Bucket, keys: &Credentials, key: &str) -> Result<()> {
    let cred = Some(keys);
    let url = CreateMultipartUpload::new(b, cred, key).sign(TTL);
    let r = ctx.send(Request::new("POST", url.as_str()).header("Content-Type", "video/mp4"))?;
    let session = CreateMultipartUpload::parse_response(r.text()?).map_err(|_| Error::Unknown)?;
    let id = session.upload_id();
    let result = (|| {
        let mut tags = vec![];
        let size = PART.max(c.size.div_ceil(10000));
        for i in 0..c.size.div_ceil(size) {
            let url = UploadPart::new(b, cred, key, (i + 1) as u16, id).sign(TTL);
            let start = i * size;
            let resp = ctx.send(
                Request::new("PUT", url.as_str())
                    .raw(start, size.min(c.size - start), "application/octet-stream")
                    .part(),
            )?;
            tags.push(resp.etag.ok_or(Error::Unknown)?);
        }
        let complete = CompleteMultipartUpload::new(b, cred, key, id, tags.iter().map(String::as_str));
        let url = complete.sign(TTL);
        let r = ctx.send(Request::new("POST", url.as_str()).bytes(complete.body().into_bytes(), "application/xml"))?;
        CompleteMultipartUploadResponse::parse(r.text()?).map_err(|_| Error::Unknown)?;
        Ok(())
    })();
    if result.is_err() {
        // Abort is scoped to this unfinished multipart session, never to an object.
        let url = AbortMultipartUpload::new(b, cred, key, id).sign(TTL);
        let cleanup = Context {
            cancelled: &AtomicBool::new(false),
            archive: ctx.archive,
            ..*ctx
        };
        let _ = ctx.transport.send(&Request::new("DELETE", url.as_str()), &cleanup);
    }
    result
}

pub(super) fn upload(ctx: &mut Context, c: &Clip) -> Result<UploadResult> {
    let s = ctx.settings;
    let (b, keys) = client(s)?;
    let prefix = s.prefix.trim_matches('/');
    let mut key = String::new();
    if !prefix.is_empty() {
        key.push_str(prefix);
        key.push('/')
    }
    key.push_str(&store::random_id()?);
    key.push_str(".mp4");
    let public = if s.presign {
        None
    } else {
        let mut base = http::https(&s.delivery)
            .map_err(|_| Error::Invalid("Enter a public delivery URL or enable signed links"))?;
        if base.query().is_some() {
            return Err(Error::Invalid("Remove query parameters from delivery URL"));
        }
        base.path_segments_mut()
            .map_err(|_| Error::Invalid("Invalid delivery URL"))?
            .pop_if_empty()
            .extend(key.split('/'));
        Some(base)
    };
    let result = if c.size > PART {
        multipart(ctx, c, &b, &keys, &key)
    } else {
        let url = b.put_object(Some(&keys), &key).sign(TTL);
        ctx.send(Request::new("PUT", url.as_str()).raw(0, c.size, "video/mp4"))
            .map(|_| ())
    };
    if result == Err(Error::Unknown) {
        // A lost completion can be resolved without creating another object.
        let head = b.head_object(Some(&keys), &key).sign(TTL);
        if ctx
            .send(Request::new("HEAD", head.as_str()))
            .ok()
            .and_then(|r| r.length)
            != Some(c.size)
        {
            return Err(Error::Unknown);
        }
    } else {
        result?
    }
    let link = public.unwrap_or_else(|| b.get_object(Some(&keys), &key).sign(Duration::from_secs(DAY)));
    // Exercise the same GET a recipient will use. Never buffer the video response.
    let probe = ctx.send(Request::new("GET", link.as_str()).header("Range", "bytes=0-0"));
    match probe {
        Ok(r) if (r.status == 206 && r.length == Some(1)) || (r.status == 200 && r.length == Some(c.size)) => {}
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        _ => {
            return Err(Error::Invalid(
                "Object stored but link inaccessible. Check delivery URL and read access.",
            ));
        }
    }
    let mut done = UploadResult::new(Custom, c, link.into());
    done.id = Some(key);
    if s.presign {
        done.expires = Some(done.uploaded + DAY);
        done.expiry_text = Some("Signed GET · 24 hours".into())
    }
    Ok(done)
}
