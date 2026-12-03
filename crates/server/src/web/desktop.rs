//! Mac opt-in: the trusted gateway supplies a bearer over the tailnet. This
//! listener has no browser shell, login, cookies, or forwarded identity trust.
use super::{allowed, error, harden, incomplete_media, Core, Response};
use axum::{
    body::{self, Body},
    extract::{Request, State},
    http::{header, uri::Authority, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::IntoResponse,
    Json, Router,
};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use muninn_core::{quality::Quality, range::{self, ByteRange}, util::{ct_eq, valid_video_id}};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    ffi::CStr,
    fs::OpenOptions,
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    runtime::Handle,
    sync::Semaphore,
    time::{self, Instant},
};
use tower::ServiceExt;

const BAD_CONFIG: &str = "invalid configuration";
const BAD_SECRET: &str = "missing or invalid private credential";
const BAD_INTERFACE: &str = "configured address is not assigned to an active tailnet interface";
const BIND_FAILED: &str = "could not open configured socket";
pub(super) const CREDENTIAL_TTL: Duration = Duration::from_secs(2);
const AUTH_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 64;
const MAX_BODY_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy)]
struct Deadlines {
    headers: Duration,
    body: Duration,
    idle: Duration,
}

const DEADLINES: Deadlines = Deadlines {
    headers: Duration::from_secs(5),
    body: Duration::from_secs(5),
    idle: Duration::from_secs(60),
};

struct CachedCredential {
    checked_at: Instant,
    secret: Option<String>,
}

struct Credential {
    path: PathBuf,
    cached: Mutex<Option<CachedCredential>>,
    refresh: Arc<Semaphore>,
}

impl Credential {
    fn new(path: PathBuf, cached: Option<CachedCredential>) -> Self {
        Self { path, cached: Mutex::new(cached), refresh: Arc::new(Semaphore::new(1)) }
    }

    fn matches_if_fresh(&self, provided: &str) -> Option<bool> {
        let cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = cached.as_ref().filter(|v| v.checked_at.elapsed() < CREDENTIAL_TTL)?;
        Some(fresh.secret.as_deref().is_some_and(|secret| ct_eq(provided, secret)))
    }

    async fn accepts(self: &Arc<Self>, provided: &str) -> Result<bool, StatusCode> {
        if let Some(valid) = self.matches_if_fresh(provided) {
            return Ok(valid);
        }
        // Never queue a second refresh. In particular a client cancelling its
        // request doesn't drop the permit while its blocking work is pending.
        let permit = self.refresh.clone().try_acquire_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        if let Some(valid) = self.matches_if_fresh(provided) {
            return Ok(valid);
        }
        let this = self.clone();
        let refresh = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            // Measure freshness from before the open: a delayed read cannot
            // extend the validity of a credential from an old inode.
            let checked_at = Instant::now();
            let secret = read_private_secret(&this.path).ok();
            *this.cached.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(CachedCredential { checked_at, secret });
        });
        if !time::timeout(AUTH_TIMEOUT, refresh).await.is_ok_and(|result| result.is_ok()) {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        Ok(self.matches_if_fresh(provided).unwrap_or(false))
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let values = headers.get_all(header::AUTHORIZATION);
    let mut values = values.iter();
    let (scheme, value) = values.next()?.to_str().ok()?.split_once(' ')?;
    (values.next().is_none() && scheme.eq_ignore_ascii_case("bearer") && valid_bearer(value))
        .then_some(value)
}

fn valid_bearer(secret: &str) -> bool {
    (32..=256).contains(&secret.len()) && secret.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
    })
}

fn read_private_secret(path: &Path) -> Result<String, &'static str> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path).map_err(|_| BAD_SECRET)?;
    let meta = file.metadata().map_err(|_| BAD_SECRET)?;
    // SAFETY: geteuid has no arguments or preconditions.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o7777 != 0o600 || meta.len() > 1024 {
        return Err(BAD_SECRET);
    }
    #[cfg(target_os = "macos")]
    if !no_extended_acl(&file) {
        return Err(BAD_SECRET);
    }
    let mut secret = String::new();
    file.take(1025).read_to_string(&mut secret).map_err(|_| BAD_SECRET)?;
    let trimmed = secret.trim();
    if secret.len() > 1024 || !valid_bearer(trimmed) {
        return Err(BAD_SECRET);
    }
    Ok(trimmed.to_owned())
}

