use super::*;
use http_body_util::BodyExt;
use muninn_core::CoreConfig;

const ORIGIN: &str = "https://muninn.test";
const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
struct Harness { _dir: tempfile::TempDir, core: Arc<Core>, app: Router }
fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(CoreConfig { data_dir:dir.path().into(), spawn_workers:false,
        tool_dirs:Some(vec![]), ..CoreConfig::default() }).unwrap();
    let app = router(core.clone(),Config::new(ORIGIN,SECRET).unwrap());
    Harness { _dir:dir, core, app }
}
fn request(method: &str, path: &str, cookie: Option<&str>, body: &str) -> Request {
    let mut builder = axum::http::Request::builder().method(method).uri(path)
        .header(header::HOST,"muninn.test").header(header::ORIGIN,ORIGIN)
        .header("x-muninn-client","pwa");
    if let Some(cookie)=cookie { builder=builder.header(header::COOKIE,cookie); }
    if !body.is_empty() { builder=builder.header(header::CONTENT_TYPE,"application/json"); }
    builder.body(Body::from(body.to_owned())).unwrap()
}
impl Harness {
    async fn send(&self, req:Request) -> Response { self.app.clone().oneshot(req).await.unwrap() }
    async fn login(&self) -> String {
        let response=self.send(request("POST","/api/session",None,&json!({"token":SECRET}).to_string())).await;
        assert_eq!(response.status(),StatusCode::OK);
        let cookie=response.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap();
        assert!(cookie.contains("HttpOnly")&&cookie.contains("Secure")&&cookie.contains("SameSite=Strict"));
        assert!(!cookie.contains(SECRET)); assert!(!cookie.contains(&self.core.token()));
        cookie.split(';').next().unwrap().to_string()
    }
}
#[test]
fn configuration_requires_exact_secure_origin_and_a_strong_token() {
    for origin in ["http://muninn.test","https://muninn.test/path","https://user@muninn.test",
        "https://muninn.test?x=1","https://muninn.test#token","file:///app/"] {
        assert!(Config::new(origin,SECRET).is_err(),"{origin}");
    }
    for origin in ["https://muninn.test","http://localhost:47872","http://127.0.0.1:47872","http://[::1]:47872"] {
        assert!(Config::new(origin,SECRET).is_ok(),"{origin}");
    }
    assert!(Config::new(ORIGIN,"weak").is_err());
}
#[tokio::test]
async fn shell_is_public_and_api_and_media_are_not() {
    let h=harness();
    for path in ["/app/","/app/manifest.webmanifest","/app/sw.js","/app/desktop.css","/app/raven.png",
        "/ui/Cinzel.ttf","/ui/Inter.ttf","/ui/IBMPlexMono.ttf","/app/icon-192.png","/health"] {
        assert_eq!(h.send(request("GET",path,None,"")).await.status(),StatusCode::OK,"{path}");
    }
    for path in ["/api/entries","/api/jobs","/api/session","/media/example","/thumb/aaaaaaaaaaa"] {
        assert_eq!(h.send(request("GET",path,None,"")).await.status(),StatusCode::UNAUTHORIZED,"{path}");
    }
    let mut legacy=request("GET","/api/entries",None,"");
    legacy.headers_mut().insert(header::AUTHORIZATION,format!("Bearer {}",h.core.token()).parse().unwrap());
    assert_eq!(h.send(legacy).await.status(),StatusCode::UNAUTHORIZED);
}
#[tokio::test]
async fn login_is_revocable_and_tokens_never_appear_in_responses() {
    let h=harness();let cookie=h.login().await;
    let response=h.send(request("GET","/api/entries",Some(&cookie),"")).await;
    assert_eq!(response.status(),StatusCode::OK);
    assert!(!response.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    assert_eq!(response.headers()[header::CACHE_CONTROL],"no-store");
    let body=response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.as_ref(),b"[]");
    assert_eq!(h.send(request("DELETE","/api/session",Some(&cookie),"")).await.status(),StatusCode::OK);
    assert_eq!(h.send(request("GET","/api/entries",Some(&cookie),"")).await.status(),StatusCode::UNAUTHORIZED);
}
#[tokio::test]
async fn host_origin_and_csrf_checks_apply_to_login_and_writes() {
    let h=harness();let body=json!({"token":SECRET}).to_string();
    let mut req=request("POST","/api/session",None,&body);
    req.headers_mut().insert(header::ORIGIN,HeaderValue::from_static("https://evil.test"));
    assert_eq!(h.send(req).await.status(),StatusCode::FORBIDDEN);
    let mut req=request("POST","/api/session",None,&body);req.headers_mut().remove("x-muninn-client");
    assert_eq!(h.send(req).await.status(),StatusCode::FORBIDDEN);
    let mut req=request("GET","/app/",None,"");req.headers_mut().insert(header::HOST,HeaderValue::from_static("evil.test"));
    assert_eq!(h.send(req).await.status(),StatusCode::FORBIDDEN);
    let mut req=request("POST","/api/session",None,&body);req.headers_mut().remove(header::ORIGIN);
    assert_eq!(h.send(req).await.status(),StatusCode::FORBIDDEN);
}
#[tokio::test]
async fn login_attempts_are_bounded() {
    let h=harness();
    for _ in 0..MAX_LOGIN_ATTEMPTS {
        assert_eq!(h.send(request("POST","/api/session",None,r#"{"token":"wrong"}"#)).await.status(),StatusCode::UNAUTHORIZED);
    }
    assert_eq!(h.send(request("POST","/api/session",None,r#"{"token":"wrong"}"#)).await.status(),StatusCode::TOO_MANY_REQUESTS);
}
#[tokio::test]
async fn native_admin_and_incomplete_playback_are_not_exposed() {
    let h=harness();let cookie=h.login().await;
    for (method,path) in [("GET","/ui/app.js"),("GET","/ui/index.html"),
        ("POST","/api/import/media"),("POST","/api/tools/ytdlp/install"),
        ("GET","/api/proxy"),("POST","/api/open"),("POST","/api/watch/aaaaaaaaaaa"),("GET","/ui/"),
        ("GET","/s/secret/video/0"),("GET","/api/settings")] {
        assert_eq!(h.send(request(method,path,Some(&cookie),"{}")).await.status(),StatusCode::NOT_FOUND,"{path}");
    }
    let response=h.send(request("POST","/api/cache",Some(&cookie),
        r#"{"video_id":"aaaaaaaaaaa","quality":"720","protect":true}"#)).await;
    assert_eq!(response.status(),StatusCode::OK);
    let bytes=response.into_body().collect().await.unwrap().to_bytes();
    let json:serde_json::Value=serde_json::from_slice(&bytes).unwrap();
    let id=json["entry"]["id"].as_str().expect("cache request should queue an entry");
    assert_eq!(h.send(request("GET",&format!("/media/{id}"),Some(&cookie),"")).await.status(),StatusCode::CONFLICT);
    assert_eq!(h.send(request("GET","/api/entries?token=not-supported",Some(&cookie),"")).await.status(),StatusCode::BAD_REQUEST);
    assert_eq!(h.send(request("POST","/api/cache",Some(&cookie),&"x".repeat(17*1024))).await.status(),StatusCode::PAYLOAD_TOO_LARGE);
}
#[test]
fn route_allowlist_is_narrow() {
    for path in ["/api/entries","/api/feeds/1","/media/aaaaaaaaaaa.720","/thumb/aaaaaaaaaaa"] { assert!(allowed(&Method::GET,path)); }
    for path in ["/api/entries/../settings","//api/entries","/media/%2fetc","/api/settings","/api/feeds/1/extra","/media/..","/media/."] { assert!(!allowed(&Method::GET,path),"{path}"); }
    assert!(!allowed(&Method::DELETE,"/api/entries/abc"));
}

#[tokio::test]
async fn completed_files_keep_auth_and_streaming_range_semantics() {
    use muninn_core::videodb::{EntryRow, STATUS_COMPLETE};
    let h=harness();let cookie=h.login().await;
    let data:Vec<u8>=(0..512).map(|n|(n%251) as u8).collect();
    let path=h.core.paths.video_dir.join("aaaaaaaaaaa.360.mp4");
    std::fs::write(&path,&data).unwrap();
    let mut entry=EntryRow::new("aaaaaaaaaaa","360","360","manual",1);
    entry.status=STATUS_COMPLETE.into();entry.file_path=Some(path.display().to_string());
    entry.ext=Some("mp4".into());entry.size_bytes=data.len() as u64;entry.actual_height=Some(360);
    h.core.video.insert_entry(&entry).unwrap();
    let url=format!("/media/{}",entry.id);
    assert!(entry.id.contains('.'),"Use the real Core entry-ID format");
    assert_eq!(h.send(request("GET",&url,None,"")).await.status(),StatusCode::UNAUTHORIZED);
    let response=h.send(request("GET",&url,Some(&cookie),"")).await;
    assert_eq!(response.status(),StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE],"video/mp4");
    assert_eq!(response.headers()[header::CONTENT_LENGTH],"512");
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes().as_ref(),data.as_slice());
    let mut req=request("GET",&url,Some(&cookie),"");
    req.headers_mut().insert(header::RANGE,HeaderValue::from_static("bytes=100-199"));
    let response=h.send(req).await;
    assert_eq!(response.status(),StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_RANGE],"bytes 100-199/512");
    assert!(!response.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes().as_ref(),&data[100..200]);
    let response=h.send(request("HEAD",&url,Some(&cookie),"")).await;
    assert_eq!(response.status(),StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_LENGTH],"512");
    assert!(response.into_body().collect().await.unwrap().to_bytes().is_empty());
}

fn authelia_harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(CoreConfig { data_dir:dir.path().into(), spawn_workers:false,
        tool_dirs:Some(vec![]), ..CoreConfig::default() }).unwrap();
    let app = router(core.clone(), Config::authelia(ORIGIN,
        vec!["172.29.0.2".parse().unwrap()]).unwrap());
    Harness { _dir:dir, core, app }
}
fn authelia_request(method: &str, path: &str, peer: Option<&str>, user: Option<&str>) -> Request {
    let mut req = request(method, path, None, if method == "POST" {"{}"} else {""});
    req.headers_mut().insert("x-forwarded-proto", HeaderValue::from_static("https"));
    if let Some(user) = user { req.headers_mut().insert("remote-user", user.parse().unwrap()); }
    if let Some(peer) = peer {
        req.extensions_mut().insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    req
}
#[test]
fn authelia_requires_a_real_nonloopback_proxy_and_https() {
    assert!(Config::authelia("http://localhost:47872", vec!["172.29.0.2".parse().unwrap()]).is_err());
    assert!(Config::authelia(ORIGIN, vec![]).is_err());
    assert!(Config::authelia(ORIGIN, vec!["127.0.0.1".parse().unwrap()]).is_err());
    assert!(Config::authelia(ORIGIN, vec!["172.29.0.2".parse().unwrap()]).is_ok());
}
#[tokio::test]
async fn authelia_owner_has_one_login_and_real_private_library_access() {
    let h = authelia_harness();
    let good = || authelia_request("GET","/api/entries",Some("172.29.0.2:45454"),Some("esben"));
    let response = h.send(good()).await;
    assert_eq!(response.status(),StatusCode::OK);
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes().as_ref(),b"[]");
    let response = h.send(authelia_request("GET","/api/session",
        Some("172.29.0.2:45454"),Some("esben"))).await;
    assert_eq!(response.status(),StatusCode::OK);
    let bytes=response.into_body().collect().await.unwrap().to_bytes();
    let value:serde_json::Value=serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["auth_mode"],"authelia");
    assert_eq!(value["login_required"],false);
    let response=h.send(authelia_request("GET","/app/",
        Some("172.29.0.2:45454"),Some("esben"))).await;
    assert_eq!(response.status(),StatusCode::OK);
    let html=response.into_body().collect().await.unwrap().to_bytes();
    let html=String::from_utf8_lossy(&html);
    assert!(html.contains("name=\"muninn-auth-mode\" content=\"authelia\""));
    assert!(!html.contains("__MUNINN_AUTH_MODE__"));
    let mut post = authelia_request("POST","/api/session",Some("172.29.0.2:45454"),Some("esben"));
    *post.body_mut()=Body::from(json!({"token":SECRET}).to_string());
    assert_eq!(h.send(post).await.status(),StatusCode::NOT_FOUND);
    assert_eq!(h.send(authelia_request("DELETE","/api/session",
        Some("172.29.0.2:45454"),Some("esben"))).await.status(),StatusCode::NOT_FOUND);
}
#[tokio::test]
async fn authelia_rejects_direct_forged_identity_and_malformed_forwarding() {
    let h=authelia_harness();
    for (peer,user) in [(None,Some("esben")),(Some("127.0.0.1:1234"),Some("esben")),
        (Some("172.29.0.3:1234"),Some("esben")),
        (Some("172.29.0.2:1234"),Some("alice")),
        (Some("172.29.0.2:1234"),None)] {
        let response=h.send(authelia_request("GET","/api/entries",peer,user)).await;
        assert_eq!(response.status(),StatusCode::FORBIDDEN,"peer {peer:?}, user {user:?}");
    }
    let mut duplicate=authelia_request("GET","/api/entries",Some("172.29.0.2:1234"),Some("esben"));
    duplicate.headers_mut().append("remote-user",HeaderValue::from_static("esben"));
    assert_eq!(h.send(duplicate).await.status(),StatusCode::FORBIDDEN);
    let mut downgraded=authelia_request("GET","/api/entries",Some("172.29.0.2:1234"),Some("esben"));
    downgraded.headers_mut().insert("x-forwarded-proto",HeaderValue::from_static("http"));
    assert_eq!(h.send(downgraded).await.status(),StatusCode::FORBIDDEN);
    let mut foreign=authelia_request("POST","/api/cache",Some("172.29.0.2:1234"),Some("esben"));
    foreign.headers_mut().insert(header::ORIGIN,HeaderValue::from_static("https://evil.test"));
    assert_eq!(h.send(foreign).await.status(),StatusCode::FORBIDDEN);
    let mut no_origin=authelia_request("POST","/api/cache",Some("172.29.0.2:1234"),Some("esben"));
    no_origin.headers_mut().remove(header::ORIGIN);
    assert_eq!(h.send(no_origin).await.status(),StatusCode::FORBIDDEN);
    let mut no_custom=authelia_request("POST","/api/cache",Some("172.29.0.2:1234"),Some("esben"));
    no_custom.headers_mut().remove("x-muninn-client");
    assert_eq!(h.send(no_custom).await.status(),StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn authelia_gateway_needs_both_loopback_socket_and_random_internal_secret() {
    assert!(Config::authelia_gateway("http://localhost:47872", SECRET).is_err());
    assert!(Config::authelia_gateway(ORIGIN, "short").is_err());
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(CoreConfig { data_dir:dir.path().into(), spawn_workers:false,
        tool_dirs:Some(vec![]), ..CoreConfig::default() }).unwrap();
    let app = router(core, Config::authelia_gateway(ORIGIN, SECRET).unwrap());
    let send = |req| app.clone().oneshot(req);
    let mut req = authelia_request("GET", "/api/session", Some("127.0.0.1:54321"), Some("esben"));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let mut req = authelia_request("GET", "/api/entries", Some("172.29.0.2:54321"), Some("esben"));
    req.headers_mut().insert("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let mut req = authelia_request("GET", "/api/entries", Some("127.0.0.1:54321"), Some("alice"));
    req.headers_mut().insert("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let mut req = authelia_request("GET", "/api/entries", Some("127.0.0.1:54321"), Some("esben"));
    req.headers_mut().insert("x-muninn-gateway-auth", HeaderValue::from_static("wrong"));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    let mut req = authelia_request("GET", "/api/entries", Some("127.0.0.1:54321"), Some("esben"));
    req.headers_mut().insert("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::OK);
    let mut req = authelia_request("GET", "/api/entries", Some("127.0.0.1:54321"), Some("esben"));
    req.headers_mut().append("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    req.headers_mut().append("x-muninn-gateway-auth", HeaderValue::from_static(SECRET));
    assert_eq!(send(req).await.unwrap().status(), StatusCode::FORBIDDEN);
}

#[cfg(unix)]
mod desktop_remote {
    use super::*;
    use crate::web::desktop::DesktopRemote;
    use muninn_core::videodb::EntryRow;
    use std::{ffi::OsString, fs, net::TcpListener, os::unix::fs::PermissionsExt, path::Path};

    const BIND: &str = "100.100.50.20:47879";
    const DIRECT_ORIGIN: &str = "https://mac.owner.ts.net";
    const DIRECT_HOST: &str = "mac.owner.ts.net";

    fn write_private(path: &Path) -> String {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let secret = random_token();
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(path).unwrap();
        writeln!(file, "{secret}").unwrap();
        secret
    }

    fn configured(mode: Option<&str>, bind: &str, host: &str, origin: &str, owner_only: &str, path: &Path)
        -> Result<Option<DesktopRemote>, &'static str>
    {
        DesktopRemote::configured(|key| match key {
            "MUNINN_DESKTOP_REMOTE" => mode.map(OsString::from),
            "MUNINN_DESKTOP_REMOTE_BIND" => Some(bind.into()),
            "MUNINN_DESKTOP_REMOTE_HOST" => Some(host.into()),
            "MUNINN_DESKTOP_REMOTE_ORIGIN" => Some(origin.into()),
            "MUNINN_DESKTOP_REMOTE_OWNER_ONLY" => Some(owner_only.into()),
            "MUNINN_DESKTOP_REMOTE_TOKEN_FILE" => Some(path.as_os_str().to_owned()),
            _ => None,
        })
    }

    fn req(method: &str, path: &str, host: &str, token: Option<&str>) -> Request {
        let mut builder = axum::http::Request::builder().method(method).uri(path).header(header::HOST, host);
        if let Some(token) = token { builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}")); }
        builder.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn bridge_listener_requires_explicit_enable_and_scoped_bearer() {
        let h = harness();
        let path = h._dir.path().join("bridge");
        let bridge = write_private(&path);
        let local = h.core.token();
        assert!(!ct_eq(&bridge, &local) && !ct_eq(&bridge, SECRET));
        let config = |mode: Option<&str>, bind: &str, host: &str| {
            configured(mode, bind, host, DIRECT_ORIGIN, "1", &path)
        };
        assert!(DesktopRemote::configured(|key| {
            assert_eq!(key, "MUNINN_DESKTOP_REMOTE", "disabled must not read other settings");
            None
        }).unwrap().is_none());
        assert!(config(None, BIND, BIND).unwrap().is_none());
        assert!(config(Some("0"), BIND, BIND).unwrap().is_none());
        assert!(config(Some("typo"), BIND, BIND).is_err());
        for bind in ["0.0.0.0:47879", "[::]:47879", "127.0.0.1:47879", "192.168.1.1:47879",
            "100.63.255.255:47879", "100.128.0.1:47879", "100.100.50.20:0", "[fd7a:115c:a1e1::1]:47879"] {
            assert!(config(Some("bridge"), bind, BIND).is_err(), "{bind}");
        }
        assert!(config(Some("bridge"), "[fd7a:115c:a1e0::1]:47879", "[fd7a:115c:a1e0::1]:47879").is_ok());
        for host in ["", "user@desktop.test", "http://desktop.test", "desktop.test:abc"] {
            assert!(config(Some("bridge"), BIND, host).is_err(), "{host}");
        }
        let app = config(Some("bridge"), BIND, BIND).unwrap().unwrap().into_router(h.core.clone());
        let send = |r| app.clone().oneshot(r);
        let query = |token: Option<&str>| req("GET", "/api/entries", BIND, token);
        let runtime = tokio::runtime::Handle::current();
        let start = || config(Some("bridge"), BIND, BIND).unwrap().unwrap().start(h.core.clone(), &runtime);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(start().is_err());
        assert_eq!(send(query(Some(&bridge))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        for token in [None, Some("wrong"), Some(&local), Some(SECRET)] {
            assert_eq!(send(query(token)).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        }
        let mut spoof = query(None);
        for (name, value) in [("remote-user", "esben"), ("tailscale-user-login", "owner@example.test"),
            ("x-forwarded-proto", "https"), ("x-muninn-gateway-auth", &bridge), ("x-muninn-token", &bridge)] {
            spoof.headers_mut().insert(name, value.parse().unwrap());
        }
        spoof.headers_mut().insert(header::COOKIE, h.login().await.parse().unwrap());
        assert_eq!(send(spoof).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(send(req("GET", "/api/entries", "other.test", Some(&bridge))).await.unwrap().status(), StatusCode::FORBIDDEN);
        let mut duplicate_host = query(Some(&bridge));
        duplicate_host.headers_mut().append(header::HOST, BIND.parse().unwrap());
        assert_eq!(send(duplicate_host).await.unwrap().status(), StatusCode::FORBIDDEN);
        let mut duplicate_auth = query(Some(&bridge));
        duplicate_auth.headers_mut().append(header::AUTHORIZATION, "Bearer duplicate".parse().unwrap());
        assert_eq!(send(duplicate_auth).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        for origin in ["https://evil.test", DIRECT_ORIGIN, "null"] {
            let mut r = query(Some(&bridge));
            r.headers_mut().insert(header::ORIGIN, origin.parse().unwrap());
            assert_eq!(send(r).await.unwrap().status(), StatusCode::FORBIDDEN);
        }
        for key in ["token", "%74oken", "access_token"] {
            for token in [None, Some(bridge.as_str())] {
                let url = format!("/api/entries?{key}={bridge}");
                assert_eq!(send(req("GET", &url, BIND, token)).await.unwrap().status(), StatusCode::BAD_REQUEST);
            }
        }
        for (method, path) in [("GET", "/ui/"), ("GET", "/app/"), ("GET", "/api/settings"),
            ("GET", "/api/proxy"), ("GET", "/s/not-a-credential/video/0"), ("GET", "/h/not-a-credential/dir/file"),
            ("POST", "/api/import/media"), ("POST", "/api/open"), ("POST", "/api/tools/ytdlp/install")] {
            assert_eq!(send(req(method, path, BIND, Some(&bridge))).await.unwrap().status(), StatusCode::NOT_FOUND, "{path}");
        }
        for path in ["/api/session", "/api/feeds?limit=1&kind=home", "/api/entries?state=complete"] {
            let response = send(req("GET", path, BIND, Some(&bridge))).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!response.headers().keys().any(|name| name.as_str().starts_with("access-control-")));
            assert!(!response.headers().contains_key(header::SET_COOKIE));
        }
        assert_eq!(send(req("POST", "/api/session", BIND, Some(&bridge))).await.unwrap().status(), StatusCode::METHOD_NOT_ALLOWED);
        let mut cache = req("POST", "/api/cache", BIND, Some(&bridge));
        cache.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        *cache.body_mut() = Body::from(r#"{"video_id":"aaaaaaaaaaa","quality":"720","protect":true}"#);
        assert_eq!(send(cache).await.unwrap().status(), StatusCode::OK);
        fs::remove_file(&path).unwrap();
        assert_eq!(send(query(Some(&bridge))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        let rotated = write_private(&path);
        assert_eq!(send(query(Some(&bridge))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(send(query(Some(&rotated))).await.unwrap().status(), StatusCode::OK);
        assert_eq!(send(query(Some(&local))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn bridge_reuses_desktop_core_without_changing_local_service() {
        let h = harness();
        let local_socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let local_addr = local_socket.local_addr().unwrap();
        h.core.set_port(local_addr.port());
        let local_token = h.core.token();
        let discovery = h._dir.path().join("service.json");
        let before = fs::read(&discovery).unwrap();
        let token_file = h._dir.path().join("bridge");
        let bridge_token = write_private(&token_file);
        let bridge = || configured(Some("bridge"), BIND, BIND, DIRECT_ORIGIN, "1", &token_file)
            .unwrap().unwrap();
        let app = bridge().into_router(h.core.clone());
        let local = crate::router(h.core.clone());
        let cli = |token: &str| req("GET", "/api/entries", &local_addr.to_string(), Some(token));
        let remote = || req("GET", "/api/entries", BIND, Some(&bridge_token));
        let reader: muninn_core::youtube_session::CookieReader = Arc::new(|| Ok(Vec::new()));
        *h.core.youtube_cookie_reader.write().unwrap() = Some(reader.clone());

        // The optional direct listener uses the same adapter, but cannot take
        // the local port or fall back if its own configured port is occupied.
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let already_bound = occupied.local_addr().unwrap();
        let direct_addr = already_bound.to_string();
        let runtime = tokio::runtime::Handle::current();
        assert_eq!(bridge().with_test_addr(already_bound).start(h.core.clone(), &runtime),
            Err("could not open configured socket"));
        let pairing_file = h._dir.path().join("pairing");
        let pairing_secret = write_private(&pairing_file);
        let direct = |addr: &str, origin: &str, acl: &str| {
            configured(Some("direct"), addr, "", origin, acl, &pairing_file)
        };
        assert!(direct(&direct_addr, DIRECT_ORIGIN, "0").is_err());
        assert!(direct(&direct_addr, "http://mac.owner.ts.net", "1").is_err());
        assert!(direct(&direct_addr, "https://mac.owner.ts.net.evil.test", "1").is_err());
        assert!(direct(BIND, DIRECT_ORIGIN, "1").is_err());
        assert!(direct(&local_addr.to_string(), DIRECT_ORIGIN, "1").unwrap().unwrap()
            .start(h.core.clone(), &runtime).is_err());
        assert!(direct(&direct_addr, DIRECT_ORIGIN, "1").unwrap().unwrap()
            .start(h.core.clone(), &runtime).is_err());

        assert_eq!(app.clone().oneshot(remote()).await.unwrap().status(), StatusCode::OK);
        let entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", 1);
        h.core.video.insert_entry(&entry).unwrap();
        let remote_response = app.oneshot(remote()).await.unwrap();
        let local_response = local.clone().oneshot(cli(&local_token)).await.unwrap();
        assert_eq!(remote_response.status(), StatusCode::OK);
        assert_eq!(local_response.status(), StatusCode::OK);
        for value in remote_response.headers().values() {
            assert!(!value.to_str().is_ok_and(|value| value.contains(&local_token) || value.contains(&bridge_token)));
        }
        let remote_body = remote_response.into_body().collect().await.unwrap().to_bytes();
        let local_body = local_response.into_body().collect().await.unwrap().to_bytes();
        assert!(remote_body == local_body, "local and remote must see the same seeded data");
        let body = std::str::from_utf8(&remote_body).unwrap();
        assert!(!body.contains(&local_token) && !body.contains(&bridge_token));
        let entries: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(entries[0]["id"].as_str(), Some(entry.id.as_str()));
        assert_eq!(local.oneshot(cli(&bridge_token)).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(h.core.port(), local_addr.port());
        assert_eq!(fs::read(discovery).unwrap(), before);
        assert!(h.core.check_token(&local_token));
        assert!(Arc::ptr_eq(h.core.youtube_cookie_reader.read().unwrap().as_ref().unwrap(), &reader));

        let direct_app = direct(&direct_addr, DIRECT_ORIGIN, "1").unwrap().unwrap().into_router(h.core);
        let shell = direct_app.clone().oneshot(req("GET", "/app/", DIRECT_HOST, None)).await.unwrap();
        assert_eq!(shell.status(), StatusCode::OK);
        let mut login = req("POST", "/api/session", DIRECT_HOST, None);
        login.headers_mut().insert(header::ORIGIN, HeaderValue::from_static(DIRECT_ORIGIN));
        login.headers_mut().insert("x-muninn-client", HeaderValue::from_static("pwa"));
        login.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        *login.body_mut() = Body::from(json!({"token": pairing_secret}).to_string());
        let response = direct_app.clone().oneshot(login).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.starts_with("__Host-muninn_session=") && cookie.contains("; Secure"));
        let mut paired = req("GET", "/api/entries", DIRECT_HOST, None);
        paired.headers_mut().insert(header::COOKIE, cookie.split(';').next().unwrap().parse().unwrap());
        assert_eq!(direct_app.clone().oneshot(paired).await.unwrap().status(), StatusCode::OK);
        assert_eq!(direct_app.clone().oneshot(req("GET", "/app/", "localhost", None)).await.unwrap().status(), StatusCode::FORBIDDEN);
        let mut duplicate = req("GET", "/app/", DIRECT_HOST, None);
        duplicate.headers_mut().append(header::HOST, HeaderValue::from_static("localhost"));
        assert_eq!(direct_app.clone().oneshot(duplicate).await.unwrap().status(), StatusCode::FORBIDDEN);
        let mut identity = req("GET", "/api/entries", DIRECT_HOST, None);
        identity.headers_mut().insert("tailscale-user-login", HeaderValue::from_static("owner@example.test"));
        assert_eq!(direct_app.oneshot(identity).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }
}
