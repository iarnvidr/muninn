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
use hyper::{body::Body as _, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use muninn_core::{quality::Quality, range::{self, ByteRange}, util::{ct_eq, valid_video_id}};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    ffi::CStr,
    fs::OpenOptions,
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::NonZeroU32,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpSocket},
    sync::Semaphore,
    time::{self, Instant},
};
use tower::ServiceExt;

const BAD_CONFIG: &str = "invalid configuration";
const BAD_SECRET: &str = "missing or invalid private credential";
const BAD_INTERFACE: &str = "configured address is not assigned to an active tailnet interface";
const AUTH_UNAVAILABLE: &str = "credential validation did not complete";
const BIND_FAILED: &str = "could not open configured socket";
pub(super) const CREDENTIAL_TTL: Duration = Duration::from_secs(2);
const AUTH_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 64;
const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_JSON_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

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
    fn new(path: PathBuf) -> Self {
        Self { path, cached: Mutex::new(None), refresh: Arc::new(Semaphore::new(1)) }
    }

    fn fresh<T>(&self, project: impl FnOnce(Option<&str>) -> T) -> Option<T> {
        let cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = cached.as_ref().filter(|v| v.checked_at.elapsed() < CREDENTIAL_TTL)?;
        Some(project(fresh.secret.as_deref()))
    }

    async fn accepts(self: &Arc<Self>, provided: &str) -> Result<bool, StatusCode> {
        self.ensure_fresh(AUTH_TIMEOUT, read_private_secret).await?;
        Ok(self.fresh(|secret| secret.is_some_and(|s| ct_eq(provided, s))).unwrap_or(false))
    }

    async fn validate_start(self: &Arc<Self>, core: &Core) -> Result<(), &'static str> {
        self.ensure_fresh(AUTH_TIMEOUT, read_private_secret).await.map_err(|_| AUTH_UNAVAILABLE)?;
        match self.fresh(|secret| secret.is_some_and(|s| !core.check_token(s))) {
            Some(true) => Ok(()),
            Some(false) => Err(BAD_SECRET),
            None => Err(AUTH_UNAVAILABLE),
        }
    }

    // Both startup and request authentication use this deadline and the same
    // single-flight permit. A timeout cannot stop a stalled filesystem call,
    // but no listener starts on a timeout and no second read can queue behind it.
    async fn ensure_fresh(
        self: &Arc<Self>, timeout: Duration,
        read: impl FnOnce(&Path) -> Result<String, &'static str> + Send + 'static,
    ) -> Result<(), StatusCode> {
        if self.fresh(|_| ()).is_some() {
            return Ok(());
        }
        let permit = self.refresh.clone().try_acquire_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        if self.fresh(|_| ()).is_some() {
            return Ok(());
        }
        let this = self.clone();
        // Measure freshness from before dispatch, so a delayed read cannot
        // extend the validity of a credential from an old inode.
        let checked_at = Instant::now();
        let refresh = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let secret = read(&this.path).ok();
            *this.cached.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(CachedCredential { checked_at, secret });
        });
        if !time::timeout(timeout, refresh).await.is_ok_and(|result| result.is_ok()) {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        Ok(())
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

fn interface_index(ip: IpAddr, check_interface: impl Fn(&CStr, libc::c_uint) -> bool) -> Option<NonZeroU32> {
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
        return None;
    }
    let list = Interfaces(list);
    let mut next = list.0;
    let mut index = None;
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
                let found_index = NonZeroU32::new(libc::if_nametoindex(ifa.ifa_name))?;
                if index.is_some_and(|previous| previous != found_index) {
                    return None; // ambiguous address; do not arbitrarily pick a tunnel
                }
                index = Some(found_index);
            }
        }
    }
    index
}

fn tailnet_interface(name: &CStr, flags: libc::c_uint) -> bool {
    let required = (libc::IFF_UP | libc::IFF_POINTOPOINT) as libc::c_uint;
    // Tailscale's macOS tunnel is a utun, not a physical/LAN interface.
    // Darwin doesn't report a utun's owning VPN in getifaddrs. Operators must
    // use their Tailscale IP and restrict access to the gateway in tailnet policy.
    flags & required == required && name.to_bytes().strip_prefix(b"utun")
        .is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
}

enum BindInterface {
    Tailnet,
    #[cfg(test)]
    Loopback,
}