#[cfg(target_os = "macos")]
fn no_extended_acl(file: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x100;
    extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut libc::c_void;
        fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
    }
    // SAFETY: query the live, validated descriptor. Any resulting ACL belongs
    // to us and must be released with acl_free. Fail closed on inspection errors.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        return io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT);
    }
    unsafe { acl_free(acl) };
    false
}

fn is_tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            first == 100 && (64..=127).contains(&second)
        }
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

fn has_interface(ip: IpAddr, check_interface: impl Fn(&CStr, libc::c_uint) -> bool) -> bool {
    struct Interfaces(*mut libc::ifaddrs);
    impl Drop for Interfaces {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: this is the original getifaddrs result, still owned by us.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }
    let mut list = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return false;
    }
    let list = Interfaces(list);
    let mut next = list.0;
    // SAFETY: all non-null pointers are in the live getifaddrs list; the
    // sockaddr family (and length on macOS) determine which struct to read.
    unsafe {
        while let Some(ifa) = next.as_ref() {
            next = ifa.ifa_next;
            let Some(addr) = ifa.ifa_addr.as_ref() else { continue };
            if ifa.ifa_name.is_null() || !check_interface(CStr::from_ptr(ifa.ifa_name), ifa.ifa_flags) {
                continue;
            }
            #[cfg(target_os = "macos")]
            let long_enough = |len| usize::from(addr.sa_len) >= len;
            #[cfg(not(target_os = "macos"))]
            let long_enough = |_: usize| true;
            let found = match libc::c_int::from(addr.sa_family) {
                libc::AF_INET if long_enough(std::mem::size_of::<libc::sockaddr_in>()) => {
                    let v4 = &*ifa.ifa_addr.cast::<libc::sockaddr_in>();
                    IpAddr::V4(Ipv4Addr::from(v4.sin_addr.s_addr.to_ne_bytes()))
                }
                libc::AF_INET6 if long_enough(std::mem::size_of::<libc::sockaddr_in6>()) => {
                    let v6 = &*ifa.ifa_addr.cast::<libc::sockaddr_in6>();
                    IpAddr::V6(Ipv6Addr::from(v6.sin6_addr.s6_addr))
                }
                _ => continue,
            };
            if found == ip {
                return true;
            }
        }
    }
    false
}

fn tailnet_interface(name: &CStr, flags: libc::c_uint) -> bool {
    let required = (libc::IFF_UP | libc::IFF_POINTOPOINT) as libc::c_uint;
    // Tailscale's macOS tunnel is a utun, not a physical/LAN interface.
    // Darwin doesn't report a utun's owning VPN in getifaddrs. Operators must
    // use their Tailscale IP and restrict access to the gateway in tailnet policy.
    flags & required == required && name.to_bytes().strip_prefix(b"utun")
        .is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
}

pub(crate) struct DesktopRemote {
    addr: SocketAddr,
    authority: String,
    token_file: PathBuf,
}

