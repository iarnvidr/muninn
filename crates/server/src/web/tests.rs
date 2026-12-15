use super::*;
use http_body_util::BodyExt;
use muninn_core::CoreConfig;
use serde_json::Value;

const ORIGIN: &str = "https://muninn.test";
const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
struct Harness {
    _dir: tempfile::TempDir,
    core: Arc<Core>,
    app: Router,
}
fn harness() -> Harness {
    harness_with_tools(tempfile::tempdir().unwrap(), vec![])
}
fn harness_with_tools(dir: tempfile::TempDir, tools: Vec<std::path::PathBuf>) -> Harness {
    let core = Core::open(CoreConfig {
        data_dir: dir.path().into(),
        spawn_workers: false,
        tool_dirs: Some(tools),
        ..CoreConfig::default()
    })
    .unwrap();
    let app = router(core.clone(), Config::new(ORIGIN, SECRET).unwrap());
    Harness {
        _dir: dir,
        core,
        app,
    }
}
fn request(method: &str, path: &str, cookie: Option<&str>, body: &str) -> Request {
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "muninn.test")
        .header(header::ORIGIN, ORIGIN)
        .header("x-muninn-client", "pwa");
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    if !body.is_empty() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    builder.body(Body::from(body.to_owned())).unwrap()
}
impl Harness {
    async fn send(&self, req: Request) -> Response {
        self.app.clone().oneshot(req).await.unwrap()
    }
    async fn login(&self) -> String {
        let response = self
            .send(request(
                "POST",
                "/api/session",
                None,
                &json!({"token":SECRET}).to_string(),
            ))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            cookie.contains("HttpOnly")
                && cookie.contains("Secure")
                && cookie.contains("SameSite=Strict")
        );
        assert!(!cookie.contains(SECRET));
        assert!(!cookie.contains(&self.core.token()));
        cookie.split(';').next().unwrap().to_string()
    }
}
#[test]
fn configuration_requires_exact_secure_origin_and_a_strong_token() {
    for origin in [
        "http://muninn.test",
        "https://muninn.test/path",
        "https://user@muninn.test",
        "https://muninn.test?x=1",
        "https://muninn.test#token",
        "file:///app/",
    ] {
        assert!(Config::new(origin, SECRET).is_err(), "{origin}");
    }
    for origin in [
        "https://muninn.test",
        "http://localhost:47872",
        "http://127.0.0.1:47872",
        "http://[::1]:47872",
    ] {
        assert!(Config::new(origin, SECRET).is_ok(), "{origin}");
    }
    assert!(Config::new(ORIGIN, "weak").is_err());
}
#[tokio::test]
async fn shell_is_public_and_api_and_media_are_not() {
    let h = harness();
    for path in [
        "/app/",
        "/app/manifest.webmanifest",
        "/app/sw.js",
        "/app/desktop.css",
        "/app/lib.js",
        "/app/comments.js",
        "/app/raven.png",
        "/ui/Cinzel.ttf",
        "/ui/Inter.ttf",
        "/ui/IBMPlexMono.ttf",
        "/app/icon-192.png",
        "/health",
    ] {
        assert_eq!(
            h.send(request("GET", path, None, "")).await.status(),
            StatusCode::OK,
            "{path}"
        );
    }
    for path in [
        "/api/entries",
        "/api/jobs",
        "/api/session",
        "/media/example",
        "/thumb/aaaaaaaaaaa",
    ] {
        assert_eq!(
            h.send(request("GET", path, None, "")).await.status(),
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
    }
    let mut legacy = request("GET", "/api/entries", None, "");
    legacy.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {}", h.core.token()).parse().unwrap(),
    );
    assert_eq!(h.send(legacy).await.status(), StatusCode::UNAUTHORIZED);
}
#[tokio::test]
async fn hls_asset_is_served_as_static_javascript() {
    let h = harness();
    let public = h.send(request("GET", "/app/hls.min.js", None, "")).await;
    assert_eq!(public.status(), StatusCode::OK);
    assert!(public.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("text/javascript"));
    let cookie = h.login().await;
    let response = h
        .send(request("GET", "/app/hls.min.js", Some(&cookie), ""))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("text/javascript"));
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(!response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
}
#[tokio::test]
async fn login_is_revocable_and_tokens_never_appear_in_responses() {
    let h = harness();
    let cookie = h.login().await;
    let response = h
        .send(request("GET", "/api/entries", Some(&cookie), ""))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response
        .headers()
        .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.as_ref(), b"[]");
    assert_eq!(
        h.send(request("DELETE", "/api/session", Some(&cookie), ""))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.send(request("GET", "/api/entries", Some(&cookie), ""))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
}
#[tokio::test]
async fn host_origin_and_csrf_checks_apply_to_login_and_writes() {
    let h = harness();
    let body = json!({"token":SECRET}).to_string();
    let mut req = request("POST", "/api/session", None, &body);
    req.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://evil.test"),
    );
    assert_eq!(h.send(req).await.status(), StatusCode::FORBIDDEN);
    let mut req = request("POST", "/api/session", None, &body);
    req.headers_mut().remove("x-muninn-client");
    assert_eq!(h.send(req).await.status(), StatusCode::FORBIDDEN);
    let mut req = request("GET", "/app/", None, "");
    req.headers_mut()
        .insert(header::HOST, HeaderValue::from_static("evil.test"));
    assert_eq!(h.send(req).await.status(), StatusCode::FORBIDDEN);
    let mut req = request("POST", "/api/session", None, &body);
    req.headers_mut().remove(header::ORIGIN);
    assert_eq!(h.send(req).await.status(), StatusCode::FORBIDDEN);
}
#[tokio::test]
async fn login_attempts_are_bounded() {
    let h = harness();
    for _ in 0..MAX_LOGIN_ATTEMPTS {
        assert_eq!(
            h.send(request(
                "POST",
                "/api/session",
                None,
                r#"{"token":"wrong"}"#
            ))
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        h.send(request(
            "POST",
            "/api/session",
            None,
            r#"{"token":"wrong"}"#
        ))
        .await
        .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}
#[tokio::test]
async fn native_admin_and_incomplete_playback_are_not_exposed() {
    let h = harness();
    let cookie = h.login().await;
    for (method, path) in [
        ("GET", "/ui/app.js"),
        ("GET", "/ui/index.html"),
        ("POST", "/api/import/media"),
        ("POST", "/api/tools/ytdlp/install"),
        ("GET", "/api/proxy"),
        ("POST", "/api/open"),
        ("POST", "/api/watch/aaaaaaaaaaa/extra"),
        ("GET", "/ui/"),
        ("POST", "/api/entries/aaaaaaaaaaa.360/playback"),
        ("GET", "/s/secret/video/0"),
        ("GET", "/api/settings"),
    ] {
        assert_eq!(
            h.send(request(method, path, Some(&cookie), "{}"))
                .await
                .status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let response = h
        .send(request(
            "POST",
            "/api/cache",
            Some(&cookie),
            r#"{"video_id":"aaaaaaaaaaa","quality":"720","protect":true}"#,
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = json["entry"]["id"]
        .as_str()
        .expect("cache request should queue an entry");
    assert_eq!(
        h.send(request("GET", &format!("/media/{id}"), Some(&cookie), ""))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.send(request(
            "GET",
            "/api/entries?token=not-supported",
            Some(&cookie),
            ""
        ))
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        h.send(request(
            "POST",
            "/api/cache",
            Some(&cookie),
            &"x".repeat(17 * 1024)
        ))
        .await
        .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}
const PRIVATE_URL: &str = "https://upstream.invalid/private";
const PRIVATE_DIAGNOSTIC: &str = "fixture-helper-diagnostic";

async fn private_body(
    h: &Harness,
    req: Request,
    expected: StatusCode,
) -> (axum::http::HeaderMap, Vec<u8>) {
    let (parts, body) = h.send(req).await.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    // Never use an assertion that prints the response body or the actual token.
    let text = String::from_utf8_lossy(&bytes);
    for private in [
        h.core.token(),
        h.core.paths.data_dir.display().to_string(),
        PRIVATE_URL.into(),
        "//upstream.invalid".into(),
        "www.upstream.invalid".into(),
        PRIVATE_DIAGNOSTIC.into(),
        "/h/".into(),
        "/s/".into(),
    ] {
        assert!(
            !text.contains(&private),
            "response body exposed an internal value"
        );
        for (name, value) in &parts.headers {
            assert!(
                !name.as_str().contains(&private)
                    && !String::from_utf8_lossy(value.as_bytes()).contains(&private),
                "response headers exposed an internal value"
            );
        }
    }
    assert_eq!(parts.status, expected);
    assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(parts.headers["x-content-type-options"], "nosniff");
    assert_eq!(parts.headers["referrer-policy"], "no-referrer");
    assert!(!parts
        .headers
        .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    assert!(!parts.headers.contains_key(header::LOCATION));
    (parts.headers, bytes.to_vec())
}

#[tokio::test]
async fn comments_retry_route_requires_session_and_reuses_fresh_cache_without_playback() {
    const ID: &str = "abcdefghijk";
    const PATH: &str = "/api/watch/abcdefghijk/comments/retry";
    let h = harness();
    assert_eq!(
        h.send(request("POST", PATH, None, "")).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let cookie = h.login().await;
    let mut bad = request("POST", PATH, Some(&cookie), "");
    bad.headers_mut().remove("x-muninn-client");
    assert_eq!(h.send(bad).await.status(), StatusCode::FORBIDDEN);
    for (kind, value) in [
        (muninn_core::content::KIND_META, json!({"title": "Fixture"})),
        (muninn_core::content::KIND_COMMENTS, json!({"comments": []})),
    ] {
        h.core
            .content
            .put_json(kind, ID, &value, Some(60_000), h.core.now())
            .unwrap();
    }
    let (headers, body) = private_body(
        &h,
        request("POST", PATH, Some(&cookie), ""),
        StatusCode::OK,
    )
    .await;
    assert!(!headers.contains_key(header::RETRY_AFTER));
    let result: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(result["comments_failed"], false);
    assert_eq!(result["comments_loading"], false);
    assert!(!result.to_string().contains(&h.core.token()));
    assert!(h.core.stream_job(ID).is_none());
    let mut settings = h.core.video.settings();
    settings.offline_mode = true;
    h.core.apply_settings(&settings).unwrap();
    let (headers, body) = private_body(
        &h,
        request("POST", PATH, Some(&cookie), ""),
        StatusCode::CONFLICT,
    )
    .await;
    assert!(headers.contains_key(header::RETRY_AFTER));
    let result: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        result["error"],
        "Comments are unavailable; try again shortly"
    );
}

#[tokio::test]
async fn authelia_watch_surfaces_are_tokenless_and_media_stays_private() {
    use muninn_core::stream::{hls_dir_for, StreamJob, StreamState};

    const VIDEO: &str = "abcdefghijk";
    const WATCH: &str = "/api/watch/abcdefghijk";
    const PLAYLIST: &str = "/api/watch/abcdefghijk/playlist.m3u8?job=s31.1";
    const INIT: &str = "/api/watch/abcdefghijk/seg/init.mp4?job=s31.1";
    const SEGMENT: &str = "/api/watch/abcdefghijk/seg/seg_00000.m4s?job=s31.1";
    const MANIFEST: &str = r#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MAP:URI="init.mp4"
#EXTINF:3.0,
seg_00000.m4s
#EXT-X-ENDLIST
"#;
    let h = authelia_harness();
    let owner = |method: &str, path: &str| {
        authelia_request(method, path, Some("172.29.0.2:45454"), Some("esben"))
    };
    for path in ["/api/library", WATCH, "/api/video/abcdefghijk"] {
        private_body(&h, owner("GET", path), StatusCode::OK).await;
        private_body(&h, request("GET", path, None, ""), StatusCode::FORBIDDEN).await;
    }
    private_body(
        &h,
        owner("GET", "/api/watch/invalid/id"),
        StatusCode::NOT_FOUND,
    )
    .await;
    let mut bad_origin = owner("POST", "/api/ingest/playback");
    bad_origin.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://evil.test"),
    );
    private_body(&h, bad_origin, StatusCode::FORBIDDEN).await;
    private_body(
        &h,
        owner("GET", "/api/library?token=secret"),
        StatusCode::BAD_REQUEST,
    )
    .await;
    private_body(
        &h,
        owner("GET", "/media/abcdefghijk.360"),
        StatusCode::NOT_FOUND,
    )
    .await;

    let dir = hls_dir_for(&h.core.paths.cache_dir, VIDEO, "360");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.m3u8"), MANIFEST).unwrap();
    std::fs::write(dir.join("init.mp4"), b"initialization").unwrap();
    std::fs::write(dir.join("seg_00000.m4s"), b"0123456789").unwrap();
    // Files alone must not grant access: the video must have a known job.
    private_body(&h, owner("GET", PLAYLIST), StatusCode::NOT_FOUND).await;
    private_body(&h, owner("GET", SEGMENT), StatusCode::NOT_FOUND).await;
    let job = Arc::new(StreamJob {
        video_id: VIDEO.into(),
        hls_dir: dir.clone(),
        state: Mutex::new(StreamState {
            job_id: 31,
            attempt: 1,
            phase: "caching".into(),
            variant: "360".into(),
            entry_id: "abcdefghijk.360".into(),
            ..Default::default()
        }),
    });
    h.core
        .streams
        .jobs
        .lock()
        .unwrap()
        .insert(VIDEO.into(), job.clone());
    // Avoid spawning a network lookup on POST; it joins the existing job.
    let now = h.core.now();
    h.core
        .content
        .put_json(
            muninn_core::content::KIND_META,
            VIDEO,
            &json!({}),
            Some(60_000),
            now,
        )
        .unwrap();
    h.core
        .content
        .put_json(
            muninn_core::content::KIND_COMMENTS,
            VIDEO,
            &json!({"comments": []}),
            Some(60_000),
            now,
        )
        .unwrap();
    for method in ["GET", "POST"] {
        let (_, body) = private_body(&h, owner(method, WATCH), StatusCode::OK).await;
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["playback"]["url_path"], PLAYLIST);
        assert_eq!(value["playback"]["ready"], true);
        private_body(&h, request(method, WATCH, None, ""), StatusCode::FORBIDDEN).await;
    }

    for path in [PLAYLIST, INIT, SEGMENT] {
        for method in ["GET", "HEAD"] {
            private_body(&h, request(method, path, None, ""), StatusCode::FORBIDDEN).await;
            private_body(
                &h,
                authelia_request(method, path, Some("172.29.0.2:45454"), Some("alice")),
                StatusCode::FORBIDDEN,
            )
            .await;
        }
        let (headers, body) = private_body(&h, owner("GET", path), StatusCode::OK).await;
        match path {
            PLAYLIST => {
                let manifest = std::str::from_utf8(&body).unwrap();
                assert!(manifest.lines().any(|line| line == SEGMENT));
                assert!(manifest
                    .lines()
                    .any(|line| line == format!(r#"#EXT-X-MAP:URI="{INIT}""#)));
                assert!(manifest
                    .lines()
                    .any(|line| line == "#EXT-X-START:TIME-OFFSET=0,PRECISE=YES"));
                assert_eq!(
                    headers[header::CONTENT_TYPE],
                    "application/vnd.apple.mpegurl"
                );
            }
            INIT => assert_eq!(body, b"initialization"),
            _ => assert_eq!(body, b"0123456789"),
        }
        let (head, empty) = private_body(&h, owner("HEAD", path), StatusCode::OK).await;
        assert!(empty.is_empty());
        assert_eq!(
            head[header::CONTENT_LENGTH],
            headers[header::CONTENT_LENGTH]
        );
        assert_eq!(head[header::ACCEPT_RANGES], "bytes");
        let mut partial = owner("GET", path);
        partial
            .headers_mut()
            .insert(header::RANGE, HeaderValue::from_static("bytes=1-3"));
        let (partial, bytes) = private_body(&h, partial, StatusCode::PARTIAL_CONTENT).await;
        let content_range = format!("bytes 1-3/{}", body.len());
        assert_eq!(
            partial[header::CONTENT_RANGE].to_str().unwrap(),
            content_range
        );
        assert_eq!(bytes, &body[1..4]);
    }

    let token = h.core.token();
    for path in [
        format!("/h/{token}/abcdefghijk.360/index.m3u8"),
        format!("/s/{token}/abcdefghijk-360/0"),
        "/h/secret/index/index.m3u8".to_string(),
        "/s/secret/abcdefghijk/0".to_string(),
    ] {
        private_body(&h, owner("GET", &path), StatusCode::NOT_FOUND).await;
        private_body(&h, request("GET", &path, None, ""), StatusCode::FORBIDDEN).await;
    }
    for path in [
        "/api/watch/bbbbbbbbbbb/seg/seg_00000.m4s?job=s31.1",
        "/api/watch/abcdefghijk/seg/%2e%2e",
        "/api/watch/abcdefghijk/seg/index.m3u8",
        "/api/watch/abcdefghijk/seg/seg_.m4s",
        "/api/watch/abcdefghijk/seg/seg_00000.m4s",
        "/api/watch/abcdefghijk/playlist.m3u8",
        "/api/watch/abcdefghijk/seg/seg_00000.m4s?job=s31.1&job=s99.1",
    ] {
        private_body(&h, owner("GET", path), StatusCode::NOT_FOUND).await;
    }
    let mut failed = job.state.lock().unwrap().clone();
    failed.phase = "failed".into();
    failed.error = Some(format!(
        "{token} https://upstream.invalid/private {}",
        dir.display()
    ));
    *job.state.lock().unwrap() = failed;
    private_body(&h, owner("GET", WATCH), StatusCode::OK).await;
    private_body(&h, owner("GET", PLAYLIST), StatusCode::NOT_FOUND).await;
    job.state.lock().unwrap().phase = "caching".into();
    std::fs::write(
        dir.join("index.m3u8"),
        format!(
            r#"{MANIFEST}#EXT-X-KEY:URI="https://upstream.invalid/private"
"#
        ),
    )
    .unwrap();
    private_body(&h, owner("GET", PLAYLIST), StatusCode::BAD_GATEWAY).await;

    // The limit applies to the actual bytes read, not the rewritten result.
    // Blank lines are dropped by the projector, so an output-only cap misses this.
    let manifest = dir.join("index.m3u8");
    let mut at_limit = MANIFEST.as_bytes().to_vec();
    at_limit.resize(muninn_core::stream::MAX_HLS_MANIFEST, b'\n');
    std::fs::write(&manifest, &at_limit).unwrap();
    private_body(&h, owner("GET", PLAYLIST), StatusCode::OK).await;
    at_limit.push(b'\n');
    std::fs::write(&manifest, &at_limit).unwrap();
    let (_, body) = private_body(&h, owner("GET", PLAYLIST), StatusCode::BAD_GATEWAY).await;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["error"],
        "Playback playlist is too large"
    );
    private_body(&h, owner("HEAD", PLAYLIST), StatusCode::BAD_GATEWAY).await;
    private_body(&h, owner("GET", SEGMENT), StatusCode::OK).await;
    std::fs::write(&manifest, MANIFEST).unwrap();

    job.state.lock().unwrap().attempt = 2;
    for path in [PLAYLIST, INIT, SEGMENT] {
        private_body(&h, owner("GET", path), StatusCode::NOT_FOUND).await;
    }
    let state = job.state.lock().unwrap().clone();
    let replacement = Arc::new(StreamJob {
        video_id: VIDEO.into(),
        hls_dir: dir.clone(),
        state: Mutex::new(StreamState {
            job_id: 32,
            attempt: 1,
            ..state
        }),
    });
    h.core
        .streams
        .jobs
        .lock()
        .unwrap()
        .insert(VIDEO.into(), replacement);
    std::fs::write(dir.join("seg_00000.m4s"), b"replacement media").unwrap();
    for path in [PLAYLIST, INIT, SEGMENT] {
        private_body(&h, owner("GET", path), StatusCode::NOT_FOUND).await;
    }
    let (_, body) = private_body(
        &h,
        owner("GET", "/api/watch/abcdefghijk/seg/seg_00000.m4s?job=s32.1"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(body, b"replacement media");
}

#[cfg(unix)]
#[tokio::test]
async fn authelia_compatibility_watch_uses_the_prepared_window() {
    use muninn_core::videodb::{EntryRow, STATUS_COMPLETE};
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let ffmpeg = bin.join("ffmpeg");
    std::fs::write(
        &ffmpeg,
        r#"#!/bin/sh
case "$1" in -version) echo 'ffmpeg fixture'; exit 0;; esac
for last do :; done
case "$last" in
    */index.m3u8)
        printf '%s' 'window media' > "${last%/*}/seg_00000.m4s"
        printf '%s' 'window init' > "${last%/*}/init.mp4"
        cat > "$last" <<'EOF'
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MAP:URI="init.mp4"
#EXTINF:3.0,
seg_00000.m4s
#EXT-X-ENDLIST
EOF
        ;;
    *) echo 'Stream #0:0: Video: h264 (High), yuv420p(progressive), 160x90' >&2;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
    let core = Core::open(CoreConfig {
        data_dir: dir.path().join("data"),
        tool_dirs: Some(vec![bin]),
        ..CoreConfig::default()
    })
    .unwrap();
    let mut settings = core.video.settings();
    settings.offline_mode = true;
    settings.min_free_bytes = 0;
    core.apply_settings(&settings).unwrap();
    let mut entry = EntryRow::new("abcdefghijk", "360", "360", "manual", 1);
    let path = core.paths.video_dir.join("copy.mkv");
    std::fs::write(&path, b"compatible copy").unwrap();
    entry.file_path = Some(path.display().to_string());
    entry.status = STATUS_COMPLETE.into();
    entry.ext = Some("mkv".into());
    entry.size_bytes = 15;
    core.video.insert_entry(&entry).unwrap();
    let app = router(
        core.clone(),
        Config::authelia(ORIGIN, vec!["172.29.0.2".parse().unwrap()]).unwrap(),
    );
    let h = Harness {
        _dir: dir,
        core,
        app,
    };
    let owner = |method: &str, path: &str| {
        authelia_request(method, path, Some("172.29.0.2:45454"), Some("esben"))
    };
    let watch = "/api/watch/abcdefghijk";
    let (_, body) = private_body(&h, owner("POST", watch), StatusCode::OK).await;
    let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status["playback"]["local"], true);
    let job = status["playback"]["job_id"].as_u64().unwrap();
    let playlist = format!("/api/watch/abcdefghijk/playlist.m3u8?job=l{job}");
    assert_eq!(
        status["playback"]["url_path"].as_str(),
        Some(playlist.as_str())
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, body) = private_body(&h, owner("GET", watch), StatusCode::OK).await;
            let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_ne!(status["playback"]["state"], "error");
            if status["playback"]["ready"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("compatibility playlist did not become ready");
    let segment = format!("/api/watch/abcdefghijk/seg/seg_00000.m4s?job=l{job}");
    let init = format!("/api/watch/abcdefghijk/seg/init.mp4?job=l{job}");
    let (_, body) = private_body(&h, owner("GET", &playlist), StatusCode::OK).await;
    let manifest = std::str::from_utf8(&body).unwrap();
    assert!(manifest.lines().any(|line| line == segment.as_str()));
    assert!(manifest
        .lines()
        .any(|line| line == format!(r#"#EXT-X-MAP:URI="{init}""#)));
    let (_, body) = private_body(&h, owner("GET", &segment), StatusCode::OK).await;
    assert_eq!(body, b"window media");

    let dir = h.core.local_playback_directory("abcdefghijk", job).unwrap();
    std::fs::remove_file(
        h.core
            .paths
            .cache_dir
            .join("hls")
            .join(dir)
            .join("index.m3u8"),
    )
    .unwrap();
    private_body(&h, owner("GET", &playlist), StatusCode::NOT_FOUND).await;
    let (_, body) = private_body(&h, owner("GET", &segment), StatusCode::OK).await;
    assert_eq!(body, b"window media");
    let (_, body) = private_body(&h, owner("GET", &init), StatusCode::OK).await;
    assert_eq!(body, b"window init");
    let wrong = format!("/api/watch/bbbbbbbbbbb/seg/init.mp4?job=l{job}");
    private_body(&h, owner("GET", &wrong), StatusCode::NOT_FOUND).await;
    h.core.shutdown();
}

#[test]
fn route_allowlist_is_narrow() {
    for path in [
        "/api/entries",
        "/api/feeds/1",
        "/media/aaaaaaaaaaa.720",
        "/thumb/aaaaaaaaaaa",
    ] {
        assert!(allowed(&Method::GET, path));
    }
    for path in [
        "/api/entries/../settings",
        "//api/entries",
        "/media/%2fetc",
        "/api/settings",
        "/api/feeds/1/extra",
        "/media/..",
        "/media/.",
    ] {
        assert!(!allowed(&Method::GET, path), "{path}");
    }
    assert!(!allowed(&Method::DELETE, "/api/entries/abc"));
    for (method, path) in [
        (Method::GET, "/api/watch/aaaaaaaaaaa"),
        (Method::GET, "/api/watch/aaaaaaaaaaa/playlist.m3u8"),
        (Method::GET, "/api/video/aaaaaaaaaaa"),
        (Method::POST, "/api/ingest/playback"),
    ] {
        assert!(allowed(&method, path), "{method} {path}");
    }
}

#[tokio::test]
async fn completed_files_keep_auth_and_streaming_range_semantics() {
    use muninn_core::videodb::{EntryRow, STATUS_COMPLETE};
    let h = harness();
    let cookie = h.login().await;
    let data: Vec<u8> = (0..512).map(|n| (n % 251) as u8).collect();
    let path = h.core.paths.video_dir.join("aaaaaaaaaaa.360.mp4");
    std::fs::write(&path, &data).unwrap();
    let mut entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", 1);
    entry.status = STATUS_COMPLETE.into();
    entry.file_path = Some(path.display().to_string());
    entry.ext = Some("mp4".into());
    entry.size_bytes = data.len() as u64;
    entry.actual_height = Some(360);
    h.core.video.insert_entry(&entry).unwrap();
    let url = format!("/media/{}", entry.id);
    assert!(entry.id.contains('.'), "Use the real Core entry-ID format");
    assert_eq!(
        h.send(request("GET", &url, None, "")).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let response = h.send(request("GET", &url, Some(&cookie), "")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "512");
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        data.as_slice()
    );
    let mut req = request("GET", &url, Some(&cookie), "");
    req.headers_mut()
        .insert(header::RANGE, HeaderValue::from_static("bytes=100-199"));
    let response = h.send(req).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response.headers()[header::CONTENT_RANGE],
        "bytes 100-199/512"
    );
    assert!(!response
        .headers()
        .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        &data[100..200]
    );
    let response = h.send(request("HEAD", &url, Some(&cookie), "")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "512");
    assert!(response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
}

fn authelia_harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(CoreConfig {
        data_dir: dir.path().into(),
        spawn_workers: false,
        tool_dirs: Some(vec![]),
        ..CoreConfig::default()
    })
    .unwrap();
    let app = router(
        core.clone(),
        Config::authelia(ORIGIN, vec!["172.29.0.2".parse().unwrap()]).unwrap(),
    );
    Harness {
        _dir: dir,
        core,
        app,
    }
}
fn authelia_request(method: &str, path: &str, peer: Option<&str>, user: Option<&str>) -> Request {
    let mut req = request(method, path, None, if method == "POST" { "{}" } else { "" });
    req.headers_mut()
        .insert("x-forwarded-proto", HeaderValue::from_static("https"));
    if let Some(user) = user {
        req.headers_mut()
            .insert("remote-user", user.parse().unwrap());
    }
    if let Some(peer) = peer {
        req.extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    req
}
#[test]
fn authelia_requires_a_real_nonloopback_proxy_and_https() {
    assert!(Config::authelia(
        "http://localhost:47872",
        vec!["172.29.0.2".parse().unwrap()]
    )
    .is_err());
    assert!(Config::authelia(ORIGIN, vec![]).is_err());
    assert!(Config::authelia(ORIGIN, vec!["127.0.0.1".parse().unwrap()]).is_err());
    assert!(Config::authelia(ORIGIN, vec!["172.29.0.2".parse().unwrap()]).is_ok());
}
#[tokio::test]
async fn authelia_owner_has_one_login_and_real_private_library_access() {
    let h = authelia_harness();
    let good = || {
        authelia_request(
            "GET",
            "/api/entries",
            Some("172.29.0.2:45454"),
            Some("esben"),
        )
    };
    let response = h.send(good()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"[]"
    );
    let response = h
        .send(authelia_request(
            "GET",
            "/api/session",
            Some("172.29.0.2:45454"),
            Some("esben"),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["auth_mode"], "authelia");
    assert_eq!(value["login_required"], false);
    let response = h
        .send(authelia_request(
            "GET",
            "/app/",
            Some("172.29.0.2:45454"),
            Some("esben"),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = response.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&html);
    assert!(html.contains("name=\"muninn-auth-mode\" content=\"authelia\""));
    assert!(!html.contains("__MUNINN_AUTH_MODE__"));
    let mut post = authelia_request(
        "POST",
        "/api/session",
        Some("172.29.0.2:45454"),
        Some("esben"),
    );
    *post.body_mut() = Body::from(json!({"token":SECRET}).to_string());
    assert_eq!(h.send(post).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        h.send(authelia_request(
            "DELETE",
            "/api/session",
            Some("172.29.0.2:45454"),
            Some("esben")
        ))
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
}
#[tokio::test]
async fn authelia_rejects_direct_forged_identity_and_malformed_forwarding() {
    let h = authelia_harness();
    for (peer, user) in [
        (None, Some("esben")),
        (Some("127.0.0.1:1234"), Some("esben")),
        (Some("172.29.0.3:1234"), Some("esben")),
        (Some("172.29.0.2:1234"), Some("alice")),
        (Some("172.29.0.2:1234"), None),
    ] {
        let response = h
            .send(authelia_request("GET", "/api/entries", peer, user))
            .await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "peer {peer:?}, user {user:?}"
        );
    }
    let mut duplicate = authelia_request(
        "GET",
        "/api/entries",
        Some("172.29.0.2:1234"),
        Some("esben"),
    );
    duplicate
        .headers_mut()
        .append("remote-user", HeaderValue::from_static("esben"));
    assert_eq!(h.send(duplicate).await.status(), StatusCode::FORBIDDEN);
    let mut downgraded = authelia_request(
        "GET",
        "/api/entries",
        Some("172.29.0.2:1234"),
        Some("esben"),
    );
    downgraded
        .headers_mut()
        .insert("x-forwarded-proto", HeaderValue::from_static("http"));
    assert_eq!(h.send(downgraded).await.status(), StatusCode::FORBIDDEN);
    let mut foreign =
        authelia_request("POST", "/api/cache", Some("172.29.0.2:1234"), Some("esben"));
    foreign.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://evil.test"),
    );
    assert_eq!(h.send(foreign).await.status(), StatusCode::FORBIDDEN);
    let mut no_origin =
        authelia_request("POST", "/api/cache", Some("172.29.0.2:1234"), Some("esben"));
    no_origin.headers_mut().remove(header::ORIGIN);
    assert_eq!(h.send(no_origin).await.status(), StatusCode::FORBIDDEN);
    let mut no_custom =
        authelia_request("POST", "/api/cache", Some("172.29.0.2:1234"), Some("esben"));
    no_custom.headers_mut().remove("x-muninn-client");
    assert_eq!(h.send(no_custom).await.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn authelia_gateway_needs_both_loopback_socket_and_random_internal_secret() {
    assert!(Config::authelia_gateway("http://localhost:47872", SECRET).is_err());
    assert!(Config::authelia_gateway(ORIGIN, "short").is_err());
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(CoreConfig {
        data_dir: dir.path().into(),
        spawn_workers: false,
        tool_dirs: Some(vec![]),
        ..CoreConfig::default()
    })
    .unwrap();
    let app = router(core, Config::authelia_gateway(ORIGIN, SECRET).unwrap());
    let send = |req| app.clone().oneshot(req);
    let req = authelia_request(
        "GET",
        "/api/session",
        Some("127.0.0.1:54321"),
        Some("esben"),
    );
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let mut req = authelia_request(
        "GET",
        "/api/entries",
        Some("172.29.0.2:54321"),
        Some("esben"),
    );
    req.headers_mut()
        .insert("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let mut req = authelia_request(
        "GET",
        "/api/entries",
        Some("127.0.0.1:54321"),
        Some("alice"),
    );
    req.headers_mut()
        .insert("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let mut req = authelia_request(
        "GET",
        "/api/entries",
        Some("127.0.0.1:54321"),
        Some("esben"),
    );
    req.headers_mut()
        .insert("x-muninn-gateway-auth", HeaderValue::from_static("wrong"));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let mut req = authelia_request(
        "GET",
        "/api/entries",
        Some("127.0.0.1:54321"),
        Some("esben"),
    );
    req.headers_mut()
        .insert("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::OK);
    let mut req = authelia_request(
        "GET",
        "/api/entries",
        Some("127.0.0.1:54321"),
        Some("esben"),
    );
    req.headers_mut()
        .append("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    req.headers_mut()
        .append("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
}

#[cfg(unix)]
mod desktop_remote {
    use super::*;
    use crate::web::desktop::{DesktopRemote, CREDENTIAL_TTL};
    use muninn_core::{
        model::Item,
        videodb::{EntryRow, STATUS_COMPLETE, STATUS_FAILED},
    };
    use std::{
        ffi::OsString,
        fs,
        io::{Read, Write},
        net::{SocketAddr, TcpStream},
        os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt},
        path::Path,
    };

    const BIND: &str = "100.100.50.20:47879";

    fn write_private(path: &Path) -> String {
        let secret = random_token();
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        writeln!(file, "{secret}").unwrap();
        secret
    }

    fn configured(
        mode: Option<&str>,
        bind: &str,
        host: &str,
        path: &Path,
    ) -> Result<Option<DesktopRemote>, &'static str> {
        DesktopRemote::configured(|key| match key {
            "MUNINN_DESKTOP_REMOTE" => mode.map(OsString::from),
            "MUNINN_DESKTOP_REMOTE_BIND" => Some(bind.into()),
            "MUNINN_DESKTOP_REMOTE_HOST" => Some(host.into()),
            "MUNINN_DESKTOP_REMOTE_TOKEN_FILE" => Some(path.as_os_str().to_owned()),
            _ => None,
        })
    }

    fn req(method: &str, path: &str, host: &str, token: Option<&str>) -> Request {
        let mut builder = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host);
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        builder.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn bridge_listener_requires_explicit_enable_and_scoped_bearer() {
        let h = harness();
        let path = h._dir.path().join("bridge");
        let bridge = write_private(&path);
        let local = h.core.token();
        assert!(!ct_eq(&bridge, &local) && !ct_eq(&bridge, SECRET));
        let config =
            |mode: Option<&str>, bind: &str, host: &str| configured(mode, bind, host, &path);
        assert!(DesktopRemote::configured(|key| {
            assert_eq!(
                key, "MUNINN_DESKTOP_REMOTE",
                "disabled must not read other settings"
            );
            None
        })
        .unwrap()
        .is_none());
        assert!(config(None, BIND, BIND).unwrap().is_none());
        assert!(config(Some("0"), BIND, BIND).unwrap().is_none());
        for mode in ["typo", "direct"] {
            assert!(config(Some(mode), BIND, BIND).is_err());
        }
        for bind in [
            "0.0.0.0:47879",
            "[::]:47879",
            "127.0.0.1:47879",
            "192.168.1.1:47879",
            "100.63.255.255:47879",
            "100.128.0.1:47879",
            "100.100.50.20:0",
            "[fd7a:115c:a1e1::1]:47879",
        ] {
            assert!(config(Some("bridge"), bind, BIND).is_err(), "{bind}");
        }
        assert!(config(
            Some("bridge"),
            "[fd7a:115c:a1e0::1]:47879",
            "[fd7a:115c:a1e0::1]:47879"
        )
        .is_ok());
        for host in [
            "",
            "user@desktop.test",
            "http://desktop.test",
            "desktop.test:abc",
        ] {
            assert!(config(Some("bridge"), BIND, host).is_err(), "{host}");
        }
        let app = config(Some("bridge"), BIND, BIND)
            .unwrap()
            .unwrap()
            .into_router(h.core.clone());
        let send = |r| app.clone().oneshot(r);
        let query = |token: Option<&str>| req("GET", "/api/entries", BIND, token);
        let start = || {
            config(Some("bridge"), BIND, BIND)
                .unwrap()
                .unwrap()
                .start(h.core.clone())
        };
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(start().await.is_err());
        assert_eq!(
            send(query(Some(&bridge))).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        tokio::time::sleep(CREDENTIAL_TTL).await; // allow the cached permission failure to expire

        for token in [None, Some("wrong"), Some(&local), Some(SECRET)] {
            assert_eq!(
                send(query(token)).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let mut spoof = query(None);
        for (name, value) in [
            ("remote-user", "esben"),
            ("tailscale-user-login", "owner@example.test"),
            ("x-forwarded-proto", "https"),
            ("x-muninn-gateway-auth", &bridge),
            ("x-muninn-token", &bridge),
        ] {
            spoof.headers_mut().insert(name, value.parse().unwrap());
        }
        spoof
            .headers_mut()
            .insert(header::COOKIE, h.login().await.parse().unwrap());
        assert_eq!(
            send(spoof).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(req("GET", "/api/entries", "other.test", Some(&bridge)))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let mut duplicate_host = query(Some(&bridge));
        duplicate_host
            .headers_mut()
            .append(header::HOST, BIND.parse().unwrap());
        assert_eq!(
            send(duplicate_host).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let mut duplicate_auth = query(Some(&bridge));
        duplicate_auth
            .headers_mut()
            .append(header::AUTHORIZATION, "Bearer duplicate".parse().unwrap());
        assert_eq!(
            send(duplicate_auth).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        for origin in ["https://evil.test", ORIGIN, "null"] {
            let mut r = query(Some(&bridge));
            r.headers_mut()
                .insert(header::ORIGIN, origin.parse().unwrap());
            assert_eq!(send(r).await.unwrap().status(), StatusCode::FORBIDDEN);
        }
        for key in ["token", "%74oken", "access_token"] {
            for token in [None, Some(bridge.as_str())] {
                let url = format!("/api/entries?{key}={bridge}");
                assert_eq!(
                    send(req("GET", &url, BIND, token)).await.unwrap().status(),
                    StatusCode::BAD_REQUEST
                );
            }
        }
        for (method, path) in [
            ("GET", "/ui/"),
            ("GET", "/app/"),
            ("GET", "/api/settings"),
            ("GET", "/api/proxy"),
            ("GET", "/s/not-a-credential/video/0"),
            ("GET", "/h/not-a-credential/dir/file"),
            ("POST", "/api/import/media"),
            ("POST", "/api/open"),
            ("POST", "/api/tools/ytdlp/install"),
            ("GET", "/api/watch/aaaaaaaaaaa"),
            ("GET", "/api/watch/aaaaaaaaaaa/playlist.m3u8"),
            ("GET", "/api/video/aaaaaaaaaaa"),
            ("POST", "/api/ingest/playback"),
        ] {
            assert_eq!(
                send(req(method, path, BIND, Some(&bridge)))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        for path in [
            "/api/session",
            "/api/feeds?limit=1&kind=home",
            "/api/entries?state=complete",
        ] {
            let response = send(req("GET", path, BIND, Some(&bridge))).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!response
                .headers()
                .keys()
                .any(|name| name.as_str().starts_with("access-control-")));
            assert!(!response.headers().contains_key(header::SET_COOKIE));
        }
        assert_eq!(
            send(req("POST", "/api/session", BIND, Some(&bridge)))
                .await
                .unwrap()
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        let mut login = req("POST", "/api/session", BIND, None);
        *login.body_mut() = Body::from(json!({"token": bridge}).to_string());
        let response = send(login).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let mut cache = req("POST", "/api/cache", BIND, Some(&bridge));
        cache.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        *cache.body_mut() =
            Body::from(r#"{"video_id":"aaaaaaaaaaa","quality":"720","protect":true}"#);
        assert_eq!(send(cache).await.unwrap().status(), StatusCode::OK);
        let replacement = h._dir.path().join("replacement");
        let rotated = write_private(&replacement);
        fs::rename(replacement, &path).unwrap();
        tokio::time::sleep(CREDENTIAL_TTL).await;
        assert_eq!(
            send(query(Some(&bridge))).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(query(Some(&rotated))).await.unwrap().status(),
            StatusCode::OK
        );
        fs::remove_file(&path).unwrap();
        tokio::time::sleep(CREDENTIAL_TTL).await;
        assert_eq!(
            send(query(Some(&rotated))).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(query(Some(&local))).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn bridge_does_not_forward_or_echo_credential_bearing_inputs() {
        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let token = write_private(&token_file);
        let local = h.core.token();
        let app = configured(Some("bridge"), BIND, BIND, &token_file)
            .unwrap()
            .unwrap()
            .into_router(h.core.clone());
        let send = |req| app.clone().oneshot(req);
        let post = |value: serde_json::Value| {
            let mut r = req("POST", "/api/cache", BIND, Some(&token));
            *r.body_mut() = Body::from(value.to_string());
            r
        };
        let path = h.core.paths.video_dir.join("range.mp4");
        fs::write(&path, [0u8; 64]).unwrap();
        let mut entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", h.core.now());
        entry.status = STATUS_COMPLETE.into();
        entry.file_path = Some(path.display().to_string());
        entry.size_bytes = 64;
        h.core.video.insert_entry(&entry).unwrap();

        let mut bad_range = req("GET", "/media/aaaaaaaaaaa.360", BIND, Some(&token));
        bad_range
            .headers_mut()
            .insert(header::RANGE, format!("bytes={token}").parse().unwrap());
        for r in [
            bad_range,
            post(json!({"video_id":"aaaaaaaaaaa","quality":token})),
            post(json!({"video_id":"aaaaaaaaaaa","title":local})),
            post(json!({"video_id":"aaaaaaaaaaa","token":token})),
            req(
                "GET",
                &format!("/api/feeds/latest?kind={token}"),
                BIND,
                Some(&token),
            ),
            req("GET", &format!("/media/{token}"), BIND, Some(&token)),
        ] {
            let response = send(r).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_not_exposed(&bytes, &[&token, &local]);
        }
        let response = send(req(
            "GET",
            "/api/feeds/latest?kind=home",
            BIND,
            Some(&token),
        ))
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["error"], "resource not found");

        // The rejected Range must not reach the shared media handler at all.
        let logs = h.core.logs(50);
        assert!(!logs["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "media.served"));
        assert_not_exposed(logs.to_string().as_bytes(), &[&token, &local]);

        for (range, expected) in [
            (None, Value::Null),
            (Some("bytes=12-34"), json!({"start": 12, "end": 34})),
        ] {
            let mut r = req("GET", "/media/aaaaaaaaaaa.360", BIND, Some(&token));
            if let Some(range) = range {
                r.headers_mut()
                    .insert(header::RANGE, HeaderValue::from_static(range));
            }
            let response = send(r).await.unwrap();
            assert_eq!(
                response.status(),
                if range.is_some() {
                    StatusCode::PARTIAL_CONTENT
                } else {
                    StatusCode::OK
                }
            );
            let logs = h.core.logs(50);
            let logged = logs["events"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|event| event["event"] == "media.served")
                .unwrap();
            assert_eq!(logged["data"]["range"], expected);
            assert_not_exposed(logs.to_string().as_bytes(), &[&token, &local]);
        }

        let router = crate::router(h.core.clone());
        let mut r = req("GET", "/media/aaaaaaaaaaa.360", "127.0.0.1", Some(&local));
        r.headers_mut()
            .insert(header::RANGE, HeaderValue::from_static("bytes=12-34"));
        assert_eq!(
            router.clone().oneshot(r).await.unwrap().status(),
            StatusCode::PARTIAL_CONTENT
        );
        let mut r = req(
            "GET",
            &format!("/h/{local}/fixture12345/init.mp4"),
            "127.0.0.1",
            None,
        );
        r.headers_mut()
            .insert(header::RANGE, HeaderValue::from_static("bytes=12-34"));
        assert_eq!(
            router.oneshot(r).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        let logs = h.core.logs(50);
        for name in ["media.served", "hls.served"] {
            let logged = logs["events"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|event| event["event"] == name)
                .unwrap();
            assert_eq!(logged["data"]["range"], "bytes=12-34");
        }
        assert_not_exposed(logs.to_string().as_bytes(), &[&token, &local]);
    }

    #[tokio::test]
    async fn bridge_tools_use_the_core_snapshot_without_probing() {
        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let bridge = write_private(&token_file);
        let app = configured(Some("bridge"), BIND, BIND, &token_file)
            .unwrap()
            .unwrap()
            .into_router(h.core.clone());

        // The helper appears after Core computed its tool snapshot. If the
        // bridge probes it, the returned version changes and the marker exists.
        let cached = h.core.tools();
        assert!(!cached.ytdlp.installed);
        let tool = h.core.paths.bin_dir.join("yt-dlp");
        fs::write(&tool, "#!/bin/sh\ntouch \"$0.probed\"\necho 2026.01.01\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        let marker = h.core.paths.bin_dir.join("yt-dlp.probed");
        let response = app
            .clone()
            .oneshot(req("GET", "/api/tools", BIND, Some(&bridge)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let mut expected = serde_json::to_value(cached).unwrap();
        expected["ytdlp"].as_object_mut().unwrap().remove("error");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            expected
        );
        let head = app
            .oneshot(req("HEAD", "/api/tools", BIND, Some(&bridge)))
            .await
            .unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(
            head.headers()[header::CONTENT_LENGTH],
            bytes.len().to_string().as_str()
        );
        assert!(head
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty());
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn bridge_never_exports_a_stored_url_path() {
        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let bridge = write_private(&token_file);
        let opaque = random_token(); // Simulates a third-party credential, unknown to the redactor.
        let raw_source = format!("https://www.youtube.com/results/{opaque}");
        let raw_thumb = format!("https://i.ytimg.com/{opaque}/thumbnail.jpg");
        let id = h
            .core
            .content
            .add_snapshot(
                "search",
                Some(&raw_source),
                None,
                h.core.now(),
                &[Item {
                    video_id: "aaaaaaaaaaa".into(),
                    thumbnail: Some(raw_thumb),
                    ..Item::default()
                }],
            )
            .unwrap();
        let app = configured(Some("bridge"), BIND, BIND, &token_file)
            .unwrap()
            .unwrap()
            .into_router(h.core.clone());
        let response = app
            .oneshot(req("GET", &format!("/api/feeds/{id}"), BIND, Some(&bridge)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_not_exposed(&bytes, &[&opaque]);
        let view: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(view["source_url"], "https://www.youtube.com/results");
        assert_eq!(
            view["items"][0]["source_url"],
            "https://www.youtube.com/watch?v=aaaaaaaaaaa"
        );
        assert_eq!(view["items"][0]["thumbnail"], "/thumb/aaaaaaaaaaa");
    }

    #[tokio::test]
    async fn bridge_redacts_both_credentials_and_url_encoded_forms_from_stored_metadata() {
        let h = harness();
        let local = h.core.token();
        let token_file = h._dir.path().join("bridge");
        let bridge = format!("{}+/=", random_token());
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&token_file)
            .unwrap();
        writeln!(file, "{bridge}").unwrap();
        drop(file);
        let encoded_local: String = local.bytes().map(|b| format!("%{b:02x}")).collect();
        let encoded_bridge = bridge
            .replace('+', "%2B")
            .replace('/', "%2f")
            .replace('=', "%3D");
        let query = format!("display {local} term");
        h.core
            .content
            .add_snapshot(
                "search",
                None,
                Some(&query),
                h.core.now(),
                &[Item {
                    video_id: "aaaaaaaaaaa".into(),
                    title: format!("Before {bridge} after"),
                    channel: Some(format!("Before {encoded_local} after")),
                    badge: Some(format!("Before {encoded_bridge} after")),
                    published_text: Some("Safe text".into()),
                    ..Item::default()
                }],
            )
            .unwrap();
        let app = configured(Some("bridge"), BIND, BIND, &token_file)
            .unwrap()
            .unwrap()
            .into_router(h.core.clone());
        let local_app = crate::router(h.core.clone());
        for path in ["/api/feeds", "/api/feeds/latest?kind=search"] {
            let response = app
                .clone()
                .oneshot(req("GET", path, BIND, Some(&bridge)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_not_exposed(&bytes, &[&local, &bridge, &encoded_local, &encoded_bridge]);
            let view: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let row = if view.is_array() { &view[0] } else { &view };
            assert_eq!(row.get("query"), Some(&serde_json::Value::Null));
            if !view.is_array() {
                for field in ["title", "channel", "badge"] {
                    assert_eq!(view["items"][0][field], "[redacted]");
                }
                assert_eq!(view["items"][0]["published_text"], "Safe text");
            }

            let response = local_app
                .clone()
                .oneshot(req("GET", path, "127.0.0.1", Some(&local)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let local_bytes = response.into_body().collect().await.unwrap().to_bytes();
            let local_view: serde_json::Value = serde_json::from_slice(&local_bytes).unwrap();
            let local_row = if local_view.is_array() {
                &local_view[0]
            } else {
                &local_view
            };
            assert!(
                local_row["query"].as_str() == Some(query.as_str()),
                "local snapshot query changed"
            );
        }
    }

    #[tokio::test]
    async fn bridge_collection_limits_and_offsets_are_honored() {
        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let bridge = write_private(&token_file);
        let app = configured(Some("bridge"), BIND, BIND, &token_file)
            .unwrap()
            .unwrap()
            .into_router(h.core.clone());
        let now = h.core.now();
        let items = ["aaaaaaaaaaa", "bbbbbbbbbbb"].map(|id| {
            h.core
                .video
                .insert_entry(&EntryRow::new(id, "360", "360", "manual", now))
                .unwrap();
            Item {
                video_id: id.into(),
                ..Item::default()
            }
        });
        let older = h
            .core
            .content
            .add_snapshot("home", None, None, 1, &items)
            .unwrap();
        let newer = h
            .core
            .content
            .add_snapshot("home", None, None, 2, &items)
            .unwrap();
        let details = format!("/api/feeds/{newer}");
        for (path, field, first, second) in [
            (
                "/api/entries?state=partial",
                "video_id",
                json!("aaaaaaaaaaa"),
                json!("bbbbbbbbbbb"),
            ),
            (
                "/api/library",
                "video_id",
                json!("aaaaaaaaaaa"),
                json!("bbbbbbbbbbb"),
            ),
            (
                "/api/jobs",
                "entry_id",
                json!("aaaaaaaaaaa.360"),
                json!("bbbbbbbbbbb.360"),
            ),
            ("/api/feeds?kind=home", "id", json!(newer), json!(older)),
            (
                "/api/feeds/latest?kind=home",
                "video_id",
                json!("aaaaaaaaaaa"),
                json!("bbbbbbbbbbb"),
            ),
            (
                details.as_str(),
                "video_id",
                json!("aaaaaaaaaaa"),
                json!("bbbbbbbbbbb"),
            ),
        ] {
            let separator = if path.contains('?') { '&' } else { '?' };
            for (offset, expected) in [(0, first), (1, second)] {
                let uri = format!("{path}{separator}limit=1&offset={offset}");
                let response = app
                    .clone()
                    .oneshot(req("GET", &uri, BIND, Some(&bridge)))
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK, "{uri}");
                assert_eq!(response.headers()["x-page-limit"], "1");
                assert_eq!(
                    response.headers()["x-page-offset"],
                    offset.to_string().as_str()
                );
                assert_eq!(
                    response
                        .headers()
                        .get("x-next-offset")
                        .map(|v| v.to_str().unwrap()),
                    (offset == 0).then_some("1")
                );
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                let view: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let rows = view
                    .as_array()
                    .or_else(|| view["items"].as_array())
                    .unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0][field], expected);
            }
        }
        for (query, limit) in [("", "200"), ("?limit=501", "500")] {
            let response = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/api/entries{query}"),
                    BIND,
                    Some(&bridge),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()["x-page-limit"], limit);
        }
        for query in [
            "limit=0",
            "limit=-1",
            "limit=1&limit=2",
            "offset=-1",
            "offset=1000001",
            "%6cimit=1",
        ] {
            let response = app
                .clone()
                .oneshot(req(
                    "GET",
                    &format!("/api/entries?{query}"),
                    BIND,
                    Some(&bridge),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let local = h.core.token();
        let response = crate::router(h.core.clone())
            .oneshot(req(
                "GET",
                "/api/entries?limit=1&offset=1",
                "127.0.0.1",
                Some(&local),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get("x-page-limit").is_none());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            serde_json::from_slice::<Vec<serde_json::Value>>(&bytes)
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn bridge_collection_pages_ignore_oversized_lookahead_metadata() {
        use muninn_core::{
            content::KIND_ITEM,
            library_links::{LinkInput, LinksImport},
        };

        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let bridge = write_private(&token_file);
        let app = configured(Some("bridge"), BIND, BIND, &token_file)
            .unwrap()
            .unwrap()
            .into_router(h.core.clone());
        let now = h.core.now();
        let first = "aaaaaaaaaaa";
        let second = "bbbbbbbbbbb";
        h.core
            .video
            .insert_entry(&EntryRow::new(first, "360", "360", "manual", now))
            .unwrap();
        h.core
            .video
            .insert_entry(&EntryRow::new(second, "360", "360", "manual", now))
            .unwrap();
        h.core
            .content
            .put_json(KIND_ITEM, first, &json!({"title": "Healthy"}), None, now)
            .unwrap();

        let check_page = |path: &str, expected: &'static str| {
            let separator = if path.contains('?') { '&' } else { '?' };
            let healthy = req(
                "GET",
                &format!("{path}{separator}limit=1"),
                BIND,
                Some(&bridge),
            );
            let oversized = req(
                "GET",
                &format!("{path}{separator}limit=1&offset=1"),
                BIND,
                Some(&bridge),
            );
            let app = app.clone();
            async move {
                let page = app.clone().oneshot(healthy).await.unwrap();
                assert_eq!(page.status(), StatusCode::OK);
                assert_eq!(page.headers()["x-next-offset"], "1");
                let bytes = page.into_body().collect().await.unwrap().to_bytes();
                let rows: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0]["video_id"], expected);
                assert_eq!(rows[0]["title"], "Healthy");
                let next = app.oneshot(oversized).await.unwrap();
                assert_eq!(next.status(), StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(next.headers()[header::RETRY_AFTER], "2");
            }
        };
        for compressed in [false, true] {
            if compressed {
                // The BLOB fits; the inflated JSON exceeds the decode ceiling.
                h.core
                    .content
                    .put_json(
                        KIND_ITEM,
                        second,
                        &json!({"title": "x".repeat(5 * 1024 * 1024)}),
                        None,
                        now,
                    )
                    .unwrap();
            } else {
                h.core
                    .content
                    .put_raw(KIND_ITEM, second, &vec![b'x'; 1024 * 1024 + 1], None, now)
                    .unwrap();
            }
            for path in ["/api/entries", "/api/entries?state=partial", "/api/library"] {
                check_page(path, first).await;
            }
        }

        // Also cover a saved-only lookahead after the last cached entry.
        h.core.video.delete_entry(&format!("{second}.360")).unwrap();
        h.core
            .import_links(LinksImport {
                items: vec![LinkInput::Url(format!(
                    "https://www.youtube.com/watch?v={second}"
                ))],
                collection: "Saved".into(),
                dry_run: false,
            })
            .unwrap();
        check_page("/api/library", first).await;
    }

    #[tokio::test]
    async fn bridge_projects_success_bodies_without_changing_local_views() {
        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let bridge = write_private(&token_file);
        let local = h.core.token();
        let app = configured(Some("bridge"), BIND, BIND, &token_file)
            .unwrap()
            .unwrap()
            .into_router(h.core.clone());
        let local_app = crate::router(h.core.clone());

        let mut entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", h.core.now());
        entry.status = STATUS_FAILED.into();
        let diagnostic = format!("fixture stderr containing {local}");
        entry.error = Some(diagnostic.clone());
        h.core.video.insert_entry(&entry).unwrap();
        let raw_source =
            format!("https://{local}:{bridge}@www.youtube.com/results?auth={local}#{bridge}");
        let raw_thumbnail = format!("https://i.ytimg.com/example.jpg?signature={bridge}");
        let id = h
            .core
            .content
            .add_snapshot(
                "search",
                Some(&raw_source),
                Some("display term"),
                h.core.now(),
                &[Item {
                    video_id: entry.video_id.clone(),
                    title: "A video".into(),
                    thumbnail: Some(raw_thumbnail.clone()),
                    ..Item::default()
                }],
            )
            .unwrap();
        let entry_path = format!("/api/entries/{}", entry.id);
        let feed_path = format!("/api/feeds/{id}");
        for (path, key, expected_id) in [
            ("/api/entries", "id", entry.id.as_str()),
            (entry_path.as_str(), "id", entry.id.as_str()),
            ("/api/jobs", "entry_id", entry.id.as_str()),
        ] {
            let response = app
                .clone()
                .oneshot(req("GET", path, BIND, Some(&bridge)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_not_exposed(&bytes, &[&local, &bridge]);
            let view: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let row = if view.is_array() { &view[0] } else { &view };
            assert_eq!(row[key].as_str(), Some(expected_id));
            assert_eq!(row["status"], STATUS_FAILED);
            assert!(row.get("error").is_none());
            assert!(row.get("stderr").is_none());

            let response = local_app
                .clone()
                .oneshot(req("GET", path, "127.0.0.1", Some(&local)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let local_bytes = response.into_body().collect().await.unwrap().to_bytes();
            let local_view: serde_json::Value = serde_json::from_slice(&local_bytes).unwrap();
            let local_row = if local_view.is_array() {
                &local_view[0]
            } else {
                &local_view
            };
            assert!(
                local_row["error"].as_str() == Some(diagnostic.as_str()),
                "local diagnostics changed"
            );

            let head = app
                .clone()
                .oneshot(req("HEAD", path, BIND, Some(&bridge)))
                .await
                .unwrap();
            assert_eq!(head.status(), StatusCode::OK);
            assert_eq!(
                head.headers()[header::CONTENT_LENGTH],
                bytes.len().to_string().as_str()
            );
            assert!(head
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty());
        }
        for path in [
            "/api/feeds",
            "/api/feeds/latest?kind=search",
            feed_path.as_str(),
        ] {
            let response = app
                .clone()
                .oneshot(req("GET", path, BIND, Some(&bridge)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_not_exposed(&bytes, &[&local, &bridge]);
            let view: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let row = if view.is_array() { &view[0] } else { &view };
            assert_eq!(row["id"], id);
            assert_eq!(row["source_url"], "https://www.youtube.com/results");
            assert_eq!(row.get("query"), Some(&serde_json::Value::Null));
            if !view.is_array() {
                assert_eq!(row["items"][0]["thumbnail"], "/thumb/aaaaaaaaaaa");
                assert_eq!(
                    row["items"][0]["source_url"],
                    "https://www.youtube.com/watch?v=aaaaaaaaaaa"
                );
            }

            let response = local_app
                .clone()
                .oneshot(req("GET", path, "127.0.0.1", Some(&local)))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let local_bytes = response.into_body().collect().await.unwrap().to_bytes();
            let local_view: serde_json::Value = serde_json::from_slice(&local_bytes).unwrap();
            let local_row = if local_view.is_array() {
                &local_view[0]
            } else {
                &local_view
            };
            assert!(
                local_row["source_url"].as_str() == Some(raw_source.as_str()),
                "local source URL changed"
            );
            assert_eq!(local_row["query"], "display term");
            if !local_view.is_array() {
                assert!(
                    local_row["items"][0]["thumbnail"].as_str() == Some(raw_thumbnail.as_str()),
                    "local thumbnail URL changed"
                );
            }
        }

        let promote_path = format!("{entry_path}/promote");
        let promoted = app
            .clone()
            .oneshot(req("POST", &promote_path, BIND, Some(&bridge)))
            .await
            .unwrap();
        assert_eq!(promoted.status(), StatusCode::OK);
        let bytes = promoted.into_body().collect().await.unwrap().to_bytes();
        assert_not_exposed(&bytes, &[&local, &bridge]);
        let promoted: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(promoted["entry"]["protected"], true);
        assert!(promoted["entry"].get("error").is_none());

        let mut cache = req("POST", "/api/cache", BIND, Some(&bridge));
        *cache.body_mut() =
            Body::from(r#"{"video_id":"bbbbbbbbbbb","quality":"360","protect":true}"#);
        let cached = app.oneshot(cache).await.unwrap();
        assert_eq!(cached.status(), StatusCode::OK);
        let bytes = cached.into_body().collect().await.unwrap().to_bytes();
        assert_not_exposed(&bytes, &[&local, &bridge]);
        let cached: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(cached["entry"]["video_id"], "bbbbbbbbbbb");
        assert!(cached["entry"].get("error").is_none());
    }

    fn exchange(addr: SocketAddr, request: &str) -> Vec<u8> {
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        response
    }

    fn wire_request(
        method: &str,
        uri: &str,
        host: &str,
        token: Option<&str>,
        fields: &str,
    ) -> String {
        let auth = token.map_or(String::new(), |token| {
            format!("Authorization: Bearer {token}\r\n")
        });
        format!(
            "{method} {uri} HTTP/1.1\r\nHost: {host}\r\n{auth}{fields}Connection: close\r\n\r\n"
        )
    }

    fn split_wire(response: &[u8]) -> (&str, &[u8]) {
        let boundary = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (
            std::str::from_utf8(&response[..boundary]).unwrap(),
            &response[boundary + 4..],
        )
    }

    fn assert_not_exposed(response: &[u8], secrets: &[&str]) {
        let text = String::from_utf8_lossy(response);
        assert!(
            secrets.iter().all(|secret| !text.contains(*secret)),
            "credential escaped bridge"
        );
    }

    #[test]
    fn bridge_reuses_desktop_core_without_changing_local_service() {
        let dir = tempfile::tempdir().unwrap();
        struct NoNetwork;
        impl muninn_core::ytdlp::Fetcher for NoNetwork {
            fn get(&self, _: &str, _: u64) -> muninn_core::Result<Vec<u8>> {
                Err(muninn_core::Error::other("network disabled in socket test"))
            }
        }
        let reader: muninn_core::youtube_session::CookieReader = Arc::new(|| Ok(Vec::new()));
        let service = crate::Service::start(
            CoreConfig {
                data_dir: dir.path().into(),
                tool_dirs: Some(vec![]),
                fetcher: Some(Arc::new(NoNetwork)),
                youtube_cookie_reader: Some(reader.clone()),
                ..CoreConfig::default()
            },
            0,
        )
        .unwrap();
        let token_file = dir.path().join("bridge");
        let bridge_token = write_private(&token_file);
        let local_token = service.core.token();
        let bridge = || {
            configured(Some("bridge"), BIND, BIND, &token_file)
                .unwrap()
                .unwrap()
        };
        let discovery = dir.path().join("service.json");
        let before = fs::read(&discovery).unwrap();
        let proxy = service
            .proxy
            .as_ref()
            .expect("capture proxy must start")
            .addr;
        let deadlines = (
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(10),
        );
        let test_addr = "127.0.0.1:0".parse().unwrap();
        let symlink_path = dir.path().join("bridge-link");
        symlink(&token_file, &symlink_path).unwrap();
        let linked_bridge = || {
            configured(Some("bridge"), BIND, BIND, &symlink_path)
                .unwrap()
                .unwrap()
        };
        assert_eq!(
            linked_bridge().start_on_test_socket(test_addr, &service, deadlines),
            Err("missing or invalid private credential")
        );
        let linked_app = linked_bridge().into_router(service.core.clone());
        let response = service
            ._runtime
            .block_on(linked_app.oneshot(req("GET", "/api/session", BIND, Some(&bridge_token))))
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        fs::set_permissions(&token_file, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            bridge().start_on_test_socket(test_addr, &service, deadlines),
            Err("missing or invalid private credential")
        );
        fs::set_permissions(&token_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            bridge().start_on_test_socket(service.addr, &service, deadlines),
            Err("could not open configured socket")
        );
        let core_token_file = dir.path().join("core-token-copy");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&core_token_file)
            .unwrap();
        writeln!(file, "{local_token}").unwrap();
        drop(file);
        let core_token_bridge = configured(Some("bridge"), BIND, BIND, &core_token_file)
            .unwrap()
            .unwrap();
        assert_eq!(
            core_token_bridge.start_on_test_socket(test_addr, &service, deadlines),
            Err("missing or invalid private credential")
        );
        let local_host = service.addr.to_string();
        let local_request =
            wire_request("GET", "/api/entries", &local_host, Some(&local_token), "");
        assert!(split_wire(&exchange(service.addr, &local_request))
            .0
            .starts_with("HTTP/1.1 200 "));
        let proxy_request = wire_request(
            "GET",
            &format!("http://{local_host}/api/entries"),
            &local_host,
            Some(&local_token),
            "",
        );
        assert!(split_wire(&exchange(proxy, &proxy_request))
            .0
            .starts_with("HTTP/1.1 200 "));
        let wrong_local = wire_request("GET", "/api/entries", &local_host, Some(&bridge_token), "");
        assert!(split_wire(&exchange(service.addr, &wrong_local))
            .0
            .starts_with("HTTP/1.1 401 "));

        let remote_addr = bridge()
            .start_on_test_socket(test_addr, &service, deadlines)
            .unwrap();
        assert_ne!(remote_addr, service.addr);
        assert_ne!(remote_addr, proxy);
        let unauthenticated = wire_request("GET", "/api/entries", BIND, None, "");
        assert!(split_wire(&exchange(remote_addr, &unauthenticated))
            .0
            .starts_with("HTTP/1.1 401 "));

        let mut entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", service.core.now());
        let data = b"completed video fixture";
        let path = service.core.paths.video_dir.join("aaaaaaaaaaa.360.mp4");
        fs::write(&path, data).unwrap();
        entry.file_path = Some(path.display().to_string());
        entry.status = STATUS_COMPLETE.into();
        entry.size_bytes = data.len() as u64;
        entry.ext = Some("mp4".into());
        service.core.video.insert_entry(&entry).unwrap();
        let list = wire_request("GET", "/api/entries", BIND, Some(&bridge_token), "");
        let response = exchange(remote_addr, &list);
        assert_not_exposed(&response, &[&local_token, &bridge_token]);
        let (headers, body) = split_wire(&response);
        assert!(headers.starts_with("HTTP/1.1 200 "));
        let local_response = exchange(service.addr, &local_request);
        let mut local_entries: serde_json::Value =
            serde_json::from_slice(split_wire(&local_response).1).unwrap();
        assert!(local_entries[0]
            .as_object_mut()
            .unwrap()
            .remove("error")
            .is_some());
        local_entries[0]["source_url"] = json!("https://www.youtube.com/watch?v=aaaaaaaaaaa");
        let entries: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert!(entries == local_entries, "local and remote must see the same seeded data apart from diagnostics and canonical source URL");
        assert_eq!(entries[0]["id"].as_str(), Some(entry.id.as_str()));
        let head = wire_request("HEAD", "/api/entries", BIND, Some(&bridge_token), "");
        let head = exchange(remote_addr, &head);
        let (head_headers, head_body) = split_wire(&head);
        assert!(head_headers.starts_with("HTTP/1.1 200 "));
        let head_headers = head_headers.to_ascii_lowercase();
        let expected_length = format!("content-length: {}", body.len());
        assert!(head_headers
            .lines()
            .any(|line| line == expected_length.as_str()));
        assert!(head_body.is_empty());
        let media = format!("/media/{}", entry.id);
        assert!(
            entries[0]["media_url"].as_str() == Some(media.as_str()),
            "media URL must be a bare path"
        );
        let get_media = wire_request(
            "GET",
            &media,
            BIND,
            Some(&bridge_token),
            "Range: bytes=0-8\r\n",
        );
        let response = exchange(remote_addr, &get_media);
        assert_not_exposed(&response, &[&local_token, &bridge_token]);
        let (headers, body) = split_wire(&response);
        assert!(headers.starts_with("HTTP/1.1 206 "));
        assert!(headers
            .to_ascii_lowercase()
            .contains("content-range: bytes 0-8/"));
        assert!(!headers.to_ascii_lowercase().contains("location:"));
        assert_eq!(body, &data[..9]);
        assert!(split_wire(&exchange(proxy, &proxy_request))
            .0
            .starts_with("HTTP/1.1 200 "));
        assert_eq!(service.core.port(), service.addr.port());
        assert!(
            fs::read(discovery).unwrap() == before,
            "discovery must be unchanged"
        );
        assert!(service.core.check_token(&local_token));
        assert!(Arc::ptr_eq(
            service
                .core
                .youtube_cookie_reader
                .read()
                .unwrap()
                .as_ref()
                .unwrap(),
            &reader
        ));

        // The socket layer rejects incomplete headers without reaching the router.
        let mut slow = TcpStream::connect(remote_addr).unwrap();
        slow.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        slow.write_all(b"GET /api/entries HTTP/1.1\r\nHost: ")
            .unwrap();
        let mut response = Vec::new();
        match slow.read_to_end(&mut response) {
            Ok(_) => assert!(response.is_empty() || response.starts_with(b"HTTP/1.1 408 ")),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset),
        }
        let fields = "Content-Type: application/json\r\nContent-Length: 100\r\n";
        let unauthenticated = wire_request("POST", "/api/cache", BIND, None, fields);
        let response = exchange(remote_addr, &unauthenticated);
        assert!(split_wire(&response).0.starts_with("HTTP/1.1 401 "));
        let partial = wire_request("POST", "/api/cache", BIND, Some(&bridge_token), fields);
        let response = exchange(remote_addr, &(partial + "{"));
        assert!(split_wire(&response).0.starts_with("HTTP/1.1 408 "));
    }
}

#[tokio::test]
async fn non_watch_projection_keeps_local_links_and_hides_native_diagnostics() {
    use muninn_core::{
        model::{FeedIngest, Item, VideoIngest},
        videodb::{EntryRow, STATUS_FAILED},
    };
    let h = harness();
    let cookie = h.login().await;
    let mut settings = h.core.video.settings();
    settings.offline_mode = true;
    h.core.apply_settings(&settings).unwrap();
    let card = Item {
        video_id: "bbbbbbbbbbb".into(),
        title: format!("Related: {PRIVATE_URL}/card-title"),
        channel: Some("Channel at www.upstream.invalid/card-channel".into()),
        thumbnail: Some(format!("{PRIVATE_URL}/related")),
        ..Default::default()
    };
    h.core
        .ingest_video(VideoIngest {
            video_id: "aaaaaaaaaaa".into(),
            title: format!("Video: {PRIVATE_URL}/title"),
            channel: Some("Creator at //upstream.invalid/channel".into()),
            thumbnail: Some(format!("{PRIVATE_URL}/metadata")),
            related: vec![card.clone()],
            description: Some(format!("See {PRIVATE_URL}/description")),
            ..Default::default()
        })
        .unwrap();
    h.core
        .content
        .put_json(
            muninn_core::content::KIND_COMMENTS,
            "aaaaaaaaaaa",
            &json!({"comments":[
                {"author": "Fixture author", "text": "My 12-oz headset", "likes": 1,
                    "published_text": "2 days ago", "id": "upstream-comment"},
                {"text":format!("See {PRIVATE_URL}/comment")},
                {"text": "A reply", "is_reply": true}
            ]}),
            None,
            h.core.now(),
        )
        .unwrap();
    h.core
        .ingest_feed(FeedIngest {
            kind: "home".into(),
            source_url: Some(format!("{PRIVATE_URL}/feed")),
            query: Some(format!("Looking for {PRIVATE_URL}/query")),
            items: vec![card],
            ..Default::default()
        })
        .unwrap();
    let diagnostic = format!(
        "{PRIVATE_DIAGNOSTIC} at {}",
        h.core.paths.data_dir.display()
    );
    let mut entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", 1);
    entry.status = STATUS_FAILED.into();
    entry.error = Some(diagnostic.clone());
    h.core.video.insert_entry(&entry).unwrap();

    let (_, bytes) = private_body(
        &h,
        request("GET", "/api/video/aaaaaaaaaaa", Some(&cookie), ""),
        StatusCode::OK,
    )
    .await;
    let detail: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(detail["meta"].get("description").is_none());
    assert_eq!(
        detail["comments"]["comments"],
        json!([
            {"author": "Fixture author", "text": "My 12-oz headset", "likes": 1,
                "published_text": "2 days ago"},
            {"author": null, "text": "[link omitted]", "likes": null, "published_text": null}
        ])
    );
    for (item, expected) in [
        (&detail["meta"], "/thumb/aaaaaaaaaaa"),
        (&detail["related"][0], "/thumb/bbbbbbbbbbb"),
        (&detail["meta"]["related"][0], "/thumb/bbbbbbbbbbb"),
    ] {
        assert!(item.get("thumbnail").is_none());
        assert_eq!(item["title"], "[link omitted]");
        assert_eq!(item["channel"], "[link omitted]");
        assert_eq!(item["thumb_url"], expected);
    }
    assert_eq!(detail["entries"][0]["media_url"], "/media/aaaaaaaaaaa.360");
    assert_eq!(
        detail["entries"][0]["error"],
        "Download details unavailable"
    );
    for path in ["/api/library", "/api/entries", "/api/jobs"] {
        let (_, bytes) =
            private_body(&h, request("GET", path, Some(&cookie), ""), StatusCode::OK).await;
        let list: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(list[0]["error"], "Download details unavailable");
    }
    let (_, bytes) = private_body(
        &h,
        request("GET", "/api/feeds", Some(&cookie), ""),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()[0]["query"],
        "[link omitted]"
    );
    let (_, bytes) = private_body(
        &h,
        request("GET", "/api/feeds/latest", Some(&cookie), ""),
        StatusCode::OK,
    )
    .await;
    let feed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(feed.get("source_url").is_none());
    assert_eq!(feed["query"], "[link omitted]");
    assert_eq!(feed["items"][0]["title"], "[link omitted]");
    assert_eq!(feed["items"][0]["channel"], "[link omitted]");
    assert_eq!(feed["items"][0]["thumb_url"], "/thumb/bbbbbbbbbbb");
    let (headers, body) = private_body(
        &h,
        request("HEAD", "/api/video/aaaaaaaaaaa", Some(&cookie), ""),
        StatusCode::OK,
    )
    .await;
    assert_eq!(headers[header::CONTENT_TYPE], "application/json");
    assert!(body.is_empty());

    let (_, bad) = private_body(
        &h,
        request(
            "POST",
            "/api/cache",
            Some(&cookie),
            &json!({"video_id":"aaaaaaaaaaa", "quality":diagnostic}).to_string(),
        ),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bad).unwrap()["error"],
        "Invalid request"
    );
    let missing = format!("/api/feeds/latest?kind={PRIVATE_DIAGNOSTIC}");
    private_body(
        &h,
        request("GET", &missing, Some(&cookie), ""),
        StatusCode::NOT_FOUND,
    )
    .await;

    // Projection does not mutate the underlying desktop representation.
    let native = h.core.video_detail("aaaaaaaaaaa").unwrap();
    assert!(native["meta"]["title"]
        .as_str()
        .is_some_and(|text| text.contains(PRIVATE_URL)));
    assert!(native["meta"]["channel"]
        .as_str()
        .is_some_and(|text| text.contains("//upstream.invalid")));
    assert!(native["meta"]["thumbnail"]
        .as_str()
        .is_some_and(|url| url.starts_with(PRIVATE_URL)));
    assert!(native["meta"]["description"]
        .as_str()
        .is_some_and(|text| text.contains(PRIVATE_URL)));
    assert!(native["comments"]["comments"][1]["text"]
        .as_str()
        .is_some_and(|text| text.contains(PRIVATE_URL)));
    assert!(native["entries"][0]["error"]
        .as_str()
        .is_some_and(|text| text.contains(PRIVATE_DIAGNOSTIC)));
    let native_feed = h
        .core
        .feed_view(h.core.content.latest_snapshot("home").unwrap().unwrap());
    assert!(native_feed["query"]
        .as_str()
        .is_some_and(|text| text.contains(PRIVATE_URL)));
    assert!(native_feed["items"][0]["title"]
        .as_str()
        .is_some_and(|text| text.contains(PRIVATE_URL)));
    assert!(native_feed["items"][0]["channel"]
        .as_str()
        .is_some_and(|text| text.contains("www.upstream.invalid")));
}

#[tokio::test]
async fn non_watch_projection_redacts_paths_and_bare_urls_in_display_fields() {
    use muninn_core::{
        model::{FeedIngest, Item, VideoIngest},
        videodb::EntryRow,
    };

    let h = harness();
    let cookie = h.login().await;
    let id = "aaaaaaaaaaa";
    let entry = EntryRow::new(id, "360", "360", "manual", 1);
    h.core.video.insert_entry(&entry).unwrap();
    let get = |path| request("GET", path, Some(&cookie), "");
    for (text, expected) in [
        ("Open (/var/lib/muninn/private.mp4)", "[link omitted]"),
        ("Open ~/Videos/private.mp4", "[link omitted]"),
        (r"Open C:\Users\Private\video.mp4", "[link omitted]"),
        ("Open C:private.mp4", "[link omitted]"),
        ("Open d:private", "[link omitted]"),
        (r"Open C:\x", "[link omitted]"),
        ("Open C:/x", "[link omitted]"),
        ("Watch youtube.com/watch?v=abcdefghijk", "[link omitted]"),
        ("Watch (YOUTU.BE/abcdefghijk)", "[link omitted]"),
        ("Watch videos.example/search?q=birds", "[link omitted]"),
        ("Open file:/var/lib/muninn/private.mp4", "[link omitted]"),
        ("Open cache/videos/private.mp4", "[link omitted]"),
        ("Open ./x/y", "[link omitted]"),
        ("Open ../x", "[link omitted]"),
        (r"Open cache\videos\private.mp4", "[link omitted]"),
        ("Watch 192.0.2.10/private?q=example", "[link omitted]"),
        ("Watch 192.0.2.10?preview", "[link omitted]"),
        ("Watch [2001:db8::1]:8080", "[link omitted]"),
        ("Watch cache.edge7?preview", "[link omitted]"),
        ("Watch localhost:8080?preview", "[link omitted]"),
        ("Watch localhost", "[link omitted]"),
        ("Watch previewbox:8080", "[link omitted]"),
        ("Watch previewbox?preview", "[link omitted]"),
        ("Watch previewbox?", "[link omitted]"),
        ("Watch preview.example:8080", "[link omitted]"),
        ("Open cdn2.example", "[link omitted]"),
        ("/thumb/aaaaaaaaaaa", "[link omitted]"),
        ("/media/aaaaaaaaaaa.360", "[link omitted]"),
        ("Ordinary title: version 1.2", "Ordinary title: version 1.2"),
    ] {
        h.core
            .ingest_video(VideoIngest {
                video_id: id.into(),
                title: text.into(),
                channel: Some(text.into()),
                published_text: Some(text.into()),
                description: Some(text.into()),
                ..Default::default()
            })
            .unwrap();
        h.core
            .content
            .put_json(
                muninn_core::content::KIND_COMMENTS,
                id,
                &json!({"comments":[{"text":text}]}),
                None,
                h.core.now(),
            )
            .unwrap();
        h.core
            .ingest_feed(FeedIngest {
                kind: "home".into(),
                query: Some(text.into()),
                items: vec![Item {
                    video_id: id.into(),
                    title: text.into(),
                    channel: Some(text.into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .unwrap();

        let (_, bytes) = private_body(&h, get("/api/video/aaaaaaaaaaa"), StatusCode::OK).await;
        let detail: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(detail["meta"]["title"], expected, "video title: {text}");
        assert_eq!(detail["meta"]["channel"], expected, "video channel: {text}");
        assert_eq!(
            detail["meta"]["published_text"], expected,
            "video publication: {text}"
        );
        assert_eq!(detail["meta"]["thumb_url"], "/thumb/aaaaaaaaaaa");
        assert_eq!(
            detail["entries"][0]["title"], expected,
            "entry title: {text}"
        );
        assert_eq!(detail["entries"][0]["id"], entry.id.as_str());
        assert_eq!(detail["entries"][0]["thumb_url"], "/thumb/aaaaaaaaaaa");
        assert_eq!(detail["entries"][0]["media_url"], "/media/aaaaaaaaaaa.360");
        assert!(detail["meta"].get("description").is_none());
        assert_eq!(detail["comments"]["comments"][0]["text"], expected);

        let (_, bytes) = private_body(&h, get("/api/feeds/latest"), StatusCode::OK).await;
        let feed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(feed["query"], expected, "feed query: {text}");
        assert_eq!(feed["items"][0]["title"], expected, "feed title: {text}");
        assert_eq!(
            feed["items"][0]["channel"], expected,
            "feed channel: {text}"
        );
        assert_eq!(feed["items"][0]["thumb_url"], "/thumb/aaaaaaaaaaa");
    }
}

#[cfg(unix)]
fn playback_probe_harness() -> Harness {
    use std::os::unix::fs::PermissionsExt;
    static SCRIPTS: Mutex<()> = Mutex::new(());
    let _serial = SCRIPTS.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tools");
    std::fs::create_dir(&bin).unwrap();
    let ffmpeg = bin.join("ffmpeg");
    std::fs::write(
        &ffmpeg,
        r#"#!/bin/sh
if [ "$1" = -version ]; then echo 'ffmpeg fixture'; exit 0; fi
while [ "$#" -gt 1 ] && [ "$1" != -i ]; do shift; done
case "$(cat "$2")" in
    'fixture media'|'broken media')
        echo '  Duration: 00:02:00.00, start: 0.000000' >&2
        echo '  Stream #0:0: Video: h264, yuv420p, 640x360' >&2
        if [ "$(cat "$2")" = 'fixture media' ]; then
            echo 'out_time_us=750000' >&2
            exit 0
        fi
        ;;
    'duration only') echo '  Duration: 00:02:00.00, start: 0.000000' >&2; exit 0 ;;
esac
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
    harness_with_tools(dir, vec![bin])
}

#[tokio::test]
async fn playback_ingest_rejects_bad_reports_before_mutating_state() {
    use muninn_core::videodb::{EntryRow, STATUS_COMPLETE};
    #[cfg(unix)]
    let h = playback_probe_harness();
    #[cfg(not(unix))]
    let h = harness();
    let cookie = h.login().await;
    let mut settings = h.core.video.settings();
    settings.auto_prefetch = false;
    h.core.apply_settings(&settings).unwrap();
    let mut entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", 1);
    let path = h.core.paths.video_dir.join("aaaaaaaaaaa.360.mp4");
    std::fs::write(&path, b"fixture media").unwrap();
    entry.status = STATUS_COMPLETE.into();
    entry.file_path = Some(path.display().to_string());
    entry.duration_seconds = Some(120);
    h.core.video.insert_entry(&entry).unwrap();
    h.core
        .video
        .insert_entry(&EntryRow::new("bbbbbbbbbbb", "360", "360", "manual", 1))
        .unwrap();

    #[cfg(not(unix))]
    {
        std::fs::remove_file(path).unwrap();
        playback_stream_fixture(&h, &entry.id, Some(120.0), 120.0);
    }

    let post = |body: &str| request("POST", "/api/ingest/playback", Some(&cookie), body);
    for body in [
        r#"{"video_id":"../bad","position_seconds":1}"#,
        r#"{"video_id":"aaaaaaaaaaa","position_seconds":-1}"#,
        r#"{"video_id":"aaaaaaaaaaa","position_seconds":1e999}"#,
        r#"{"video_id":"aaaaaaaaaaa","position_seconds":86401}"#,
        r#"{"video_id":"aaaaaaaaaaa","position_seconds":1,"duration_seconds":0}"#,
        r#"{"video_id":"aaaaaaaaaaa","position_seconds":1,"duration_seconds":86401}"#,
        r#"{"video_id":"aaaaaaaaaaa","position_seconds":123,"duration_seconds":120,"ended":true}"#,
        r#"{"video_id":"aaaaaaaaaaa","position_seconds":123,"duration_seconds":180}"#,
        r#"{"video_id":"aaaaaaaaaaa","position_seconds":1,"watch_height":4321}"#,
    ] {
        private_body(&h, post(body), StatusCode::BAD_REQUEST).await;
    }
    for id in ["bbbbbbbbbbb", "ccccccccccc"] {
        let report = json!({"video_id":id,"position_seconds":100,"duration_seconds":100,"started":true,"paused":true});
        private_body(&h, post(&report.to_string()), StatusCode::CONFLICT).await;
        assert!(h.core.content.get_progress(id).unwrap().is_none());
        assert!(!h.core.playback_active(id));
    }
    assert!(h
        .core
        .content
        .get_progress("aaaaaaaaaaa")
        .unwrap()
        .is_none());
    assert!(!h.core.playback_active("aaaaaaaaaaa"));
    assert_eq!(h.core.cleanup_preview().unwrap(), json!([]));
    assert_eq!(h.core.video.list_entries().unwrap().len(), 2);

    let (_, bytes) = private_body(&h, post(r#"{"video_id":"aaaaaaaaaaa","position_seconds":5,"duration_seconds":5,"paused":true,"watch_height":0}"#), StatusCode::OK).await;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["first_play"],
        true
    );
    assert_eq!(
        h.core.cleanup_preview().unwrap(),
        json!([]),
        "the client cannot override the known duration"
    );
    assert!(h.core.playback_active("aaaaaaaaaaa"));
    private_body(&h, post(r#"{"video_id":"aaaaaaaaaaa","position_seconds":121,"duration_seconds":120,"watch_height":720,"ended":true}"#), StatusCode::OK).await;
    let progress = h.core.content.get_progress("aaaaaaaaaaa").unwrap().unwrap();
    assert_eq!(progress.position_seconds, 120.0);
    assert_eq!(progress.watch_height, Some(720));
    assert!(!h.core.playback_active("aaaaaaaaaaa"));
    #[cfg(unix)]
    assert_eq!(
        h.core.cleanup_preview().unwrap()[0]["entry_id"],
        entry.id.as_str()
    );
    #[cfg(not(unix))]
    assert_eq!(
        h.core.cleanup_preview().unwrap(),
        json!([]),
        "the HLS fixture cannot authorize cleanup"
    );
}

fn playback_stream_fixture(
    h: &Harness,
    entry_id: &str,
    duration: Option<f64>,
    first_segment: f64,
) -> Arc<muninn_core::stream::StreamJob> {
    use muninn_core::stream::{StreamJob, StreamState};
    let (id, _) = entry_id.split_once('.').unwrap();
    let dir = h.core.paths.cache_dir.join(entry_id);
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("init.mp4"), b"init").unwrap();
    std::fs::write(dir.join("seg_00000.m4s"), b"published").unwrap();
    std::fs::write(
        dir.join("index.m3u8"),
        format!(
            r#"#EXTM3U
#EXT-X-MAP:URI="init.mp4"
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:20
#EXT-X-MEDIA-SEQUENCE:0
#EXT-X-PLAYLIST-TYPE:EVENT
#EXT-X-INDEPENDENT-SEGMENTS
#EXTINF:{first_segment},
seg_00000.m4s
#EXTINF:17.5,
seg_00001.m4s
"#
        ),
    )
    .unwrap();
    let job = Arc::new(StreamJob {
        video_id: id.into(),
        hls_dir: dir,
        state: Mutex::new(StreamState {
            phase: "caching".into(),
            entry_id: entry_id.into(),
            duration_seconds: duration,
            ..Default::default()
        }),
    });
    h.core
        .streams
        .jobs
        .lock()
        .unwrap()
        .insert(id.into(), job.clone());
    job
}

#[tokio::test]
async fn playback_ingest_limits_stream_progress_to_published_segments() {
    use muninn_core::eviction::{classify, Class};
    use muninn_core::videodb::{EntryRow, STATUS_DOWNLOADING};
    let h = harness();
    let cookie = h.login().await;
    let id = "aaaaaaaaaaa";
    let post = |position, duration, ended| {
        request("POST", "/api/ingest/playback", Some(&cookie),
        &json!({"video_id":id,"position_seconds":position,"duration_seconds":duration,"ended":ended,"paused":true}).to_string())
    };
    let mut entry = EntryRow::new(id, "360", "360", "play", 1);
    entry.status = STATUS_DOWNLOADING.into();
    h.core.video.insert_entry(&entry).unwrap();
    let job = playback_stream_fixture(&h, &entry.id, Some(20.0), 2.5);
    let init = job.hls_dir.join("init.mp4");
    std::fs::write(&init, b"").unwrap();
    private_body(&h, post(1.0, 20.0, false), StatusCode::CONFLICT).await;
    std::fs::write(&init, b"init").unwrap();
    std::fs::write(job.hls_dir.join("seg_00002.m4s"), b"not advertised").unwrap();
    private_body(&h, post(20.0, 20.0, false), StatusCode::BAD_REQUEST).await;
    std::fs::write(job.hls_dir.join("seg_00001.m4s"), b"").unwrap();
    private_body(&h, post(20.0, 20.0, true), StatusCode::BAD_REQUEST).await;
    assert!(h.core.content.get_progress(id).unwrap().is_none());
    assert_eq!(h.core.cleanup_preview().unwrap(), json!([]));
    assert!(!h.core.playback_active(id));
    private_body(&h, post(4.0, 4.0, false), StatusCode::OK).await;
    let progress = h.core.content.get_progress(id).unwrap().unwrap();
    assert_eq!(
        progress.position_seconds, 2.5,
        "tolerance must not extend persisted progress"
    );
    assert_eq!(progress.duration_seconds, Some(20.0));
    assert_eq!(h.core.cleanup_preview().unwrap(), json!([]));

    std::fs::write(job.hls_dir.join("seg_00001.m4s"), b"now published").unwrap();
    for (phase, ended) in [("caching", false), ("caching", true), ("done", true)] {
        job.state.lock().unwrap().phase = phase.into();
        private_body(&h, post(19.5, 20.0, ended), StatusCode::OK).await;
        let progress = h.core.content.get_progress(id).unwrap().unwrap();
        assert_eq!(progress.position_seconds, 19.5);
        assert_eq!(progress.duration_seconds, Some(20.0));
        assert_eq!(h.core.playback_active(id), !ended);
        assert!(
            h.core.video.kv_get("completed").unwrap().is_none(),
            "playlist timing cannot mark playback complete"
        );
        assert_eq!(
            h.core.cleanup_preview().unwrap(),
            json!([]),
            "text in a segment is not decoded media"
        );
    }

    // Download completion and a released lease make this row eligible for
    // eviction. The saved 19.5/20 resume point must not make it Watched.
    let now = h.core.now();
    h.core.video.complete_entry(&entry.id, 100, None).unwrap();
    let candidate = h
        .core
        .eviction_candidates()
        .into_iter()
        .find(|c| c.id == entry.id)
        .unwrap();
    assert!(candidate.complete && !candidate.active);
    assert_eq!(classify(&candidate, now), Some(Class::PartiallyWatched));
}

#[tokio::test]
async fn playback_ingest_never_completes_from_unverified_duration() {
    use muninn_core::videodb::STATUS_COMPLETE;
    #[cfg(unix)]
    let h = playback_probe_harness();
    #[cfg(not(unix))]
    let h = harness();
    let cookie = h.login().await;
    let id = "aaaaaaaaaaa";
    private_body(&h, request("POST", "/api/cache", Some(&cookie),
        r#"{"video_id":"aaaaaaaaaaa","quality":"360","title":"Seeded facts","duration_seconds":2}"#), StatusCode::OK).await;
    assert_eq!(h.core.facts_for(id).duration_seconds, Some(2));
    let entry = h.core.video.entries_for_video(id).unwrap().remove(0);
    assert_eq!(entry.duration_seconds, Some(2));
    let entry_id = entry.id;
    playback_stream_fixture(&h, &entry_id, None, 2.5);
    let post = || {
        request(
            "POST",
            "/api/ingest/playback",
            Some(&cookie),
            r#"{"video_id":"aaaaaaaaaaa","position_seconds":2,"duration_seconds":2,"ended":true}"#,
        )
    };
    private_body(&h, post(), StatusCode::OK).await;
    let progress = h.core.content.get_progress(id).unwrap().unwrap();
    assert_eq!(progress.position_seconds, 2.0);
    assert_eq!(progress.duration_seconds, None);
    assert_eq!(h.core.cleanup_preview().unwrap(), json!([]));

    let path = h.core.paths.video_dir.join("unverified.mp4");
    std::fs::write(&path, b"unprobeable fixture").unwrap();
    h.core
        .video
        .set_file(&entry_id, path.to_str().unwrap(), "mp4", None, None, false)
        .unwrap();
    h.core
        .video
        .set_status(&entry_id, STATUS_COMPLETE, None, h.core.now())
        .unwrap();
    h.core.set_now_for_tests(Some(progress.updated_at + 1000));
    let cached_post = || {
        request(
            "POST",
            "/api/ingest/playback",
            Some(&cookie),
            r#"{"video_id":"aaaaaaaaaaa","position_seconds":500,"duration_seconds":600,"started":true,"paused":true}"#,
        )
    };
    for invalid in [
        b"".as_slice(),
        b"unprobeable fixture".as_slice(),
        b"duration only".as_slice(),
        b"broken media".as_slice(),
    ] {
        std::fs::write(&path, invalid).unwrap();
        let (headers, _) = private_body(&h, cached_post(), StatusCode::SERVICE_UNAVAILABLE).await;
        assert_eq!(headers[header::RETRY_AFTER], "2");
        let unchanged = h.core.content.get_progress(id).unwrap().unwrap();
        assert_eq!(unchanged.position_seconds, 2.0);
        assert_eq!(unchanged.duration_seconds, None);
        assert_eq!(unchanged.updated_at, progress.updated_at);
        assert!(h
            .core
            .video
            .kv_get(&format!("started:{id}"))
            .unwrap()
            .is_none());
        assert!(!h.core.playback_active(id));
        assert_eq!(h.core.cleanup_preview().unwrap(), json!([]));
    }
}

#[tokio::test]
async fn web_watch_busy_overrides_old_failures_but_not_active_playback() {
    use muninn_core::stream::{StreamJob, StreamState};

    let h = harness();
    let cookie = h.login().await;
    let id = "tt_123456789012345";
    let terminal = Arc::new(StreamJob {
        video_id: id.into(),
        hls_dir: h.core.paths.cache_dir.join("old"),
        state: Mutex::new(StreamState {
            job_id: 1,
            phase: "failed".into(),
            reason: Some("helper_exit".into()),
            ..Default::default()
        }),
    });
    {
        let mut jobs = h.core.streams.jobs.lock().unwrap();
        jobs.insert(id.into(), terminal.clone());
        for n in 0..4 {
            let video_id = format!("active{n:05}");
            jobs.insert(
                video_id.clone(),
                Arc::new(StreamJob {
                    video_id,
                    hls_dir: h.core.paths.cache_dir.join("active"),
                    state: Mutex::new(StreamState {
                        phase: "caching".into(),
                        ..Default::default()
                    }),
                }),
            );
        }
    }
    let path = format!("/api/watch/{id}");
    let (headers, original) =
        private_body(&h, request("GET", &path, Some(&cookie), ""), StatusCode::OK).await;
    assert!(!headers.contains_key(header::RETRY_AFTER));
    assert_eq!(
        serde_json::from_slice::<Value>(&original).unwrap()["playback"]["reason"],
        "helper_exit"
    );

    for (phase, reason) in [("failed", "helper_exit"), ("canceled", "canceled")] {
        {
            let mut state = terminal.state.lock().unwrap();
            state.phase = phase.into();
            state.reason = Some(reason.into());
        }
        let native_before = h.core.watch_status(id);
        for method in ["POST", "GET", "HEAD"] {
            let (headers, bytes) = private_body(
                &h,
                request(method, &path, Some(&cookie), ""),
                StatusCode::OK,
            )
            .await;
            assert_eq!(headers[header::RETRY_AFTER], "2");
            if method == "HEAD" {
                assert!(bytes.is_empty());
                continue;
            }
            let status = serde_json::from_slice::<Value>(&bytes).unwrap();
            assert_eq!(status["playback"]["reason"], "busy");
            assert_eq!(status["playback"]["retryable"], true);
        }
        assert!(
            h.core.watch_status(id) == native_before,
            "web refusal changed native terminal status"
        );
    }

    // Poll while the refusal still exists: even the same job ID, if active,
    // must not be masked. A newer terminal job must likewise own its status.
    terminal.state.lock().unwrap().phase = "caching".into();
    let (headers, bytes) =
        private_body(&h, request("GET", &path, Some(&cookie), ""), StatusCode::OK).await;
    assert!(!headers.contains_key(header::RETRY_AFTER));
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["playback"]["phase"],
        "caching"
    );
    {
        let mut state = terminal.state.lock().unwrap();
        state.job_id += 1;
        state.phase = "failed".into();
        state.reason = Some("helper_exit".into());
    }
    let (headers, bytes) =
        private_body(&h, request("GET", &path, Some(&cookie), ""), StatusCode::OK).await;
    assert!(!headers.contains_key(header::RETRY_AFTER));
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["playback"]["reason"],
        "helper_exit"
    );
}

#[cfg(unix)]
fn real_playback_probe_harness() -> Option<(Harness, String)> {
    // The Rust CI image supplies FFmpeg, including the built-in encoders.
    let ffmpeg = std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("ffmpeg"))
        .find(|path| path.is_file());
    let Some(ffmpeg) = ffmpeg else {
        let message = "FFmpeg is required for the cached playback regressions";
        if cfg!(target_os = "macos") {
            eprintln!("skipping: {message}");
            return None;
        }
        panic!("{message}");
    };
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tools");
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(ffmpeg.canonicalize().unwrap(), bin.join("ffmpeg")).unwrap();
    let h = harness_with_tools(dir, vec![bin]);
    let ffmpeg = h.core.tools().ffmpeg.path.expect("FFmpeg detected");
    Some((h, ffmpeg))
}

#[cfg(unix)]
#[tokio::test]
async fn cached_playback_rejects_near_end_of_real_truncated_mp4() {
    use muninn_core::eviction::{classify, Class};
    use muninn_core::local_playback::probe_cached_media;
    use muninn_core::videodb::{EntryRow, STATUS_COMPLETE};
    use std::process::Command;

    let Some((h, ffmpeg)) = real_playback_probe_harness() else {
        return;
    };
    let full = h.core.paths.video_dir.join("complete.mp4");
    let tail_missing = h.core.paths.video_dir.join("truncated.mp4");
    let made = Command::new(&ffmpeg)
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=32x32:rate=20",
            "-t",
            "12",
            "-c:v",
            "mpeg4",
            "-g",
            "10",
            "-q:v",
            "4",
            "-movflags",
            "+faststart",
        ])
        .arg(&full)
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "could not generate MP4 fixture: {}",
        String::from_utf8_lossy(&made.stderr)
    );
    let bytes = std::fs::read(&full).unwrap();
    // +faststart puts the real 12 s index ahead of mdat; keep that index and
    // only the first half of the media data, without rewriting the header.
    let media = bytes.windows(4).position(|w| w == b"mdat").unwrap() + 4;
    std::fs::write(&tail_missing, &bytes[..media + (bytes.len() - media) / 2]).unwrap();
    assert_eq!(
        probe_cached_media(&ffmpeg, tail_missing.to_str().unwrap()).map(|media| media.duration),
        Some(12.0),
        "the truncated fixture must have both a decodable opening and an intact declared duration"
    );

    let mut settings = h.core.video.settings();
    settings.auto_prefetch = false;
    h.core.apply_settings(&settings).unwrap();
    for (id, path) in [("aaaaaaaaaaa", tail_missing), ("bbbbbbbbbbb", full)] {
        let mut entry = EntryRow::new(id, "360", "360", "manual", 1);
        entry.status = STATUS_COMPLETE.into();
        entry.file_path = Some(path.display().to_string());
        h.core.video.insert_entry(&entry).unwrap();
    }
    let cookie = h.login().await;
    let post = |id, position, ended| {
        request("POST", "/api/ingest/playback", Some(&cookie),
        &json!({"video_id":id,"position_seconds":position,"duration_seconds":12,"started":ended,"paused":true,"ended":ended}).to_string())
    };
    private_body(&h, post("aaaaaaaaaaa", 1.0, false), StatusCode::OK).await;
    let first = h.core.content.get_progress("aaaaaaaaaaa").unwrap().unwrap();
    assert_eq!(first.position_seconds, 1.0);
    assert_eq!(first.duration_seconds, Some(12.0));
    h.core.set_now_for_tests(Some(first.updated_at + 1000));
    let (headers, _) = private_body(
        &h,
        post("aaaaaaaaaaa", 11.8, true),
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert_eq!(headers[header::RETRY_AFTER], "2");
    let unchanged = h.core.content.get_progress("aaaaaaaaaaa").unwrap().unwrap();
    assert_eq!(unchanged.position_seconds, first.position_seconds);
    assert_eq!(unchanged.duration_seconds, first.duration_seconds);
    assert_eq!(unchanged.updated_at, first.updated_at);
    assert!(h
        .core
        .video
        .kv_get("started:aaaaaaaaaaa")
        .unwrap()
        .is_none());
    assert!(
        h.core.playback_active("aaaaaaaaaaa"),
        "rejection must not end the playback lease"
    );
    assert_eq!(h.core.cleanup_preview().unwrap(), json!([]));

    private_body(&h, post("bbbbbbbbbbb", 11.8, true), StatusCode::OK).await;
    assert_eq!(
        h.core.cleanup_preview().unwrap()[0]["entry_id"],
        "bbbbbbbbbbb.360"
    );
    let candidate = h
        .core
        .eviction_candidates()
        .into_iter()
        .find(|c| c.id == "bbbbbbbbbbb.360")
        .unwrap();
    assert_eq!(classify(&candidate, h.core.now()), Some(Class::Watched));
}

#[cfg(unix)]
#[tokio::test]
async fn cached_playback_completion_uses_decoded_video_extent_not_longer_audio() {
    use muninn_core::{
        automation::Automation,
        local_playback::probe_cached_media,
        videodb::{EntryRow, STATUS_COMPLETE},
    };
    use std::process::Command;

    let Some((h, ffmpeg)) = real_playback_probe_harness() else {
        return;
    };
    let path = h.core.paths.video_dir.join("short-video.mp4");
    let made = Command::new(&ffmpeg)
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=32x32:rate=20:duration=11.35",
            "-f",
            "lavfi",
            "-i",
            "sine=sample_rate=48000:duration=12",
            "-c:v",
            "mpeg4",
            "-g",
            "10",
            "-c:a",
            "aac",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "could not generate MP4 fixture: {}",
        String::from_utf8_lossy(&made.stderr)
    );
    let media = probe_cached_media(&ffmpeg, path.to_str().unwrap()).unwrap();
    assert_eq!(media.duration, 12.0);
    // The reported position crosses 95%, but the video ends within the 125 ms
    // acceptance margin below it, even though the audio continues to 12 s.
    let position = 11.41;
    let extent = media
        .probe_extent(&ffmpeg, path.to_str().unwrap(), position)
        .unwrap();
    assert!(
        (position - 0.125..11.4).contains(&extent),
        "unexpected video extent: {extent}"
    );

    h.core
        .put_automation(&Automation {
            completion_percent: 95,
            ..Default::default()
        })
        .unwrap();
    let id = "aaaaaaaaaaa";
    let mut entry = EntryRow::new(id, "360", "360", "manual", 1);
    entry.status = STATUS_COMPLETE.into();
    entry.file_path = Some(path.display().to_string());
    h.core.video.insert_entry(&entry).unwrap();
    let cookie = h.login().await;
    let report = json!({"video_id":id,"position_seconds":position,"ended":true,"paused":true});
    private_body(
        &h,
        request(
            "POST",
            "/api/ingest/playback",
            Some(&cookie),
            &report.to_string(),
        ),
        StatusCode::OK,
    )
    .await;
    let progress = h.core.content.get_progress(id).unwrap().unwrap();
    assert_eq!(progress.duration_seconds, Some(12.0));
    assert_eq!(progress.position_seconds, extent);
    assert_eq!(h.core.cleanup_preview().unwrap(), json!([]));
}
