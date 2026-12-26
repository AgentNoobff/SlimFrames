use super::*;
use serde_json::{Value, json};
use std::{cell::RefCell, fs, io::Write};

struct Mock {
    replies: RefCell<VecDeque<Result<Response>>>,
    requests: RefCell<Vec<Request>>,
}
fn response(v: Value) -> Result<Response> {
    Ok(Response {
        status: 200,
        body: v.to_string().into_bytes(),
        ..Default::default()
    })
}
fn status(n: u32) -> Result<Response> {
    Ok(Response {
        status: n,
        ..Default::default()
    })
}
fn tag(s: &str) -> Result<Response> {
    Ok(Response {
        status: 200,
        etag: Some(s.into()),
        ..Default::default()
    })
}
impl Mock {
    fn new(replies: impl IntoIterator<Item = Result<Response>>) -> Self {
        Self {
            replies: RefCell::new(replies.into_iter().collect()),
            requests: Default::default(),
        }
    }
}
impl Transport for Mock {
    fn send(&self, r: &Request, _: &Context) -> Result<Response> {
        self.requests.borrow_mut().push(Request {
            verb: r.verb,
            url: r.url.clone(),
            headers: r.headers.clone(),
            prefix: r.prefix.clone(),
            span: r.span,
            suffix: r.suffix.clone(),
            repeatable: r.repeatable,
        });
        self.replies.borrow_mut().pop_front().expect("unexpected network call")
    }
}
fn clip(size: u64) -> Clip {
    // Synthetic moov/mvhd with a one-second duration. HTTP mocks only inspect ranges.
    let path = std::env::temp_dir().join(format!("{}.mp4", store::random_id().unwrap()));
    let mut file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let mut data = [0u8; 48];
    data[..16].copy_from_slice(b"\0\0\x00\x30moov\0\0\x00\x28mvhd");
    data[31] = 1;
    data[35] = 1;
    file.write_all(&data).unwrap();
    fs::remove_file(path).unwrap();
    Clip {
        size,
        name: "Replay 1.mp4".into(),
        file,
    }
}
fn run(mock: &Mock, c: &Clip, s: &Settings, a: &mut Archive) -> Result<UploadResult> {
    let mut ctx = Context {
        provider: Savedly,
        clip: Some(c),
        settings: s,
        archive: a,
        transport: mock,
        cancelled: &AtomicBool::new(false),
        progress: &|_| {},
    };
    dispatch(&mut ctx, Provider::upload)
}
#[test]
fn priority_size_format_and_quotas() {
    let mut c = clip(100 * MB + 1);
    let mut a = Archive::default();
    assert_eq!(
        Selection::Auto.providers(),
        &[Savedly, Scuttled, OkFile, Catbox, Gofile, Filebin, Tmpfiles, PixelVault]
    );
    let eligible = |c: &Clip, a: &Archive| AUTO.into_iter().filter(|p| p.eligible(c, a, 1000)).collect::<Vec<_>>();
    assert_eq!(eligible(&c, &a), [Savedly, OkFile, Catbox, Gofile, Filebin]);
    c.size = (1 << 30) + 1;
    assert_eq!(eligible(&c, &a), [Savedly, Gofile, Filebin]);
    c.size = 20 * MB;
    a.record(Scuttled, 181 * MB, 1000);
    for _ in 0..3 {
        a.record(PixelVault, MB, 1000)
    }
    for _ in 0..500 {
        a.record(Savedly, MB, 1000)
    }
    a.gofile_items = 10000;
    assert_eq!(eligible(&c, &a), [OkFile, Catbox, Filebin, Tmpfiles]);
    assert!(Savedly.eligible(&c, &a, 4600));
    c.name = "bad.mkv".into();
    assert!(eligible(&c, &a).is_empty())
}
#[test]
fn definitive_rejection_falls_back_and_stops() {
    let c = clip(48);
    let m = Mock::new([
        status(413),
        response(json!({"url":"https://scuttled.net/paste/p-example","size":48,"token":"delete"})),
    ]);
    let result = run(&m, &c, &Settings::default(), &mut Archive::default()).unwrap();
    assert_eq!(result.provider, Scuttled);
    assert_eq!(result.delete_token.as_deref(), Some("delete"));
    let req = m.requests.borrow();
    assert_eq!(req.len(), 2);
    assert!(req[0].headers.contains(&"X-Filename: Replay%201.mp4".into()));
    assert!(String::from_utf8_lossy(&req[1].prefix).contains("name=\"token\"\r\n\r\n1"));
}
#[test]
fn cooldown_respects_retry_after_and_survives_next_job() {
    let c = clip(48);
    let mut a = Archive::default();
    let ok = || response(json!({"url":"https://scuttled.net/paste/p-test"}));
    let m = Mock::new([
        Ok(Response {
            status: 429,
            retry: Some(360),
            ..Default::default()
        }),
        ok(),
        ok(),
    ]);
    for _ in 0..2 {
        assert_eq!(run(&m, &c, &Settings::default(), &mut a).unwrap().provider, Scuttled)
    }
    assert_eq!(m.requests.borrow().len(), 3);
    assert!(a.cooldown[&Savedly] >= now() + 359);
    assert_eq!(http::retry_seconds("123"), Some(123));
    assert!(http::retry_seconds("Sun, 06 Nov 2095 08:49:37 GMT").is_some())
}
#[test]
fn ambiguous_publication_never_retries_or_switches() {
    for reply in [
        Err(Error::Unknown),
        status(503),
        response(json!({"url":"https://savedly.net/f/a?secret=123"})),
        response(json!({"url":"https://savedly.net@elsewhere.com/f/a"})),
        response(json!({"url":"https://savedly.net/f/a","size":999})),
    ] {
        let mock = Mock::new([reply]);
        assert!(matches!(
            run(&mock, &clip(48), &Settings::default(), &mut Archive::default()),
            Err(Error::Unknown)
        ));
        assert_eq!(mock.requests.borrow().len(), 1)
    }
}
#[test]
fn savedly_negotiates_offsets_and_confirms_completion() {
    let c = clip(91 * MB);
    let m = Mock::new([
        response(json!({"id":"abc","uploadId":"a+b/","parts":2,"partSize":60*MB})),
        response(json!({"partNumber":1,"etag":"one"})),
        response(json!({"partNumber":2,"etag":"two"})),
        response(json!({"id":"abc","url":"https://savedly.net/f/abc","deleteToken":"private","size":c.size})),
    ]);
    let r = run(&m, &c, &Settings::default(), &mut Archive::default()).unwrap();
    assert_eq!(r.link, "https://savedly.net/f/abc");
    assert_eq!(r.delete_token.as_deref(), Some("private"));
    let req = m.requests.borrow();
    assert!(req[1].url.ends_with("uploadId=a%2Bb%2F&n=1"));
    assert_eq!(req[1].span, Some((0, 60 * MB)));
    assert_eq!(req[2].span, Some((60 * MB, 31 * MB)));
    let body: Value = serde_json::from_slice(&req[3].prefix).unwrap();
    assert_eq!(
        body["parts"],
        json!([{"partNumber":1,"etag":"one"},{"partNumber":2,"etag":"two"}])
    )
}
#[test]
fn okfile_uses_player_and_resolves_lost_completion() {
    let c = clip(91 * MB);
    let mut a = Archive::default();
    a.cooldown.insert(Savedly, now() + 600);
    let m = Mock::new([
        response(json!({"maxSize":1<<30,"quickUploadMaxSize":100})),
        response(
            json!({"id":"a","mode":"multipart","playUrl":"https://ok26.org/i/a","downloadUrl":"https://ok26.org/d/a",
            "partSize":50*MB,"parts":[{"partNumber":1,"uploadUrl":"https://a.r2.cloudflarestorage.com/private1"},{"partNumber":2,"uploadUrl":"https://a.r2.cloudflarestorage.com/private2"}]}),
        ),
        tag("\"aa\""),
        tag("\"bb\""),
        Err(Error::Unknown),
        response(json!({"success":true,"completed":true})),
    ]);
    let done = run(&m, &c, &Settings::default(), &mut a).unwrap();
    assert_eq!(done.link, "https://ok26.org/i/a");
    let req = m.requests.borrow();
    assert!(req[5].url.ends_with("/status/a"));
    assert_eq!(
        serde_json::from_slice::<Value>(&req[4].prefix).unwrap()["parts"][1]["etag"],
        "bb"
    )
}
#[test]
fn secrets_are_protected_and_current_providers_round_trip() {
    let mut config = crate::config::Config::default();
    assert!(!config.uploads.replays && !config.uploads.recordings && config.uploads.copy_link);
    config.uploads.replays = true;
    config.uploads.provider = Selection::Custom;
    assert!(config.uploads.access.set("test-access-key"));
    assert!(config.uploads.secret.set("test-secret-key"));
    let encoded = serde_json::to_string(&config).unwrap();
    assert!(!encoded.contains("test-access-key") && !encoded.contains("test-secret-key"));
    let decoded: crate::config::Config = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.uploads, config.uploads);
    assert!(!decoded.session_changed(&crate::config::Config::default()));
    for provider in [Selection::Auto, Selection::Custom] {
        let settings = Settings { provider, replays: true, recordings: true, ..Default::default() };
        let round_trip: Settings = serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
        assert_eq!(round_trip, settings);
    }
}
#[test]
fn retired_providers_require_a_fresh_choice() {
    for old in ["PixelStream", "Vidlify", "NeedsChoice"] {
        for (replays, recordings) in [(true, false), (false, true), (true, true), (false, false)] {
            let legacy = serde_json::json!({
                "provider": old, "replays": replays, "recordings": recordings,
                "copy_link": false, "bucket": "existing", "region": "example"
            });
            let parsed: Settings = serde_json::from_value(legacy).unwrap();
            assert_eq!(parsed.provider, Selection::NeedsChoice);
            assert!(!parsed.replays && !parsed.recordings);
            assert!(!parsed.copy_link);
            assert_eq!(parsed.bucket, "existing");
            assert_eq!(parsed.region, "example");
            let round_trip: Settings = serde_json::from_value(serde_json::to_value(&parsed).unwrap()).unwrap();
            assert_eq!(round_trip, parsed);
            assert!(parsed.provider.providers().is_empty());

            let m = Mock::new([]);
            let mut a = Archive::default();
            // A pending selection cannot dispatch even if a caller bypasses the UI.
            let forced = Settings { replays: true, recordings: true, ..parsed };
            assert!(matches!(run(&m, &clip(48), &forced, &mut a), Err(Error::Invalid(_))));
            assert!(m.requests.borrow().is_empty());
        }
    }
}
#[test]
fn guest_token_reused_and_never_in_link() {
    let mut a = Archive::default();
    for p in [Savedly, Scuttled, OkFile, Catbox] {
        a.cooldown.insert(p, now() + 500);
    }
    let m = Mock::new([
        response(json!({"status":"ok","data":{"guestToken":"guest-secret","downloadPage":"https://gofile.io/d/one"}})),
        response(json!({"status":"ok","data":{"downloadPage":"https://gofile.io/d/two"}})),
    ]);
    for _ in 0..2 {
        assert!(
            !run(&m, &clip(48), &Settings::default(), &mut a)
                .unwrap()
                .link
                .contains("guest-secret")
        )
    }
    assert!(
        m.requests.borrow()[1]
            .headers
            .contains(&"Authorization: Bearer guest-secret".into())
    );
    assert_eq!(a.gofile_items, 2)
}
#[test]
fn cancellation_stops_stream_and_preserves_file() {
    let c = clip(48);
    let cancel = AtomicBool::new(false);
    let m = Mock::new([]);
    let mut a = Archive::default();
    let mut ctx = Context {
        clip: Some(&c),
        provider: Savedly,
        settings: &Settings::default(),
        archive: &mut a,
        transport: &m,
        cancelled: &cancel,
        progress: &|_| {},
    };
    let r = Request::new("POST", "https://example.com")
        .form(&c, "file", &[])
        .unwrap();
    let mut bytes = vec![];
    r.stream(&ctx, |b| {
        bytes.extend_from_slice(b);
        Ok(())
    })
    .unwrap();
    assert_eq!(&bytes[r.prefix.len() + 4..r.prefix.len() + 8], b"moov");
    assert_eq!(
        r.stream(&ctx, |_| {
            cancel.store(true, Ordering::Relaxed);
            Ok(())
        }),
        Err(Error::Cancelled)
    );
    assert!(matches!(dispatch(&mut ctx, Provider::upload), Err(Error::Cancelled)));
    assert_eq!(c.file.metadata().unwrap().len(), 48)
}
#[test]
fn custom_requires_delivery_and_probes_signed_get() {
    let mut s = Settings {
        provider: Selection::Custom,
        endpoint: "https://account.r2.cloudflarestorage.com".into(),
        bucket: "test".into(),
        ..Default::default()
    };
    assert!(s.access.set("example-id") && s.secret.set("test-secret"));
    let m = Mock::new([
        tag("abc"),
        Ok(Response {
            status: 206,
            length: Some(1),
            ..Default::default()
        }),
    ]);
    let mut a = Archive::default();
    assert!(run(&m, &clip(48), &s, &mut a).is_err());
    assert!(m.requests.borrow().is_empty());
    s.presign = true;
    let done = run(&m, &clip(48), &s, &mut a).unwrap();
    let req = m.requests.borrow();
    assert_eq!(req[0].verb, "PUT");
    assert_eq!(req[1].verb, "GET");
    assert_eq!(done.link, req[1].url);
    assert_ne!(done.link, req[0].url);
    assert!(!done.link.contains("test-secret"));
    assert!(done.link.contains("X-Amz-Expires=86400"))
}