impl DesktopRemote {
    /// Disabled unless MUNINN_DESKTOP_REMOTE=bridge (or unset/0 to disable).
    /// Set MUNINN_DESKTOP_REMOTE_BIND to the Mac's Tailscale IP and a fixed port,
    /// MUNINN_DESKTOP_REMOTE_HOST to the exact Host the gateway will send,
    /// and MUNINN_DESKTOP_REMOTE_TOKEN_FILE to a mode-0600 file under a private
    /// directory. The tailnet policy must restrict that socket to the gateway.
    /// Keep browser/CSRF checks at the gateway; don't forward Origin or browser
    /// credentials. Replace or delete the file to revoke access within the TTL.
    #[cfg(target_os = "macos")]
    pub(crate) fn from_env() -> Result<Option<Self>, &'static str> {
        Self::configured(|key| std::env::var_os(key))
    }

    pub(super) fn configured(
        var: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Option<Self>, &'static str> {
        let Some(mode) = var("MUNINN_DESKTOP_REMOTE") else { return Ok(None); };
        if mode == "0" { return Ok(None); }
        if mode != "bridge" { return Err(BAD_CONFIG); }
        let required = |key| var(key).and_then(|value| value.into_string().ok()).ok_or(BAD_CONFIG);
        let addr: SocketAddr = required("MUNINN_DESKTOP_REMOTE_BIND")?.parse().map_err(|_| BAD_CONFIG)?;
        let token_file = var("MUNINN_DESKTOP_REMOTE_TOKEN_FILE").map(PathBuf::from).ok_or(BAD_CONFIG)?;
        let host = required("MUNINN_DESKTOP_REMOTE_HOST")?;
        let authority: Authority = host.parse().map_err(|_| BAD_CONFIG)?;
        if addr.port() == 0 || !is_tailnet(addr.ip()) || host.contains('@')
            || authority.as_str() != host || authority.host().is_empty()
            || (authority.host() != host && authority.port_u16().is_none_or(|port| port == 0))
        {
            return Err(BAD_CONFIG);
        }
        Ok(Some(Self { addr, authority: host, token_file }))
    }

    pub(crate) fn start(self, core: Arc<Core>, runtime: &Handle) -> Result<(), &'static str> {
        if !has_interface(self.addr.ip(), tailnet_interface) {
            return Err(BAD_INTERFACE);
        }
        self.listen(core, runtime, DEADLINES).map(|_| ())
    }

    fn listen(self, core: Arc<Core>, runtime: &Handle, deadlines: Deadlines) -> Result<SocketAddr, &'static str> {
        let checked_at = Instant::now();
        let secret = read_private_secret(&self.token_file)?;
        if core.check_token(&secret) { return Err(BAD_SECRET); }
        let socket = TcpListener::bind(self.addr).map_err(|_| BIND_FAILED)?;
        let addr = socket.local_addr().map_err(|_| BIND_FAILED)?;
        socket.set_nonblocking(true).map_err(|_| BIND_FAILED)?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(socket).map_err(|_| BIND_FAILED)?
        };
        let app = self.router(core, Some(CachedCredential { checked_at, secret: Some(secret) }), deadlines);
        runtime.spawn(serve(listener, app, deadlines));
        Ok(addr)
    }

    fn router(self, core: Arc<Core>, cached: Option<CachedCredential>, deadlines: Deadlines) -> Router {
        let state = Arc::new(DesktopState {
            inner: crate::router(core.clone()), core, authority: self.authority,
            credential: Arc::new(Credential::new(self.token_file, cached)), deadlines,
        });
        Router::new().fallback(dispatch).with_state(state)
    }

    // Uses the same credential checks, socket bind and server as production;
    // only the test address/interface policy and timeout durations differ.
    #[cfg(test)]
    pub(super) fn start_on_test_socket(
        mut self, addr: SocketAddr, service: &crate::Service, deadlines: (Duration, Duration, Duration),
    ) -> Result<SocketAddr, &'static str> {
        assert!(addr.ip().is_loopback());
        self.addr = addr;
        let (headers, body, idle) = deadlines;
        self.listen(service.core.clone(), service._runtime.handle(), Deadlines { headers, body, idle })
    }

    #[cfg(test)]
    pub(super) fn into_router(self, core: Arc<Core>) -> Router {
        self.router(core, None, DEADLINES)
    }
}

async fn serve(listener: tokio::net::TcpListener, app: Router, deadlines: Deadlines) {
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (socket, _) = match listener.accept().await {
            Ok(result) => result,
            Err(_) => {
                time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else { continue };
        let app = app.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let mut http = http1::Builder::new();
            http.timer(TokioTimer::new()).header_read_timeout(deadlines.headers)
                .max_headers(32).max_buf_size(16 * 1024);
            let last_write = Arc::new(Mutex::new(Instant::now()));
            let io = TokioIo::new(WriteProgress { socket, last_write: last_write.clone() });
            let handler = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                app.clone().oneshot(req.map(Body::new))
            });
            // Bound stalls in the body producer AND a peer that stops reading.
            // Active streams can run indefinitely; there is no playback deadline.
            tokio::select! {
                _ = http.serve_connection(io, handler) => {},
                _ = close_when_idle(last_write, deadlines.idle) => {},
            }
        });
    }
}

async fn close_when_idle(last_write: Arc<Mutex<Instant>>, idle: Duration) {
    loop {
        let deadline = *last_write.lock().unwrap_or_else(|e| e.into_inner()) + idle;
        if deadline <= Instant::now() { return; }
        time::sleep_until(deadline).await;
    }
}

struct WriteProgress {
    socket: tokio::net::TcpStream,
    last_write: Arc<Mutex<Instant>>,
}

impl AsyncRead for WriteProgress {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_read(cx, buf)
    }
}

