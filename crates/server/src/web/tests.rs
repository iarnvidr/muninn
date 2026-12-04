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
async fn hls_asset_is_served_as_static_javascript() {
    let h=harness();
    let public=h.send(request("GET","/app/hls.min.js",None,"")).await;
    assert_eq!(public.status(),StatusCode::OK);
    assert!(public.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/javascript"));
    let cookie=h.login().await;
    let response=h.send(request("GET","/app/hls.min.js",Some(&cookie),"")).await;
    assert_eq!(response.status(),StatusCode::OK);
    assert!(response.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/javascript"));
    assert_eq!(response.headers()[header::CACHE_CONTROL],"no-store");
    assert!(!response.into_body().collect().await.unwrap().to_bytes().is_empty());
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
    use crate::web::desktop::CREDENTIAL_TTL;
    use muninn_core::{model::Item, videodb::{EntryRow, STATUS_COMPLETE, STATUS_FAILED}};
    use serde_json::Value;
    use std::{ffi::OsString, fs, io::{Read, Write}, net::{SocketAddr, TcpStream},
        os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt}, path::Path};

    const BIND: &str = "100.100.50.20:47879";

    fn write_private(path: &Path) -> String {
        let secret = random_token();
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(path).unwrap();
        writeln!(file, "{secret}").unwrap();
        secret
    }

    fn configured(mode: Option<&str>, bind: &str, host: &str, path: &Path)
        -> Result<Option<DesktopRemote>, &'static str>
    {
        DesktopRemote::configured(|key| match key {
            "MUNINN_DESKTOP_REMOTE" => mode.map(OsString::from),
            "MUNINN_DESKTOP_REMOTE_BIND" => Some(bind.into()),
            "MUNINN_DESKTOP_REMOTE_HOST" => Some(host.into()),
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
            configured(mode, bind, host, &path)
        };
        assert!(DesktopRemote::configured(|key| {
            assert_eq!(key, "MUNINN_DESKTOP_REMOTE", "disabled must not read other settings");
            None
        }).unwrap().is_none());
        assert!(config(None, BIND, BIND).unwrap().is_none());
        assert!(config(Some("0"), BIND, BIND).unwrap().is_none());
        for mode in ["typo", "direct"] {
            assert!(config(Some(mode), BIND, BIND).is_err());
        }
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
        let start = || config(Some("bridge"), BIND, BIND).unwrap().unwrap().start(h.core.clone());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(start().await.is_err());
        assert_eq!(send(query(Some(&bridge))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        tokio::time::sleep(CREDENTIAL_TTL).await; // allow the cached permission failure to expire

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
        for origin in ["https://evil.test", ORIGIN, "null"] {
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
        let mut login = req("POST", "/api/session", BIND, None);
        *login.body_mut() = Body::from(json!({"token": bridge}).to_string());
        let response = send(login).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let mut cache = req("POST", "/api/cache", BIND, Some(&bridge));
        cache.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        *cache.body_mut() = Body::from(r#"{"video_id":"aaaaaaaaaaa","quality":"720","protect":true}"#);
        assert_eq!(send(cache).await.unwrap().status(), StatusCode::OK);
        let replacement = h._dir.path().join("replacement");
        let rotated = write_private(&replacement);
        fs::rename(replacement, &path).unwrap();
        tokio::time::sleep(CREDENTIAL_TTL).await;
        assert_eq!(send(query(Some(&bridge))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(send(query(Some(&rotated))).await.unwrap().status(), StatusCode::OK);
        fs::remove_file(&path).unwrap();
        tokio::time::sleep(CREDENTIAL_TTL).await;
        assert_eq!(send(query(Some(&rotated))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(send(query(Some(&local))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn bridge_does_not_forward_or_echo_credential_bearing_inputs() {
        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let token = write_private(&token_file);
        let local = h.core.token();
        let app = configured(Some("bridge"), BIND, BIND, &token_file).unwrap().unwrap().into_router(h.core.clone());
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
        bad_range.headers_mut().insert(header::RANGE, format!("bytes={token}").parse().unwrap());
        for r in [
            bad_range,
            post(json!({"video_id":"aaaaaaaaaaa","quality":token})),
            post(json!({"video_id":"aaaaaaaaaaa","title":local})),
            post(json!({"video_id":"aaaaaaaaaaa","token":token})),
            req("GET", &format!("/api/feeds/latest?kind={token}"), BIND, Some(&token)),
            req("GET", &format!("/media/{token}"), BIND, Some(&token)),
        ] {
            let response = send(r).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_not_exposed(&bytes, &[&token, &local]);
        }
        let response = send(req("GET", "/api/feeds/latest?kind=home", BIND, Some(&token))).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["error"], "resource not found");

        // The rejected Range must not reach the shared media handler at all.
        let logs = h.core.logs(50);
        assert!(!logs["events"].as_array().unwrap().iter().any(|event| event["event"] == "media.served"));
        assert_not_exposed(logs.to_string().as_bytes(), &[&token, &local]);

        for (range, expected) in [(None, Value::Null), (Some("bytes=12-34"), json!({"start": 12, "end": 34}))] {
            let mut r = req("GET", "/media/aaaaaaaaaaa.360", BIND, Some(&token));
            if let Some(range) = range {
                r.headers_mut().insert(header::RANGE, HeaderValue::from_static(range));
            }
            let response = send(r).await.unwrap();
            assert_eq!(response.status(), if range.is_some() { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK });
            let logs = h.core.logs(50);
            let logged = logs["events"].as_array().unwrap().iter().rev()
                .find(|event| event["event"] == "media.served").unwrap();
            assert_eq!(logged["data"]["range"], expected);
            assert_not_exposed(logs.to_string().as_bytes(), &[&token, &local]);
        }

        let router = crate::router(h.core.clone());
        let mut r = req("GET", "/media/aaaaaaaaaaa.360", "127.0.0.1", Some(&local));
        r.headers_mut().insert(header::RANGE, HeaderValue::from_static("bytes=12-34"));
        assert_eq!(router.clone().oneshot(r).await.unwrap().status(), StatusCode::PARTIAL_CONTENT);
        let mut r = req("GET", &format!("/h/{local}/fixture12345/init.mp4"), "127.0.0.1", None);
        r.headers_mut().insert(header::RANGE, HeaderValue::from_static("bytes=12-34"));
        assert_eq!(router.oneshot(r).await.unwrap().status(), StatusCode::NOT_FOUND);
        let logs = h.core.logs(50);
        for name in ["media.served", "hls.served"] {
            let logged = logs["events"].as_array().unwrap().iter().rev()
                .find(|event| event["event"] == name).unwrap();
            assert_eq!(logged["data"]["range"], "bytes=12-34");
        }
        assert_not_exposed(logs.to_string().as_bytes(), &[&token, &local]);
    }

    #[tokio::test]
    async fn bridge_tools_use_the_core_snapshot_without_probing() {
        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let bridge = write_private(&token_file);
        let app = configured(Some("bridge"), BIND, BIND, &token_file).unwrap().unwrap().into_router(h.core.clone());

        // The helper appears after Core computed its tool snapshot. If the
        // bridge probes it, the returned version changes and the marker exists.
        let cached = h.core.tools();
        assert!(!cached.ytdlp.installed);
        let tool = h.core.paths.bin_dir.join("yt-dlp");
        fs::write(&tool, "#!/bin/sh\ntouch \"$0.probed\"\necho 2026.01.01\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        let marker = h.core.paths.bin_dir.join("yt-dlp.probed");
        let response = app.clone().oneshot(req("GET", "/api/tools", BIND, Some(&bridge))).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let mut expected = serde_json::to_value(cached).unwrap();
        expected["ytdlp"].as_object_mut().unwrap().remove("error");
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(), expected);
        let head = app.oneshot(req("HEAD", "/api/tools", BIND, Some(&bridge))).await.unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(head.headers()[header::CONTENT_LENGTH], bytes.len().to_string().as_str());
        assert!(head.into_body().collect().await.unwrap().to_bytes().is_empty());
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
        let id = h.core.content.add_snapshot("search", Some(&raw_source), None, h.core.now(), &[
            Item { video_id: "aaaaaaaaaaa".into(), thumbnail: Some(raw_thumb), ..Item::default() },
        ]).unwrap();
        let app = configured(Some("bridge"), BIND, BIND, &token_file).unwrap().unwrap().into_router(h.core.clone());
        let response = app.oneshot(req("GET", &format!("/api/feeds/{id}"), BIND, Some(&bridge))).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_not_exposed(&bytes, &[&opaque]);
        let view: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(view["source_url"], "https://www.youtube.com/results");
        assert_eq!(view["items"][0]["source_url"], "https://www.youtube.com/watch?v=aaaaaaaaaaa");
        assert_eq!(view["items"][0]["thumbnail"], "/thumb/aaaaaaaaaaa");
    }

    #[tokio::test]
    async fn bridge_redacts_both_credentials_and_url_encoded_forms_from_stored_metadata() {
        let h = harness();
        let local = h.core.token();
        let token_file = h._dir.path().join("bridge");
        let bridge = format!("{}+/=", random_token());
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&token_file).unwrap();
        writeln!(file, "{bridge}").unwrap();
        drop(file);
        let encoded_local: String = local.bytes().map(|b| format!("%{b:02x}")).collect();
        let encoded_bridge = bridge.replace('+', "%2B").replace('/', "%2f").replace('=', "%3D");
        let query = format!("display {local} term");
        h.core.content.add_snapshot("search", None, Some(&query), h.core.now(), &[
            Item { video_id: "aaaaaaaaaaa".into(), title: format!("Before {bridge} after"),
                channel: Some(format!("Before {encoded_local} after")), badge: Some(format!("Before {encoded_bridge} after")),
                published_text: Some("Safe text".into()), ..Item::default() },
        ]).unwrap();
        let app = configured(Some("bridge"), BIND, BIND, &token_file).unwrap().unwrap().into_router(h.core.clone());
        let local_app = crate::router(h.core.clone());
        for path in ["/api/feeds", "/api/feeds/latest?kind=search"] {
            let response = app.clone().oneshot(req("GET", path, BIND, Some(&bridge))).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_not_exposed(&bytes, &[&local, &bridge, &encoded_local, &encoded_bridge]);
            let view: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let row = if view.is_array() { &view[0] } else { &view };
            assert_eq!(row.get("query"), Some(&serde_json::Value::Null));
            if !view.is_array() {
                for field in ["title", "channel", "badge"] { assert_eq!(view["items"][0][field], "[redacted]"); }
                assert_eq!(view["items"][0]["published_text"], "Safe text");
            }

            let response = local_app.clone().oneshot(req("GET", path, "127.0.0.1", Some(&local))).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let local_bytes = response.into_body().collect().await.unwrap().to_bytes();
            let local_view: serde_json::Value = serde_json::from_slice(&local_bytes).unwrap();
            let local_row = if local_view.is_array() { &local_view[0] } else { &local_view };
            assert!(local_row["query"].as_str() == Some(query.as_str()), "local snapshot query changed");
        }
    }

    #[tokio::test]
    async fn bridge_collection_limits_and_offsets_are_honored() {
        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let bridge = write_private(&token_file);
        let app = configured(Some("bridge"), BIND, BIND, &token_file).unwrap().unwrap().into_router(h.core.clone());
        let now = h.core.now();
        let items = ["aaaaaaaaaaa", "bbbbbbbbbbb"].map(|id| {
            h.core.video.insert_entry(&EntryRow::new(id, "360", "360", "manual", now)).unwrap();
            Item { video_id: id.into(), ..Item::default() }
        });
        let older = h.core.content.add_snapshot("home", None, None, 1, &items).unwrap();
        let newer = h.core.content.add_snapshot("home", None, None, 2, &items).unwrap();
        let details = format!("/api/feeds/{newer}");
        for (path, field, first, second) in [
            ("/api/entries?state=partial", "video_id", json!("aaaaaaaaaaa"), json!("bbbbbbbbbbb")),
            ("/api/library", "video_id", json!("aaaaaaaaaaa"), json!("bbbbbbbbbbb")),
            ("/api/jobs", "entry_id", json!("aaaaaaaaaaa.360"), json!("bbbbbbbbbbb.360")),
            ("/api/feeds?kind=home", "id", json!(newer), json!(older)),
            ("/api/feeds/latest?kind=home", "video_id", json!("aaaaaaaaaaa"), json!("bbbbbbbbbbb")),
            (details.as_str(), "video_id", json!("aaaaaaaaaaa"), json!("bbbbbbbbbbb")),
        ] {
            let separator = if path.contains('?') { '&' } else { '?' };
            for (offset, expected) in [(0, first), (1, second)] {
                let uri = format!("{path}{separator}limit=1&offset={offset}");
                let response = app.clone().oneshot(req("GET", &uri, BIND, Some(&bridge))).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK, "{uri}");
                assert_eq!(response.headers()["x-page-limit"], "1");
                assert_eq!(response.headers()["x-page-offset"], offset.to_string().as_str());
                assert_eq!(response.headers().get("x-next-offset").map(|v| v.to_str().unwrap()), (offset == 0).then_some("1"));
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                let view: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let rows = view.as_array().or_else(|| view["items"].as_array()).unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0][field], expected);
            }
        }
        for (query, limit) in [("", "200"), ("?limit=501", "500")] {
            let response = app.clone().oneshot(req("GET", &format!("/api/entries{query}"), BIND, Some(&bridge))).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()["x-page-limit"], limit);
        }
        for query in ["limit=0", "limit=-1", "limit=1&limit=2", "offset=-1", "offset=1000001", "%6cimit=1"] {
            let response = app.clone().oneshot(req("GET", &format!("/api/entries?{query}"), BIND, Some(&bridge))).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let local = h.core.token();
        let response = crate::router(h.core.clone()).oneshot(req("GET", "/api/entries?limit=1&offset=1", "127.0.0.1", Some(&local))).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get("x-page-limit").is_none());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(serde_json::from_slice::<Vec<serde_json::Value>>(&bytes).unwrap().len(), 2);
    }

    #[tokio::test]
    async fn bridge_collection_pages_ignore_oversized_lookahead_metadata() {
        use muninn_core::{content::KIND_ITEM, library_links::{LinkInput, LinksImport}};

        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let bridge = write_private(&token_file);
        let app = configured(Some("bridge"), BIND, BIND, &token_file).unwrap().unwrap().into_router(h.core.clone());
        let now = h.core.now();
        let first = "aaaaaaaaaaa";
        let second = "bbbbbbbbbbb";
        h.core.video.insert_entry(&EntryRow::new(first, "360", "360", "manual", now)).unwrap();
        h.core.video.insert_entry(&EntryRow::new(second, "360", "360", "manual", now)).unwrap();
        h.core.content.put_json(KIND_ITEM, first, &json!({"title": "Healthy"}), None, now).unwrap();

        let check_page = |path: &str, expected: &'static str| {
            let separator = if path.contains('?') { '&' } else { '?' };
            let healthy = req("GET", &format!("{path}{separator}limit=1"), BIND, Some(&bridge));
            let oversized = req("GET", &format!("{path}{separator}limit=1&offset=1"), BIND, Some(&bridge));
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
                h.core.content.put_json(KIND_ITEM, second, &json!({"title": "x".repeat(5 * 1024 * 1024)}), None, now).unwrap();
            } else {
                h.core.content.put_raw(KIND_ITEM, second, &vec![b'x'; 1024 * 1024 + 1], None, now).unwrap();
            }
            for path in ["/api/entries", "/api/entries?state=partial", "/api/library"] {
                check_page(path, first).await;
            }
        }

        // Also cover a saved-only lookahead after the last cached entry.
        h.core.video.delete_entry(&format!("{second}.360")).unwrap();
        h.core.import_links(LinksImport {
            items: vec![LinkInput::Url(format!("https://www.youtube.com/watch?v={second}"))],
            collection: "Saved".into(), dry_run: false,
        }).unwrap();
        check_page("/api/library", first).await;
    }

    #[tokio::test]
    async fn bridge_projects_success_bodies_without_changing_local_views() {
        let h = harness();
        let token_file = h._dir.path().join("bridge");
        let bridge = write_private(&token_file);
        let local = h.core.token();
        let app = configured(Some("bridge"), BIND, BIND, &token_file).unwrap().unwrap().into_router(h.core.clone());
        let local_app = crate::router(h.core.clone());

        let mut entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", h.core.now());
        entry.status = STATUS_FAILED.into();
        let diagnostic = format!("fixture stderr containing {local}");
        entry.error = Some(diagnostic.clone());
        h.core.video.insert_entry(&entry).unwrap();
        let raw_source = format!("https://{local}:{bridge}@www.youtube.com/results?auth={local}#{bridge}");
        let raw_thumbnail = format!("https://i.ytimg.com/example.jpg?signature={bridge}");
        let id = h.core.content.add_snapshot("search", Some(&raw_source), Some("display term"), h.core.now(), &[
            Item { video_id: entry.video_id.clone(), title: "A video".into(), thumbnail: Some(raw_thumbnail.clone()), ..Item::default() },
        ]).unwrap();
        let entry_path = format!("/api/entries/{}", entry.id);
        let feed_path = format!("/api/feeds/{id}");
        for (path, key, expected_id) in [
            ("/api/entries", "id", entry.id.as_str()),
            (entry_path.as_str(), "id", entry.id.as_str()),
            ("/api/jobs", "entry_id", entry.id.as_str()),
        ] {
            let response = app.clone().oneshot(req("GET", path, BIND, Some(&bridge))).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert_not_exposed(&bytes, &[&local, &bridge]);
            let view: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let row = if view.is_array() { &view[0] } else { &view };
            assert_eq!(row[key].as_str(), Some(expected_id));
            assert_eq!(row["status"], STATUS_FAILED);
            assert!(row.get("error").is_none());
            assert!(row.get("stderr").is_none());

            let response = local_app.clone().oneshot(req("GET", path, "127.0.0.1", Some(&local))).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let local_bytes = response.into_body().collect().await.unwrap().to_bytes();
            let local_view: serde_json::Value = serde_json::from_slice(&local_bytes).unwrap();
            let local_row = if local_view.is_array() { &local_view[0] } else { &local_view };
            assert!(local_row["error"].as_str() == Some(diagnostic.as_str()), "local diagnostics changed");

            let head = app.clone().oneshot(req("HEAD", path, BIND, Some(&bridge))).await.unwrap();
            assert_eq!(head.status(), StatusCode::OK);
            assert_eq!(head.headers()[header::CONTENT_LENGTH], bytes.len().to_string().as_str());
            assert!(head.into_body().collect().await.unwrap().to_bytes().is_empty());
        }
        for path in ["/api/feeds", "/api/feeds/latest?kind=search", feed_path.as_str()] {
            let response = app.clone().oneshot(req("GET", path, BIND, Some(&bridge))).await.unwrap();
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
                assert_eq!(row["items"][0]["source_url"], "https://www.youtube.com/watch?v=aaaaaaaaaaa");
            }

            let response = local_app.clone().oneshot(req("GET", path, "127.0.0.1", Some(&local))).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let local_bytes = response.into_body().collect().await.unwrap().to_bytes();
            let local_view: serde_json::Value = serde_json::from_slice(&local_bytes).unwrap();
            let local_row = if local_view.is_array() { &local_view[0] } else { &local_view };
            assert!(local_row["source_url"].as_str() == Some(raw_source.as_str()), "local source URL changed");
            assert_eq!(local_row["query"], "display term");
            if !local_view.is_array() {
                assert!(local_row["items"][0]["thumbnail"].as_str() == Some(raw_thumbnail.as_str()), "local thumbnail URL changed");
            }
        }

        let promote_path = format!("{entry_path}/promote");
        let promoted = app.clone().oneshot(req("POST", &promote_path, BIND, Some(&bridge))).await.unwrap();
        assert_eq!(promoted.status(), StatusCode::OK);
        let bytes = promoted.into_body().collect().await.unwrap().to_bytes();
        assert_not_exposed(&bytes, &[&local, &bridge]);
        let promoted: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(promoted["entry"]["protected"], true);
        assert!(promoted["entry"].get("error").is_none());

        let mut cache = req("POST", "/api/cache", BIND, Some(&bridge));
        *cache.body_mut() = Body::from(r#"{"video_id":"bbbbbbbbbbb","quality":"360","protect":true}"#);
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
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        response
    }

    fn wire_request(method: &str, uri: &str, host: &str, token: Option<&str>, fields: &str) -> String {
        let auth = token.map_or(String::new(), |token| format!("Authorization: Bearer {token}\r\n"));
        format!("{method} {uri} HTTP/1.1\r\nHost: {host}\r\n{auth}{fields}Connection: close\r\n\r\n")
    }

    fn split_wire(response: &[u8]) -> (&str, &[u8]) {
        let boundary = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (std::str::from_utf8(&response[..boundary]).unwrap(), &response[boundary + 4..])
    }

    fn assert_not_exposed(response: &[u8], secrets: &[&str]) {
        let text = String::from_utf8_lossy(response);
        assert!(secrets.iter().all(|secret| !text.contains(*secret)), "credential escaped bridge");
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
        let service = crate::Service::start(CoreConfig {
            data_dir: dir.path().into(), tool_dirs: Some(vec![]), fetcher: Some(Arc::new(NoNetwork)),
            youtube_cookie_reader: Some(reader.clone()), ..CoreConfig::default()
        }, 0).unwrap();
        let token_file = dir.path().join("bridge");
        let bridge_token = write_private(&token_file);
        let local_token = service.core.token();
        let bridge = || configured(Some("bridge"), BIND, BIND, &token_file).unwrap().unwrap();
        let discovery = dir.path().join("service.json");
        let before = fs::read(&discovery).unwrap();
        let proxy = service.proxy.as_ref().expect("capture proxy must start").addr;
        let deadlines = (Duration::from_secs(1), Duration::from_secs(1), Duration::from_secs(10));
        let test_addr = "127.0.0.1:0".parse().unwrap();
        let symlink_path = dir.path().join("bridge-link");
        symlink(&token_file, &symlink_path).unwrap();
        let linked_bridge = || configured(Some("bridge"), BIND, BIND, &symlink_path).unwrap().unwrap();
        assert_eq!(linked_bridge().start_on_test_socket(test_addr, &service, deadlines),
            Err("missing or invalid private credential"));
        let linked_app = linked_bridge().into_router(service.core.clone());
        let response = service._runtime.block_on(linked_app.oneshot(
            req("GET", "/api/session", BIND, Some(&bridge_token)),
        )).unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        fs::set_permissions(&token_file, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(bridge().start_on_test_socket(test_addr, &service, deadlines),
            Err("missing or invalid private credential"));
        fs::set_permissions(&token_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(bridge().start_on_test_socket(service.addr, &service, deadlines),
            Err("could not open configured socket"));
        let core_token_file = dir.path().join("core-token-copy");
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(&core_token_file).unwrap();
        writeln!(file, "{local_token}").unwrap();
        drop(file);
        let core_token_bridge = configured(Some("bridge"), BIND, BIND, &core_token_file).unwrap().unwrap();
        assert_eq!(core_token_bridge.start_on_test_socket(test_addr, &service, deadlines),
            Err("missing or invalid private credential"));
        let local_host = service.addr.to_string();
        let local_request = wire_request("GET", "/api/entries", &local_host, Some(&local_token), "");
        assert!(split_wire(&exchange(service.addr, &local_request)).0.starts_with("HTTP/1.1 200 "));
        let proxy_request = wire_request("GET", &format!("http://{local_host}/api/entries"),
            &local_host, Some(&local_token), "");
        assert!(split_wire(&exchange(proxy, &proxy_request)).0.starts_with("HTTP/1.1 200 "));
        let wrong_local = wire_request("GET", "/api/entries", &local_host, Some(&bridge_token), "");
        assert!(split_wire(&exchange(service.addr, &wrong_local)).0.starts_with("HTTP/1.1 401 "));

        let remote_addr = bridge().start_on_test_socket(test_addr, &service, deadlines).unwrap();
        assert_ne!(remote_addr, service.addr);
        assert_ne!(remote_addr, proxy);
        let unauthenticated = wire_request("GET", "/api/entries", BIND, None, "");
        assert!(split_wire(&exchange(remote_addr, &unauthenticated)).0.starts_with("HTTP/1.1 401 "));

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
        let mut local_entries: serde_json::Value = serde_json::from_slice(split_wire(&local_response).1).unwrap();
        assert!(local_entries[0].as_object_mut().unwrap().remove("error").is_some());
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
        assert!(head_headers.lines().any(|line| line == expected_length.as_str()));
        assert!(head_body.is_empty());
        let media = format!("/media/{}", entry.id);
        assert!(entries[0]["media_url"].as_str() == Some(media.as_str()), "media URL must be a bare path");
        let get_media = wire_request("GET", &media, BIND, Some(&bridge_token), "Range: bytes=0-8\r\n");
        let response = exchange(remote_addr, &get_media);
        assert_not_exposed(&response, &[&local_token, &bridge_token]);
        let (headers, body) = split_wire(&response);
        assert!(headers.starts_with("HTTP/1.1 206 "));
        assert!(headers.to_ascii_lowercase().contains("content-range: bytes 0-8/"));
        assert!(!headers.to_ascii_lowercase().contains("location:"));
        assert_eq!(body, &data[..9]);
        assert!(split_wire(&exchange(proxy, &proxy_request)).0.starts_with("HTTP/1.1 200 "));
        assert_eq!(service.core.port(), service.addr.port());
        assert!(fs::read(discovery).unwrap() == before, "discovery must be unchanged");
        assert!(service.core.check_token(&local_token));
        assert!(Arc::ptr_eq(service.core.youtube_cookie_reader.read().unwrap().as_ref().unwrap(), &reader));

        // The socket layer rejects incomplete headers without reaching the router.
        let mut slow = TcpStream::connect(remote_addr).unwrap();
        slow.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        slow.write_all(b"GET /api/entries HTTP/1.1\r\nHost: ").unwrap();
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