fn bind_listener(addr: SocketAddr, interface: BindInterface) -> Result<TcpListener, &'static str> {
    let socket = if addr.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() };
    let socket = socket.map_err(|_| BIND_FAILED)?;
    match interface {
        BindInterface::Tailnet => {
            let index = interface_index(addr.ip(), tailnet_interface).ok_or(BAD_INTERFACE)?;
            bind_to_interface(&socket, addr.ip(), index).map_err(|_| BIND_FAILED)?;
        }
        #[cfg(test)]
        BindInterface::Loopback => assert!(addr.ip().is_loopback()),
    }
    socket.bind(addr).map_err(|_| BIND_FAILED)?;
    socket.listen(MAX_CONNECTIONS as u32).map_err(|_| BIND_FAILED)
}

#[cfg(target_os = "macos")]
fn bind_to_interface(socket: &TcpSocket, ip: IpAddr, index: NonZeroU32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let (level, option) = match ip {
        IpAddr::V4(_) => (libc::IPPROTO_IP, libc::IP_BOUND_IF),
        IpAddr::V6(_) => (libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF),
    };
    let index: libc::c_uint = index.get();
    // SAFETY: the live socket is of the selected family; index points to an
    // initialized interface index with the size Darwin expects. The option
    // pins traffic to the verified interface before bind or listen.
    let result = unsafe {
        libc::setsockopt(socket.as_raw_fd(), level, option, std::ptr::from_ref(&index).cast(),
            std::mem::size_of_val(&index) as libc::socklen_t)
    };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(not(target_os = "macos"))]