impl AsyncWrite for WriteProgress {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.socket).poll_write(cx, buf);
        if matches!(result, Poll::Ready(Ok(n)) if n > 0) {
            *self.last_write.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

struct DesktopState {
    core: Arc<Core>,
    inner: Router,
    authority: String,
    credential: Arc<Credential>,
    deadlines: Deadlines,
}

async fn dispatch(State(state): State<Arc<DesktopState>>, req: Request) -> Response {
    let head = req.method() == Method::HEAD;
    let mut response = authorize_and_forward(&state, req).await;
    if head { *response.body_mut() = Body::empty(); }
    harden(response)
}

fn unauthorized() -> Response {
    error(StatusCode::UNAUTHORIZED, "bridge authentication required")
}

async fn authenticate(state: &DesktopState, provided: &str) -> Result<(), Response> {
    match state.credential.accepts(provided).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(unauthorized()),
        Err(status) => Err(error(status, "bridge authentication temporarily busy")),
    }
}

async fn authorize_and_forward(state: &DesktopState, req: Request) -> Response {
    let headers = req.headers();
    let hosts = headers.get_all(header::HOST);
    let mut hosts = hosts.iter();
    if !hosts.next().is_some_and(|v| v.as_bytes() == state.authority.as_bytes())
        || hosts.next().is_some() || req.uri().authority().is_some_and(|v| v.as_str() != state.authority)
        || headers.contains_key(header::ORIGIN)
    {
        return error(StatusCode::FORBIDDEN, "unexpected Host or Origin");
    }
    let Ok(uri) = clean_uri(req.uri()) else {
        return error(StatusCode::BAD_REQUEST, "unsupported query parameter");
    };
    let Some(provided) = bearer(headers).filter(|v| !state.core.check_token(v)) else {
        return unauthorized();
    };
    if let Err(rejection) = authenticate(state, provided).await {
        return rejection;
    }
    let probe = uri.path() == "/api/session";
    if probe && !matches!(*req.method(), Method::GET | Method::HEAD) {
        return error(StatusCode::METHOD_NOT_ALLOWED, "operation not exposed by this server");
    }
    if !probe && !allowed(req.method(), uri.path()) {
        return error(StatusCode::NOT_FOUND, "operation not exposed by this server");
    }
    let core_token = state.core.token();
    let provided = provided.to_owned();
    let contains_credential = |text: &str| text.contains(provided.as_str()) || text.contains(core_token.as_str());
    if contains_credential(uri.path()) || !valid_route_ids(uri.path()) {
        return error(StatusCode::BAD_REQUEST, "invalid operation path");
    }
    let range = match clean_range(headers, uri.path()) {
        Ok(range) => range,
        Err(()) => return error(StatusCode::BAD_REQUEST, "invalid byte range"),
    };
    let method = req.method().clone();
    let body = req.into_body();
    let bytes = match time::timeout(state.deadlines.body, body::to_bytes(body, MAX_BODY_BYTES)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return error(StatusCode::PAYLOAD_TOO_LARGE, "invalid or oversized request body"),
        Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "request body deadline exceeded"),
    };
    let body = if uri.path() == "/api/cache" {
        match clean_cache_request(&bytes, contains_credential) {
            Some(body) => body,
            None => return error(StatusCode::BAD_REQUEST, "invalid cache request"),
        }
    } else if bytes.is_empty() {
        Body::empty()
    } else {
        return error(StatusCode::BAD_REQUEST, "request body not allowed");
    };
    // A slow but otherwise valid upload must not dispatch with a credential
    // whose cache window has elapsed while reading the body.
    if let Err(rejection) = authenticate(state, &provided).await {
        return rejection;
    }
    if probe {
        return Json(json!({"ok":true,"mode":"server-pwa","auth_mode":"machine",
            "login_required":false,"version":muninn_core::VERSION})).into_response();
    }
    if let Some(rejection) = incomplete_media(&state.core, uri.path()) {
        return rejection;
    }
    // Forward only constructed headers and validated fields. Never reuse the
    // original request (including its cookie, URI authority, or extensions).
    let mut authorization: HeaderValue = format!("Bearer {core_token}").parse().expect("ASCII Core token");
    authorization.set_sensitive(true);
    let mut inner = axum::http::Request::builder().method(method).uri(uri.clone())
        .header(header::HOST, "127.0.0.1").header(header::AUTHORIZATION, authorization);
    if uri.path() == "/api/cache" {
        inner = inner.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(range) = range {
        inner = inner.header(header::RANGE, range);
    }
    let inner = inner.body(body).expect("validated request");
    let response = state.inner.clone().oneshot(inner).await.unwrap_or_else(|never| match never {});
    remote_response(response)
}