#[test]
fn s3_multipart_uses_ordered_tags_and_public_delivery() {
    let mut s = Settings {
        provider: Selection::Custom,
        endpoint: "https://storage.example.com".into(),
        bucket: "clips".into(),
        delivery: "https://cdn.example.com/recordings".into(),
        prefix: "games".into(),
        ..Default::default()
    };
    assert!(s.access.set("example-id") && s.secret.set("test-secret"));
    let xml = |name: &str, fields: &str| {
        let body = format!(r#"<{name} xmlns="http://s3.amazonaws.com/doc/2006-03-01/">{fields}</{name}>"#);
        Ok(Response {
            status: 200,
            body: body.into_bytes(),
            ..Default::default()
        })
    };
    let mock = Mock::new([
        xml("InitiateMultipartUploadResult", "<UploadId>abc</UploadId>"),
        tag("first"),
        tag("second"),
        xml("CompleteMultipartUploadResult", "<ETag>final</ETag>"),
        Ok(Response {
            status: 206,
            length: Some(1),
            ..Default::default()
        }),
    ]);
    let part = 32 * 1024 * 1024;
    let result = run(&mock, &clip(part + 3), &s, &mut Archive::default()).unwrap();
    let requests = mock.requests.borrow();
    assert_eq!(requests[1].span, Some((0, part)));
    assert_eq!(requests[2].span, Some((part, 3)));
    let complete = String::from_utf8_lossy(&requests[3].prefix);
    assert!(complete.find("first").unwrap() < complete.find("second").unwrap());
    assert!(result.link.starts_with("https://cdn.example.com/recordings/games/"));
    assert!(!result.link.contains('?'));
    assert_eq!(result.link, requests[4].url);
}

#[test]
fn shutdown_handoff_is_once_only_and_checks_settings_and_file() {
    let path = std::env::temp_dir().join(format!("{}.mp4", store::random_id().unwrap()));
    fs::write(&path, b"synthetic").unwrap();
    let mut s = Settings {
        recordings: true,
        ..Default::default()
    };
    defer(&s, vec![path.clone()]);
    assert_eq!(take_deferred(&s), [path.clone()]);
    assert!(take_deferred(&s).is_empty());
    defer(&s, vec![path.clone()]);
    s.provider = Selection::Custom;
    assert!(take_deferred(&s).is_empty());
    defer(&s, vec![path.clone()]);
    fs::write(&path, b"changed").unwrap();
    assert!(take_deferred(&s).is_empty());
    fs::remove_file(path).unwrap();
}