fn bind_to_interface(_: &TcpSocket, _: IpAddr, _: NonZeroU32) -> io::Result<()> {
    // The test build still exercises address checks on Unix, but never opens
    // a production listener on a platform without Darwin's interface option.
    Err(io::ErrorKind::Unsupported.into())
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
    /// directory. The operator must identify Tailscale's tunnel, and tailnet
    /// policy must restrict that socket to the gateway.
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

    pub(crate) async fn start(self, core: Arc<Core>) -> Result<(), &'static str> {
        self.listen(core, DEADLINES, BindInterface::Tailnet).await.map(|_| ())
    }

    async fn listen(
        self, core: Arc<Core>, deadlines: Deadlines, interface: BindInterface,
    ) -> Result<SocketAddr, &'static str> {
        let credential = Arc::new(Credential::new(self.token_file));
        credential.validate_start(&core).await?;
        let listener = bind_listener(self.addr, interface)?;
        let addr = listener.local_addr().map_err(|_| BIND_FAILED)?;
        let app = Self::router(self.authority, core, credential, deadlines);
        tokio::spawn(serve(listener, app, deadlines));
        Ok(addr)
    }

    fn router(authority: String, core: Arc<Core>, credential: Arc<Credential>, deadlines: Deadlines) -> Router {
        let state = Arc::new(DesktopState {
            inner: crate::router(core.clone()), core, authority, credential, deadlines,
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
        service._runtime.block_on(self.listen(
            service.core.clone(), Deadlines { headers, body, idle }, BindInterface::Loopback,
        ))
    }

    #[cfg(test)]
    pub(super) fn into_router(self, core: Arc<Core>) -> Router {
        let credential = Arc::new(Credential::new(self.token_file));
        Self::router(self.authority, core, credential, DEADLINES)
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
    if head {
        if !response.headers().contains_key(header::CONTENT_LENGTH) {
            if let Some(size) = response.body().size_hint().exact() {
                response.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from(size));
            }
        }
        *response.body_mut() = Body::empty();
    }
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
    let mut method = req.method().clone();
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
    if uri.path() == "/api/tools" {
        // Refresh can invoke tools without a subprocess deadline. The desktop
        // bridge reports the existing Core snapshot, never probes on demand.
        let tools = state.core.tools();
        return Json(json!({
            "ytdlp": {"installed": tools.ytdlp.installed, "path": tools.ytdlp.path,
                "version": tools.ytdlp.version},
            "ffmpeg": {"found": tools.ffmpeg.found, "path": tools.ffmpeg.path,
                "version": tools.ffmpeg.version},
            "js_runtime": {"found": tools.js_runtime.found, "name": tools.js_runtime.name,
                "path": tools.js_runtime.path},
            "can_merge": tools.can_merge, "notes": tools.notes,
        })).into_response();
    }
    let projection = match JsonProjection::for_path(uri.path()) {
        Some(projection) => Some(projection),
        None if uri.path().starts_with("/api/") => {
            return error(StatusCode::NOT_FOUND, "operation not exposed by this server");
        }
        None => None,
    };
    if projection.is_some() && method == Method::HEAD {
        // Compute headers from the projected representation, not the inner
        // response whose HEAD length could reveal the size of redacted data.
        method = Method::GET;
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
    let response = remote_response(response);
    match projection {
        Some(projection) if response.status().is_success() => projection.response(response).await,
        _ => response,
    }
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

// Project only at the desktop bridge. The local API still owns operations and
// its full-fidelity views; API routes here never forward a raw success body.
#[derive(Clone, Copy)]
enum JsonProjection {
    Entries,
    Entry,
    Jobs,
    Feeds,
    Feed,
    EntryEnvelope,
    Ack,
}

impl JsonProjection {
    fn for_path(path: &str) -> Option<Self> {
        let path = path.strip_prefix("/api/")?;
        match path {
            "entries" => Some(Self::Entries),
            "jobs" => Some(Self::Jobs),
            "feeds" => Some(Self::Feeds),
            "cache" => Some(Self::EntryEnvelope),
            _ if path.starts_with("feeds/") => Some(Self::Feed),
            _ => match path.strip_prefix("entries/")?.split_once('/') {
                None => Some(Self::Entry),
                Some((_, "promote")) => Some(Self::EntryEnvelope),
                Some((_, "cancel" | "retry")) => Some(Self::Ack),
                _ => None,
            },
        }
    }

    async fn response(self, response: Response) -> Response {
        let status = response.status();
        let projected = async {
            let bytes = body::to_bytes(response.into_body(), MAX_JSON_RESPONSE_BYTES).await.ok()?;
            let mut view = serde_json::from_slice(&bytes).ok()?;
            self.project(&mut view)?;
            Some(view)
        }.await;
        match projected {
            Some(view) => (status, Json(view)).into_response(),
            None => error(StatusCode::BAD_GATEWAY, "unexpected response"),
        }
    }

    fn project(self, view: &mut Value) -> Option<()> {
        match self {
            Self::Entries => view.as_array_mut()?.iter_mut().try_for_each(project_entry),
            Self::Entry => project_entry(view),
            Self::Jobs => view.as_array_mut()?.iter_mut().try_for_each(|job| {
                retain_fields(job, &["entry_id", "status", "progress", "speed_bps", "started_at", "source_url"])?;
                project_url(job, "source_url");
                Some(())
            }),
            Self::Feeds => view.as_array_mut()?.iter_mut().try_for_each(|feed| {
                retain_fields(feed, &["id", "kind", "captured_at", "count", "source_url", "query"])?;
                project_url(feed, "source_url");
                Some(())
            }),
            Self::Feed => {
                retain_fields(view, &["id", "kind", "captured_at", "source_url", "query", "stale", "items"])?;
                project_url(view, "source_url");
                view.get_mut("items")?.as_array_mut()?.iter_mut().try_for_each(project_feed_item)
            }
            Self::EntryEnvelope => {
                retain_fields(view, &["ok", "entry", "decision"])?;
                let entry = view.get_mut("entry")?;
                if !entry.is_null() { project_entry(entry)?; }
                if let Some(decision) = view.get_mut("decision") {
                    retain_fields(decision, &["rule_id", "rule", "quality", "retention_days"])?;
                }
                Some(())
            }
            Self::Ack => retain_fields(view, &["ok"]),
        }
    }
}

fn retain_fields(view: &mut Value, fields: &[&str]) -> Option<()> {
    view.as_object_mut()?.retain(|key, _| fields.contains(&key.as_str()));
    Some(())
}

fn project_entry(view: &mut Value) -> Option<()> {
    retain_fields(view, &[
        "id", "video_id", "variant", "requested_quality", "actual_height", "state", "status",
        "protected", "origin", "size_bytes", "expected_bytes", "progress", "speed_bps",
        "created_at", "last_access_at", "expires_at", "completed_at", "cleanup_due_at",
        "retention_days", "streamable", "media_url", "title", "channel", "duration_seconds",
        "thumb_url", "position_seconds", "watch_height", "serves", "rule", "ext", "source_url",
    ])?;
    project_url(view, "source_url");
    Some(())
}

fn project_feed_item(view: &mut Value) -> Option<()> {
    retain_fields(view, &[
        "video_id", "title", "channel", "channel_id", "creator_handle", "duration_seconds",
        "thumbnail", "published_text", "view_text", "badge", "thumb_url", "cached",
        "position_seconds", "source_url",
    ])?;
    project_url(view, "thumbnail");
    project_url(view, "source_url");
    if let Some(cached) = view.get_mut("cached").filter(|cached| !cached.is_null()) {
        retain_fields(cached, &["id", "variant", "state", "progress"])?;
    }
    Some(())
}

fn project_url(view: &mut Value, field: &str) {
    if let Some(value) = view.get_mut(field) {
        *value = value.as_str().and_then(public_url).map_or(Value::Null, Value::String);
    }
}

fn public_url(raw: &str) -> Option<String> {
    let mut url = url::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() { return None; }
    url.set_password(None).ok()?;
    url.set_username("").ok()?;
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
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
        let credential = Arc::new(Credential::new(dir.path().join("not-read")));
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

    #[tokio::test]
    async fn initial_credential_io_times_out_off_thread_and_keeps_its_permit() {
        let credential = Arc::new(Credential::new(PathBuf::from("unused")));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let caller = std::thread::current().id();
        let attempt = credential.ensure_fresh(Duration::from_millis(100), move |_| {
            entered_tx.send(std::thread::current().id()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            Err(BAD_SECRET)
        });
        let observe = async {
            let worker = time::timeout(Duration::from_secs(3), entered_rx).await.unwrap().unwrap();
            assert_ne!(worker, caller);
        };
        let (result, ()) = tokio::join!(attempt, observe);
        assert_eq!(result, Err(StatusCode::TOO_MANY_REQUESTS));
        assert!(credential.fresh(|_| ()).is_none());
        assert_eq!(credential.ensure_fresh(AUTH_TIMEOUT, |_| Err(BAD_SECRET)).await,
            Err(StatusCode::TOO_MANY_REQUESTS));
        release_tx.send(()).unwrap();
        let _released = time::timeout(AUTH_TIMEOUT, credential.refresh.acquire()).await.unwrap().unwrap();
    }

    #[test]
    fn bridge_projection_drops_unknown_fields_and_invalid_urls() {
        let mut view = json!({"entry": {"id": "aaaaaaaaaaa.360", "error": "diagnostic",
            "stderr": "diagnostic", "source_url": "file:///not-public", "new_field": "not approved"}, "ok": true});
        JsonProjection::EntryEnvelope.project(&mut view).unwrap();
        assert_eq!(view, json!({"entry": {"id": "aaaaaaaaaaa.360", "source_url": null}, "ok": true}));
        for raw in ["invalid", "//example.test/path", "file:///secret", "data:text/plain,not-public"] {
            assert_eq!(public_url(raw), None);
        }
        assert_eq!(public_url("https://[::1]:47879/path"), Some("https://[::1]:47879/path".into()));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn darwin_pins_both_socket_families_to_the_selected_index() {
        use std::os::fd::AsRawFd;

        let index = interface_index(Ipv4Addr::LOCALHOST.into(), |name, _| name == c"lo0").unwrap();
        for (ip, socket, level, option) in [
            (IpAddr::V4(Ipv4Addr::LOCALHOST), TcpSocket::new_v4().unwrap(), libc::IPPROTO_IP, libc::IP_BOUND_IF),
            (IpAddr::V6(Ipv6Addr::LOCALHOST), TcpSocket::new_v6().unwrap(), libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF),
        ] {
            bind_to_interface(&socket, ip, index).unwrap();
            let mut observed: libc::c_uint = 0;
            let mut len = std::mem::size_of_val(&observed) as libc::socklen_t;
            // SAFETY: the live fd and both initialized output buffers are valid.
            let result = unsafe {
                libc::getsockopt(socket.as_raw_fd(), level, option,
                    std::ptr::from_mut(&mut observed).cast(), &mut len)
            };
            assert_eq!(result, 0, "getsockopt: {}", io::Error::last_os_error());
            assert_eq!(observed, index.get());
            socket.bind(SocketAddr::new(ip, 0)).unwrap();
            assert_eq!(socket.listen(1).unwrap().local_addr().unwrap().ip(), ip);
        }
    }

    #[test]
    fn bind_check_uses_assigned_addresses_and_rejects_physical_interfaces() {
        let up = libc::IFF_UP as libc::c_uint;
        let flags = up | libc::IFF_POINTOPOINT as libc::c_uint;
        let loopback = Ipv4Addr::LOCALHOST.into();
        let index = interface_index(loopback, |_, f| f & up != 0).unwrap();
        let mut name = [0; libc::IF_NAMESIZE as usize];
        // SAFETY: name is a writable buffer of at least IF_NAMESIZE bytes.
        assert!(!unsafe { libc::if_indextoname(index.get(), name.as_mut_ptr()) }.is_null());
        // SAFETY: the successful call just wrote a NUL-terminated name.
        let name = unsafe { CStr::from_ptr(name.as_ptr()) };
        assert_eq!(interface_index(loopback, |candidate, _| candidate == name), Some(index));
        assert!(interface_index(loopback, tailnet_interface).is_none());
        assert!(tailnet_interface(c"utun12", flags));
        for name in [c"en0", c"lo0", c"utun", c"utunfoo"] {
            assert!(!tailnet_interface(name, flags));
        }
        assert!(!tailnet_interface(c"utun12", up));
    }
}