// The broad shared allowlist describes the route shape. The desktop bridge
// also restricts these segments to their actual Core ID formats.
fn valid_route_ids(path: &str) -> bool {
    use muninn_core::videodb::split_entry_id;
    if let Some(id) = path.strip_prefix("/media/") {
        return split_entry_id(id).is_some();
    }
    if let Some(tail) = path.strip_prefix("/api/entries/") {
        let id = tail.split('/').next().unwrap_or_default();
        return split_entry_id(id).is_some();
    }
    if let Some(id) = path.strip_prefix("/api/feeds/") {
        return id == "latest" || (id.len() <= 19 && id.bytes().all(|b| b.is_ascii_digit())
            && id.parse::<i64>().is_ok_and(|n| n > 0));
    }
    true
}

// Only these public enum/number filters are passed through, never a free-form
// value or duplicate/encoded key. Rebuild an origin-form URI for the inner API.
fn clean_uri(uri: &Uri) -> Result<Uri, ()> {
    let path = uri.path();
    let mut query: Vec<(&str, String)> = Vec::new();
    if let Some(raw) = uri.query().filter(|q| !q.is_empty()) {
        for pair in raw.split('&') {
            let (key, value) = pair.split_once('=').ok_or(())?;
            if query.iter().any(|(previous, _)| *previous == key) { return Err(()); }
            let value = match (path, key) {
                ("/api/entries", "state") if matches!(value, "" | "complete" | "partial" | "protected" | "speculative") => value.to_owned(),
                ("/api/feeds", "limit") if !value.is_empty() && value.len() <= 3
                    && value.bytes().all(|b| b.is_ascii_digit()) => value.parse::<u16>().map_err(|_| ())?.clamp(1, 500).to_string(),
                ("/api/feeds" | "/api/feeds/latest", "kind") if matches!(value,
                    "home" | "subscriptions" | "search" | "related" | "channel" | "other" |
                    "tiktok-for-you" | "tiktok-following" | "tiktok-profile" | "tiktok-search" | "tiktok-related") => value.to_owned(),
                _ => return Err(()),
            };
            query.push((key, value));
        }
    }
    let mut clean = path.to_owned();
    for (index, (key, value)) in query.into_iter().enumerate() {
        clean.push(if index == 0 { '?' } else { '&' });
        clean.push_str(key);
        clean.push('=');
        clean.push_str(&value);
    }
    clean.parse().map_err(|_| ())
}

fn clean_range(headers: &HeaderMap, path: &str) -> Result<Option<String>, ()> {
    // Range and If-Range aren't needed for any API route. Don't pass either
    // through verbatim, not even for media.
    if !path.starts_with("/media/") { return Ok(None); }
    let values = headers.get_all(header::RANGE);
    let mut values = values.iter();
    let Some(value) = values.next() else { return Ok(None); };
    if values.next().is_some() { return Err(()); }
    let value = value.to_str().map_err(|_| ())?;
    if value.len() > 64 { return Err(()); }
    let normalized = match range::parse_range(value).ok_or(())? {
        ByteRange::From { start, end: Some(end) } => format!("bytes={start}-{end}"),
        ByteRange::From { start, end: None } => format!("bytes={start}-"),
        ByteRange::Suffix(n) => format!("bytes=-{n}"),
    };
    Ok(Some(normalized))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CacheRequest {
    video_id: String,
    quality: Option<String>,
    title: Option<String>,
    #[serde(default)]
    protect: bool,
}

fn clean_cache_request(bytes: &[u8], contains_credential: impl Fn(&str) -> bool) -> Option<Body> {
    let mut cache: CacheRequest = serde_json::from_slice(bytes).ok()?;
    if !valid_video_id(&cache.video_id)
        || cache.title.as_deref().is_some_and(|t| t.len() > 1024 || contains_credential(t))
    {
        return None;
    }
    if let Some(quality) = &mut cache.quality {
        *quality = Quality::parse(quality)?.as_str().to_owned();
    }
    Some(Body::from(serde_json::to_vec(&cache).ok()?))
}

fn remote_response(mut response: Response) -> Response {
    let status = response.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        // The inner range handler's empty 416 carries only the representation
        // size, not the requested range. Retain the protocol-required metadata.
        let size = response.headers().get(header::CONTENT_RANGE).cloned();
        response = Response::new(Body::empty());
        *response.status_mut() = status;
        if let Some(size) = size { response.headers_mut().insert(header::CONTENT_RANGE, size); }
    } else if !status.is_success() {
        let (status, message) = match status {
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => (status, "invalid request"),
            StatusCode::NOT_FOUND => (status, "resource not found"),
            StatusCode::CONFLICT => (status, "operation conflicts with current state"),
            StatusCode::SERVICE_UNAVAILABLE => (status, "resource unavailable"),
            s if s.is_client_error() || s.is_server_error() => (s, "operation failed"),
            _ => (StatusCode::BAD_GATEWAY, "unexpected response"),
        };
        return error(status, message);
    }
    // No redirects, cookies, links, or unexpected headers cross the bridge.
    let headers = std::mem::take(response.headers_mut());
    for name in [header::CONTENT_TYPE, header::CONTENT_LENGTH, header::ACCEPT_RANGES, header::CONTENT_RANGE] {
        if let Some(value) = headers.get(&name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_rejects_symlink_fifo_and_nonprivate_modes() {
        use std::{ffi::CString, fs, os::unix::{ffi::OsStrExt, fs::{symlink, PermissionsExt}}};

        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("private");
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&real).unwrap();
        {
            use std::io::Write;
            writeln!(file, "{}", muninn_core::util::random_token()).unwrap();
        }
        drop(file);
        assert!(read_private_secret(&real).is_ok());
        let link = dir.path().join("link");
        symlink(&real, &link).unwrap();
        assert!(read_private_secret(&link).is_err());
        let pipe = CString::new(dir.path().join("fifo").as_os_str().as_bytes()).unwrap();
        // SAFETY: pipe points to a valid, NUL-terminated temporary path.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        let fifo = dir.path().join("fifo");
        // Check the open flags without a writer on a separate thread, so a
        // regression cannot wedge the test process on a blocking FIFO open.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = tx.send(read_private_secret(&fifo).is_err()); });
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap());
        for mode in [0o400, 0o640, 0o604, 0o1600] {
            fs::set_permissions(&real, fs::Permissions::from_mode(mode)).unwrap();
            assert!(read_private_secret(&real).is_err(), "accepted mode {mode:o}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn credential_rejects_macos_extended_acl() {
        use std::{io::Write, process::Command};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private");
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).unwrap();
        writeln!(file, "{}", muninn_core::util::random_token()).unwrap();
        assert!(read_private_secret(&path).is_ok());
        assert!(Command::new("/bin/chmod").args(["+a", "everyone allow read"])
            .arg(&path).status().unwrap().success());
        assert_eq!(file.metadata().unwrap().mode() & 0o7777, 0o600);
        assert!(read_private_secret(&path).is_err());
    }

    #[tokio::test]
    async fn stale_credential_refresh_has_no_waiting_queue() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(), spawn_workers: false, tool_dirs: Some(vec![]),
            ..Default::default()
        }).unwrap();
        let credential = Arc::new(Credential::new(dir.path().join("not-read"), None));
        let _held = credential.refresh.try_acquire().unwrap();
        let state = DesktopState {
            inner: crate::router(core.clone()), core, authority: "bridge.test".into(),
            credential: credential.clone(), deadlines: DEADLINES,
        };
        let request = |auth: &str| axum::http::Request::builder().uri("/api/session")
            .header(header::HOST, "bridge.test").header(header::AUTHORIZATION, auth)
            .body(Body::empty()).unwrap();
        let foreign = muninn_core::util::random_token();
        let valid = authorize_and_forward(&state, request(&format!("Bearer {foreign}"))).await;
        assert_eq!(valid.status(), StatusCode::TOO_MANY_REQUESTS);
        let invalid = authorize_and_forward(&state, request("Bearer short")).await;
        assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
        assert!(credential.cached.lock().unwrap().is_none());
    }

    #[test]
    fn bind_check_uses_assigned_addresses_and_rejects_physical_interfaces() {
        let up = libc::IFF_UP as libc::c_uint;
        let flags = up | libc::IFF_POINTOPOINT as libc::c_uint;
        assert!(has_interface(Ipv4Addr::LOCALHOST.into(), |_, f| f & up != 0));
        assert!(!has_interface(Ipv4Addr::LOCALHOST.into(), tailnet_interface));
        assert!(tailnet_interface(c"utun12", flags));
        for name in [c"en0", c"lo0", c"utun", c"utunfoo"] {
            assert!(!tailnet_interface(name, flags));
        }
        assert!(!tailnet_interface(c"utun12", up));
    }
}
