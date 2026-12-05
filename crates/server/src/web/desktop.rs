//! Mac opt-in: the trusted gateway supplies a bearer over the tailnet. This
//! listener has no browser shell, login, cookies, or forwarded identity trust.
use super::{common_allowed, error, harden, incomplete_media, Core, Response};
use crate::{BridgePage, BridgeReadRetry, BridgeView, DesktopBridgeRequest};
use axum::{
    body::{self, Body},
    extract::{Request, State},
    http::{header, uri::Authority, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::IntoResponse,
    Json, Router,
};
use hyper::{body::Body as _, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use muninn_core::{
    bridge::{BridgeReads, SnapshotIndexStatus},
    quality::Quality,
    range::{self, ByteRange},
    util::{ct_eq, valid_video_id},
};
use percent_encoding::percent_decode_str;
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
const PAGE_DB_UNAVAILABLE: &str = "could not open bridge page databases";
pub(super) const CREDENTIAL_TTL: Duration = Duration::from_secs(2);
const AUTH_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 64;
const MAX_API_REQUESTS: usize = 4;
const API_QUEUE_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_PAGE_LIMIT: usize = 200;
const MAX_PAGE_LIMIT: usize = 500;
const MAX_PAGE_OFFSET: usize = 1_000_000;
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
        Self {
            path,
            cached: Mutex::new(None),
            refresh: Arc::new(Semaphore::new(1)),
        }
    }

    fn fresh<T>(&self, project: impl FnOnce(Option<&str>) -> T) -> Option<T> {
        let cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = cached
            .as_ref()
            .filter(|v| v.checked_at.elapsed() < CREDENTIAL_TTL)?;
        Some(project(fresh.secret.as_deref()))
    }

    async fn accepts(self: &Arc<Self>, provided: &str) -> Result<bool, StatusCode> {
        self.ensure_fresh(AUTH_TIMEOUT, read_private_secret).await?;
        Ok(self
            .fresh(|secret| secret.is_some_and(|s| ct_eq(provided, s)))
            .unwrap_or(false))
    }

    async fn validate_start(self: &Arc<Self>, core: &Core) -> Result<(), &'static str> {
        self.ensure_fresh(AUTH_TIMEOUT, read_private_secret)
            .await
            .map_err(|_| AUTH_UNAVAILABLE)?;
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
        self: &Arc<Self>,
        timeout: Duration,
        read: impl FnOnce(&Path) -> Result<String, &'static str> + Send + 'static,
    ) -> Result<(), StatusCode> {
        if self.fresh(|_| ()).is_some() {
            return Ok(());
        }
        let permit = self
            .refresh
            .clone()
            .try_acquire_owned()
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
        if !time::timeout(timeout, refresh)
            .await
            .is_ok_and(|result| result.is_ok())
        {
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
    (32..=256).contains(&secret.len())
        && secret.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
        })
}

fn read_private_secret(path: &Path) -> Result<String, &'static str> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| BAD_SECRET)?;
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
    file.take(1025)
        .read_to_string(&mut secret)
        .map_err(|_| BAD_SECRET)?;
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

fn interface_index(
    ip: IpAddr,
    check_interface: impl Fn(&CStr, libc::c_uint) -> bool,
) -> Option<NonZeroU32> {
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
            let Some(addr) = ifa.ifa_addr.as_ref() else {
                continue;
            };
            if ifa.ifa_name.is_null()
                || !check_interface(CStr::from_ptr(ifa.ifa_name), ifa.ifa_flags)
            {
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
    flags & required == required
        && name
            .to_bytes()
            .strip_prefix(b"utun")
            .is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
}

enum BindInterface {
    Tailnet,
    #[cfg(test)]
    Loopback,
}

fn bind_listener(addr: SocketAddr, interface: BindInterface) -> Result<TcpListener, &'static str> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()
    } else {
        TcpSocket::new_v6()
    };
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
    socket
        .listen(MAX_CONNECTIONS as u32)
        .map_err(|_| BIND_FAILED)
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
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            option,
            std::ptr::from_ref(&index).cast(),
            std::mem::size_of_val(&index) as libc::socklen_t,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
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
        let Some(mode) = var("MUNINN_DESKTOP_REMOTE") else {
            return Ok(None);
        };
        if mode == "0" {
            return Ok(None);
        }
        if mode != "bridge" {
            return Err(BAD_CONFIG);
        }
        let required = |key| {
            var(key)
                .and_then(|value| value.into_string().ok())
                .ok_or(BAD_CONFIG)
        };
        let addr: SocketAddr = required("MUNINN_DESKTOP_REMOTE_BIND")?
            .parse()
            .map_err(|_| BAD_CONFIG)?;
        let token_file = var("MUNINN_DESKTOP_REMOTE_TOKEN_FILE")
            .map(PathBuf::from)
            .ok_or(BAD_CONFIG)?;
        let host = required("MUNINN_DESKTOP_REMOTE_HOST")?;
        let authority: Authority = host.parse().map_err(|_| BAD_CONFIG)?;
        if addr.port() == 0
            || !is_tailnet(addr.ip())
            || host.contains('@')
            || authority.as_str() != host
            || authority.host().is_empty()
            || (authority.host() != host && authority.port_u16().is_none_or(|port| port == 0))
        {
            return Err(BAD_CONFIG);
        }
        Ok(Some(Self {
            addr,
            authority: host,
            token_file,
        }))
    }

    pub(crate) async fn start(self, core: Arc<Core>) -> Result<(), &'static str> {
        self.listen(core, DEADLINES, BindInterface::Tailnet)
            .await
            .map(|_| ())
    }

    async fn listen(
        self,
        core: Arc<Core>,
        deadlines: Deadlines,
        interface: BindInterface,
    ) -> Result<SocketAddr, &'static str> {
        let credential = Arc::new(Credential::new(self.token_file));
        credential.validate_start(&core).await?;
        let listener = bind_listener(self.addr, interface)?;
        let addr = listener.local_addr().map_err(|_| BIND_FAILED)?;
        let db_dir = core.paths.db_dir.clone();
        let page_reads = tokio::task::spawn_blocking(move || BridgeReads::open(&db_dir))
            .await
            .map_err(|_| PAGE_DB_UNAVAILABLE)?
            .map_err(|_| PAGE_DB_UNAVAILABLE)?;
        let app = Self::router(
            self.authority,
            core,
            credential,
            deadlines,
            Arc::new(page_reads),
        );
        tokio::spawn(serve(listener, app, deadlines));
        Ok(addr)
    }

    fn router(
        authority: String,
        core: Arc<Core>,
        credential: Arc<Credential>,
        deadlines: Deadlines,
        page_reads: Arc<BridgeReads>,
    ) -> Router {
        let state = Arc::new(DesktopState {
            inner: crate::router(core.clone()),
            core,
            authority,
            credential,
            deadlines,
            page_reads,
            api_slots: Arc::new(Semaphore::new(MAX_API_REQUESTS)),
        });
        Router::new().fallback(dispatch).with_state(state)
    }

    // Uses the same credential checks, socket bind and server as production;
    // only the test address/interface policy and timeout durations differ.
    #[cfg(test)]
    pub(super) fn start_on_test_socket(
        mut self,
        addr: SocketAddr,
        service: &crate::Service,
        deadlines: (Duration, Duration, Duration),
    ) -> Result<SocketAddr, &'static str> {
        assert!(addr.ip().is_loopback());
        self.addr = addr;
        let (headers, body, idle) = deadlines;
        service._runtime.block_on(self.listen(
            service.core.clone(),
            Deadlines {
                headers,
                body,
                idle,
            },
            BindInterface::Loopback,
        ))
    }

    #[cfg(test)]
    pub(super) fn into_router(self, core: Arc<Core>) -> Router {
        let credential = Arc::new(Credential::new(self.token_file));
        let page_reads = Arc::new(BridgeReads::open(&core.paths.db_dir).unwrap());
        Self::router(self.authority, core, credential, DEADLINES, page_reads)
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
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            continue;
        };
        let app = app.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let mut http = http1::Builder::new();
            http.timer(TokioTimer::new())
                .header_read_timeout(deadlines.headers)
                .max_headers(32)
                .max_buf_size(16 * 1024);
            let last_write = Arc::new(Mutex::new(Instant::now()));
            let io = TokioIo::new(WriteProgress {
                socket,
                last_write: last_write.clone(),
            });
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
        if deadline <= Instant::now() {
            return;
        }
        time::sleep_until(deadline).await;
    }
}

struct WriteProgress {
    socket: tokio::net::TcpStream,
    last_write: Arc<Mutex<Instant>>,
}

impl AsyncRead for WriteProgress {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_read(cx, buf)
    }
}

impl AsyncWrite for WriteProgress {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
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
    api_slots: Arc<Semaphore>,
    page_reads: Arc<BridgeReads>,
}

async fn dispatch(State(state): State<Arc<DesktopState>>, req: Request) -> Response {
    let head = req.method() == Method::HEAD;
    let mut response = authorize_and_forward(&state, req).await;
    if head {
        if !response.headers().contains_key(header::CONTENT_LENGTH) {
            if let Some(size) = response.body().size_hint().exact() {
                response
                    .headers_mut()
                    .insert(header::CONTENT_LENGTH, HeaderValue::from(size));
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
    if !hosts
        .next()
        .is_some_and(|v| v.as_bytes() == state.authority.as_bytes())
        || hosts.next().is_some()
        || req
            .uri()
            .authority()
            .is_some_and(|v| v.as_str() != state.authority)
        || headers.contains_key(header::ORIGIN)
    {
        return error(StatusCode::FORBIDDEN, "unexpected Host or Origin");
    }
    let Ok((uri, page)) = clean_uri(req.uri()) else {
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
        return error(
            StatusCode::METHOD_NOT_ALLOWED,
            "operation not exposed by this server",
        );
    }
    if !probe && !desktop_allowed(req.method(), uri.path()) {
        return error(
            StatusCode::NOT_FOUND,
            "operation not exposed by this server",
        );
    }
    let secrets = ResponseSecrets {
        core: state.core.token(),
        bearer: provided.to_owned(),
    };
    if secrets.contains(uri.path()) || !valid_route_ids(uri.path()) {
        return error(StatusCode::BAD_REQUEST, "invalid operation path");
    }
    let range = match clean_range(headers, uri.path()) {
        Ok(range) => range,
        Err(()) => return error(StatusCode::BAD_REQUEST, "invalid byte range"),
    };
    let mut method = req.method().clone();
    let body = req.into_body();
    let bytes =
        match time::timeout(state.deadlines.body, body::to_bytes(body, MAX_BODY_BYTES)).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(_)) => {
                return error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "invalid or oversized request body",
                )
            }
            Err(_) => {
                return error(
                    StatusCode::REQUEST_TIMEOUT,
                    "request body deadline exceeded",
                )
            }
        };
    let body = if uri.path() == "/api/cache" {
        match clean_cache_request(&bytes, |text| secrets.contains(text)) {
            Some(body) => body,
            None => return error(StatusCode::BAD_REQUEST, "invalid cache request"),
        }
    } else if uri.path() == "/api/search" {
        match clean_search_request(&bytes, &secrets) {
            Some(body) => body,
            None => return error(StatusCode::BAD_REQUEST, "invalid search request"),
        }
    } else if bytes.is_empty() {
        Body::empty()
    } else {
        return error(StatusCode::BAD_REQUEST, "request body not allowed");
    };
    let projection = JsonProjection::for_path(uri.path());
    let asset = uri.path().starts_with("/media/") || uri.path().starts_with("/thumb/");
    if !probe && projection.is_none() && !asset {
        return error(
            StatusCode::NOT_FOUND,
            "operation not exposed by this server",
        );
    }
    let permit = if probe {
        None
    } else {
        match time::timeout(API_QUEUE_TIMEOUT, state.api_slots.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Some(permit),
            _ => return busy(),
        }
    };
    // Do not dispatch with a credential whose cache window has elapsed while
    // reading the body or waiting for the execution budget.
    if let Err(rejection) = authenticate(state, &secrets.bearer).await {
        return rejection;
    }
    let Some(permit) = permit else {
        let snapshot_indexes = match state.page_reads.snapshot_index_status() {
            SnapshotIndexStatus::Pending => "pending",
            SnapshotIndexStatus::Ready => "ready",
            SnapshotIndexStatus::MaintenanceRequired => "maintenance_required",
        };
        return projected_response(
            StatusCode::OK,
            json!({"ok":true,"mode":"server-pwa","auth_mode":"machine",
            "login_required":false,"version":muninn_core::VERSION,"snapshot_indexes":snapshot_indexes}),
            &secrets,
        );
    };
    if matches!(
        projection,
        Some(JsonProjection::Feeds | JsonProjection::Feed)
    ) {
        match state.page_reads.snapshot_index_status() {
            SnapshotIndexStatus::Pending => return retry_later("snapshot index pending"),
            SnapshotIndexStatus::MaintenanceRequired => {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "snapshot index pending: run the desktop maintenance action",
                )
            }
            SnapshotIndexStatus::Ready => {}
        }
    }
    if projection.is_some() && method == Method::HEAD {
        // Compute headers from the projected representation, not the inner
        // response whose HEAD length could reveal the size of redacted data.
        method = Method::GET;
    }
    // Forward only constructed headers and validated fields. Never reuse the
    // original request (including its cookie, URI authority, or extensions).
    let mut authorization: HeaderValue = format!("Bearer {}", secrets.core)
        .parse()
        .expect("ASCII Core token");
    authorization.set_sensitive(true);
    let mut inner = axum::http::Request::builder()
        .method(method)
        .uri(uri.clone())
        .header(header::HOST, "127.0.0.1")
        .header(header::AUTHORIZATION, authorization);
    if matches!(uri.path(), "/api/cache" | "/api/search") {
        inner = inner.header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(range) = range {
        inner = inner.header(header::RANGE, range);
    }
    let mut inner = inner.body(body).expect("validated request");
    inner.extensions_mut().insert(DesktopBridgeRequest);
    if let Some(page) = page {
        inner.extensions_mut().insert(page);
        inner.extensions_mut().insert(state.page_reads.clone());
    }
    let router = state.inner.clone();
    let runtime = tokio::runtime::Handle::current();
    let core = state.core.clone();
    // Keep Core reads, media/thumbnail setup, and JSON work off the
    // loopback/capture workers. A disconnected peer cannot release its slot
    // while setup is running. Streaming bodies are returned without polling
    // them, so the slot is released before streaming starts.
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if matches!(projection, Some(JsonProjection::Tools)) {
            // Never invoke subprocess probes from the bridge.
            let tools = core.tools();
            return projected_response(StatusCode::OK, tools_json(&tools), &secrets);
        }
        if let Some(rejection) = incomplete_media(&core, inner.uri().path()) {
            return rejection;
        }
        runtime.block_on(async move {
            let response = remote_response(
                router
                    .oneshot(inner)
                    .await
                    .unwrap_or_else(|never| match never {}),
            );
            match projection {
                Some(projection) if response.status().is_success() => {
                    projection.response(response, page, &secrets).await
                }
                _ => response,
            }
        })
    })
    .await
    .unwrap_or_else(|_| error(StatusCode::BAD_GATEWAY, "unexpected response"))
}

fn tools_json(tools: &muninn_core::ytdlp::ToolsStatus) -> Value {
    json!({
        "ytdlp": {"installed": tools.ytdlp.installed, "path": tools.ytdlp.path,
            "version": tools.ytdlp.version},
        "ffmpeg": {"found": tools.ffmpeg.found, "path": tools.ffmpeg.path,
            "version": tools.ffmpeg.version},
        "js_runtime": {"found": tools.js_runtime.found, "name": tools.js_runtime.name,
            "path": tools.js_runtime.path},
        "can_merge": tools.can_merge, "notes": tools.notes,
    })
}

fn busy() -> Response {
    retry_later("bridge execution temporarily busy")
}

fn retry_later(message: &str) -> Response {
    let mut response = error(StatusCode::SERVICE_UNAVAILABLE, message);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
    response
}

fn desktop_allowed(method: &Method, path: &str) -> bool {
    match path {
        "/api/library" => matches!(*method, Method::GET | Method::HEAD),
        "/api/search" => *method == Method::POST,
        _ => common_allowed(method, path),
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
        return id == "latest"
            || (id.len() <= 19
                && id.bytes().all(|b| b.is_ascii_digit())
                && id.parse::<i64>().is_ok_and(|n| n > 0));
    }
    true
}

// Only these public enum/number filters are passed through, never a free-form
// value or duplicate/encoded key. Rebuild an origin-form URI for the inner API.
fn clean_uri(uri: &Uri) -> Result<(Uri, Option<BridgePage>), ()> {
    let path = uri.path();
    let mut query: Vec<(&str, &str)> = Vec::new();
    let mut page = (matches!(
        path,
        "/api/entries" | "/api/library" | "/api/feeds" | "/api/jobs"
    ) || path.starts_with("/api/feeds/"))
    .then_some(BridgePage {
        limit: DEFAULT_PAGE_LIMIT,
        offset: 0,
    });
    if let Some(raw) = uri.query().filter(|q| !q.is_empty()) {
        for pair in raw.split('&') {
            let (key, value) = pair.split_once('=').ok_or(())?;
            if query.iter().any(|(previous, _)| *previous == key) {
                return Err(());
            }
            match (path, key) {
                ("/api/entries", "state")
                    if matches!(
                        value,
                        "" | "complete" | "partial" | "protected" | "speculative"
                    ) =>
                {
                    ()
                }
                (_, "limit" | "offset") if page.is_some() => {
                    if value.is_empty()
                        || value.len() > 7
                        || !value.bytes().all(|b| b.is_ascii_digit())
                    {
                        return Err(());
                    }
                    let page = page.as_mut().ok_or(())?;
                    let number = value.parse::<usize>().map_err(|_| ())?;
                    match key {
                        "limit" if number > 0 => page.limit = number.min(MAX_PAGE_LIMIT),
                        "offset" if number <= MAX_PAGE_OFFSET => page.offset = number,
                        _ => return Err(()),
                    }
                }
                ("/api/feeds" | "/api/feeds/latest", "kind")
                    if matches!(
                        value,
                        "home"
                            | "subscriptions"
                            | "search"
                            | "related"
                            | "channel"
                            | "other"
                            | "tiktok-for-you"
                            | "tiktok-following"
                            | "tiktok-profile"
                            | "tiktok-search"
                            | "tiktok-related"
                    ) =>
                {
                    ()
                }
                _ => return Err(()),
            };
            query.push((key, value));
        }
    }
    let mut clean = path.to_owned();
    for (index, (key, value)) in query
        .into_iter()
        .filter(|(key, _)| !matches!(*key, "limit" | "offset"))
        .enumerate()
    {
        clean.push(if index == 0 { '?' } else { '&' });
        clean.push_str(key);
        clean.push('=');
        clean.push_str(value);
    }
    Ok((clean.parse().map_err(|_| ())?, page))
}

fn clean_range(headers: &HeaderMap, path: &str) -> Result<Option<String>, ()> {
    // Range and If-Range aren't needed for any API route. Don't pass either
    // through verbatim, not even for media.
    if !path.starts_with("/media/") {
        return Ok(None);
    }
    let values = headers.get_all(header::RANGE);
    let mut values = values.iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    let value = value.to_str().map_err(|_| ())?;
    if value.len() > 64 {
        return Err(());
    }
    let normalized = match range::parse_range(value).ok_or(())? {
        ByteRange::From {
            start,
            end: Some(end),
        } => format!("bytes={start}-{end}"),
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
        || cache
            .title
            .as_deref()
            .is_some_and(|t| t.len() > 1024 || contains_credential(t))
    {
        return None;
    }
    if let Some(quality) = &mut cache.quality {
        *quality = Quality::parse(quality)?.as_str().to_owned();
    }
    Some(Body::from(serde_json::to_vec(&cache).ok()?))
}

fn clean_search_request(bytes: &[u8], secrets: &ResponseSecrets) -> Option<Body> {
    let search: muninn_core::search::SearchRequest = serde_json::from_slice(bytes).ok()?;
    if secrets.contains(&search.query) {
        return None;
    }
    Some(Body::from(bytes.to_vec()))
}

struct ResponseSecrets {
    core: String,
    bearer: String,
}

impl ResponseSecrets {
    fn contains(&self, text: &str) -> bool {
        let matches = |s: &str| {
            [&self.core, &self.bearer]
                .into_iter()
                .any(|token| !token.is_empty() && s.contains(token.as_str()))
        };
        matches(text)
            || (text.contains('%') && matches(&percent_decode_str(text).decode_utf8_lossy()))
    }

    fn redact(&self, view: &mut Value) {
        match view {
            Value::String(text) if self.contains(text) => *text = "[redacted]".into(),
            Value::Array(values) => values.iter_mut().for_each(|v| self.redact(v)),
            Value::Object(object) => object.values_mut().for_each(|v| self.redact(v)),
            _ => (),
        }
    }
}

struct BoundedJson(Vec<u8>);

impl io::Write for BoundedJson {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_JSON_RESPONSE_BYTES - self.0.len() {
            return Err(io::Error::other("projected response too large"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn projected_response(status: StatusCode, mut view: Value, secrets: &ResponseSecrets) -> Response {
    secrets.redact(&mut view);
    let mut out = BoundedJson(Vec::new());
    if serde_json::to_writer(&mut out, &view).is_err() {
        return error(StatusCode::BAD_GATEWAY, "projected response too large");
    }
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        Body::from(out.0),
    )
        .into_response()
}

// Project only at the desktop bridge. The local API still owns operations and
// its full-fidelity views; API routes here never forward a raw success body.
#[derive(Clone, Copy)]
enum JsonProjection {
    Entries,
    Library,
    Entry,
    Jobs,
    Feeds,
    Feed,
    Search,
    Tools,
    EntryEnvelope,
    Ack,
}

impl JsonProjection {
    fn for_path(path: &str) -> Option<Self> {
        let path = path.strip_prefix("/api/")?;
        match path {
            "entries" => Some(Self::Entries),
            "library" => Some(Self::Library),
            "jobs" => Some(Self::Jobs),
            "feeds" => Some(Self::Feeds),
            "search" => Some(Self::Search),
            "tools" => Some(Self::Tools),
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

    async fn response(
        self,
        mut response: Response,
        page: Option<BridgePage>,
        secrets: &ResponseSecrets,
    ) -> Response {
        let status = response.status();
        let mut pagination = None;
        let projected = async {
            let mut view = if let Some(page) = page {
                let BridgeView { value, has_more } =
                    response.extensions_mut().remove::<BridgeView>()?;
                pagination = Some((page, has_more));
                value
            } else {
                let bytes = body::to_bytes(response.into_body(), MAX_JSON_RESPONSE_BYTES)
                    .await
                    .ok()?;
                serde_json::from_slice(&bytes).ok()?
            };
            self.project(&mut view)?;
            Some(view)
        }
        .await;
        let Some(view) = projected else {
            return error(StatusCode::BAD_GATEWAY, "unexpected response");
        };
        // Keep list bodies compatible with existing clients.
        let mut response = projected_response(status, view, secrets);
        if let Some((page, has_more)) = pagination.filter(|_| response.status().is_success()) {
            let headers = response.headers_mut();
            headers.insert("x-page-limit", HeaderValue::from(page.limit as u64));
            headers.insert("x-page-offset", HeaderValue::from(page.offset as u64));
            let next = page.offset + page.limit;
            if has_more && next <= MAX_PAGE_OFFSET {
                headers.insert("x-next-offset", HeaderValue::from(next as u64));
            }
        }
        response
    }

    fn project(self, view: &mut Value) -> Option<()> {
        match self {
            Self::Entries | Self::Library => view
                .as_array_mut()?
                .iter_mut()
                .try_for_each(|entry| project_entry(entry, matches!(self, Self::Library))),
            Self::Entry => project_entry(view, false),
            Self::Jobs => view.as_array_mut()?.iter_mut().try_for_each(|job| {
                retain_fields(
                    job,
                    &[
                        "entry_id",
                        "status",
                        "progress",
                        "speed_bps",
                        "started_at",
                        "source_url",
                    ],
                )?;
                let source = entry_video_id(job, "entry_id").and_then(source_video_url);
                job["source_url"] = json!(source);
                Some(())
            }),
            Self::Feeds => view.as_array_mut()?.iter_mut().try_for_each(|feed| {
                retain_fields(
                    feed,
                    &["id", "kind", "captured_at", "count", "source_url", "query"],
                )?;
                project_feed_source(feed);
                Some(())
            }),
            Self::Feed => {
                retain_fields(
                    view,
                    &[
                        "id",
                        "kind",
                        "captured_at",
                        "source_url",
                        "query",
                        "stale",
                        "items",
                    ],
                )?;
                project_feed_source(view);
                view.get_mut("items")?
                    .as_array_mut()?
                    .iter_mut()
                    .try_for_each(project_feed_item)
            }
            Self::Search => {
                retain_fields(view, &["items"])?;
                view.get_mut("items")?
                    .as_array_mut()?
                    .iter_mut()
                    .try_for_each(|item| {
                        retain_fields(
                            item,
                            &["id", "title", "channel", "duration_seconds", "live", "kind"],
                        )?;
                        let source = item["id"].as_str().and_then(|id| {
                            if item["kind"] == "channel" {
                                (id.len() == 24
                                    && id.starts_with("UC")
                                    && id.bytes().all(|b| {
                                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
                                    }))
                                .then(|| format!("https://www.youtube.com/channel/{id}"))
                            } else {
                                source_video_url(id)
                            }
                        });
                        item["source_url"] = json!(source);
                        Some(())
                    })
            }
            Self::EntryEnvelope => {
                retain_fields(view, &["ok", "entry", "decision"])?;
                let entry = view.get_mut("entry")?;
                if !entry.is_null() {
                    project_entry(entry, false)?;
                }
                if let Some(decision) = view.get_mut("decision") {
                    retain_fields(decision, &["rule_id", "rule", "quality", "retention_days"])?;
                }
                Some(())
            }
            Self::Ack => retain_fields(view, &["ok"]),
            Self::Tools => None, // Produced from the cached Core snapshot above.
        }
    }
}

fn retain_fields(view: &mut Value, fields: &[&str]) -> Option<()> {
    view.as_object_mut()?
        .retain(|key, _| fields.contains(&key.as_str()));
    Some(())
}

fn source_video_url(id: &str) -> Option<String> {
    // Eleven-character YouTube IDs can also start with "tt_". Only the
    // longer, numeric namespaced IDs are TikTok IDs.
    if id.len() == 11 && valid_video_id(id) {
        return Some(format!("https://www.youtube.com/watch?v={id}"));
    }
    muninn_core::util::source_video_url(id)
}

fn entry_video_id<'a>(view: &'a Value, field: &str) -> Option<&'a str> {
    muninn_core::videodb::split_entry_id(view[field].as_str()?).map(|(id, _)| id)
}

fn project_entry(view: &mut Value, library: bool) -> Option<()> {
    retain_fields(
        view,
        &[
            "id",
            "video_id",
            "variant",
            "requested_quality",
            "actual_height",
            "state",
            "status",
            "protected",
            "origin",
            "size_bytes",
            "expected_bytes",
            "progress",
            "speed_bps",
            "created_at",
            "last_access_at",
            "expires_at",
            "completed_at",
            "cleanup_due_at",
            "retention_days",
            "streamable",
            "media_url",
            "title",
            "channel",
            "duration_seconds",
            "thumb_url",
            "position_seconds",
            "watch_height",
            "serves",
            "rule",
            "ext",
            "source_url",
            "saved_link",
        ],
    )?;
    if !library {
        view.as_object_mut()?.remove("saved_link");
    }
    let id = view["video_id"].as_str().filter(|id| valid_video_id(id));
    let source = id.and_then(source_video_url);
    let thumb = id.map(|id| format!("/thumb/{id}"));
    if view.get("media_url").is_some() {
        let media = view["id"]
            .as_str()
            .filter(|_| entry_video_id(view, "id").is_some_and(|video| Some(video) == id))
            .map(|entry| format!("/media/{entry}"));
        view["media_url"] = json!(media);
    }
    if view.get("thumb_url").is_some() {
        view["thumb_url"] = json!(thumb);
    }
    view["source_url"] = json!(source);
    Some(())
}

fn project_feed_item(view: &mut Value) -> Option<()> {
    retain_fields(
        view,
        &[
            "video_id",
            "title",
            "channel",
            "channel_id",
            "creator_handle",
            "duration_seconds",
            "thumbnail",
            "published_text",
            "view_text",
            "badge",
            "thumb_url",
            "cached",
            "position_seconds",
            "source_url",
        ],
    )?;
    let id = view["video_id"].as_str().filter(|id| valid_video_id(id));
    let source = id.and_then(source_video_url);
    let thumb = id.map(|id| format!("/thumb/{id}"));
    view["source_url"] = json!(source);
    view["thumbnail"] = json!(thumb);
    view["thumb_url"] = json!(thumb);
    if let Some(cached) = view.get_mut("cached").filter(|cached| !cached.is_null()) {
        retain_fields(cached, &["id", "variant", "state", "progress"])?;
    }
    Some(())
}

fn project_feed_source(view: &mut Value) {
    // Feed snapshots don't carry a trusted video/channel ID in their header.
    // Only use fixed landing pages for known feed types; never use stored URLs.
    view["source_url"] = json!(match view["kind"].as_str() {
        Some("home") => Some("https://www.youtube.com/"),
        Some("subscriptions") => Some("https://www.youtube.com/feed/subscriptions"),
        Some("search") => Some("https://www.youtube.com/results"),
        Some("tiktok-for-you") => Some("https://www.tiktok.com/foryou"),
        Some("tiktok-following") => Some("https://www.tiktok.com/following"),
        Some("tiktok-search") => Some("https://www.tiktok.com/search"),
        _ => None,
    });
}

fn remote_response(mut response: Response) -> Response {
    if response.extensions().get::<BridgeReadRetry>().is_some() {
        return busy();
    }
    let status = response.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        // The inner range handler's empty 416 carries only the representation
        // size, not the requested range. Retain the protocol-required metadata.
        let size = response.headers().get(header::CONTENT_RANGE).cloned();
        response = Response::new(Body::empty());
        *response.status_mut() = status;
        if let Some(size) = size {
            response.headers_mut().insert(header::CONTENT_RANGE, size);
        }
    } else if !status.is_success() {
        let (status, message) = match status {
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
                (status, "invalid request")
            }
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
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::ACCEPT_RANGES,
        header::CONTENT_RANGE,
    ] {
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
    fn tools_projection_includes_runtime_path_without_nonexistent_version() {
        let mut tools = muninn_core::ytdlp::ToolsStatus::default();
        tools.js_runtime.found = true;
        tools.js_runtime.name = Some("deno".into());
        tools.js_runtime.path = Some("/usr/bin/deno".into());
        let projected = tools_json(&tools);
        assert_eq!(
            projected["js_runtime"],
            json!({
                "found": true, "name": "deno", "path": "/usr/bin/deno"
            })
        );
    }

    #[test]
    fn credential_rejects_symlink_fifo_and_nonprivate_modes() {
        use std::{
            ffi::CString,
            fs,
            os::unix::{
                ffi::OsStrExt,
                fs::{symlink, PermissionsExt},
            },
        };

        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("private");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&real)
            .unwrap();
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
        std::thread::spawn(move || {
            let _ = tx.send(read_private_secret(&fifo).is_err());
        });
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap());
        for mode in [0o400, 0o640, 0o604, 0o1600] {
            fs::set_permissions(&real, fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                read_private_secret(&real).is_err(),
                "accepted mode {mode:o}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn credential_rejects_macos_extended_acl() {
        use std::{io::Write, process::Command};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(file, "{}", muninn_core::util::random_token()).unwrap();
        assert!(read_private_secret(&path).is_ok());
        assert!(Command::new("/bin/chmod")
            .args(["+a", "everyone allow read"])
            .arg(&path)
            .status()
            .unwrap()
            .success());
        assert_eq!(file.metadata().unwrap().mode() & 0o7777, 0o600);
        assert!(read_private_secret(&path).is_err());
    }

    #[tokio::test]
    async fn stale_credential_refresh_has_no_waiting_queue() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let credential = Arc::new(Credential::new(dir.path().join("not-read")));
        let _held = credential.refresh.try_acquire().unwrap();
        let page_reads = Arc::new(BridgeReads::open(&core.paths.db_dir).unwrap());
        let state = DesktopState {
            inner: crate::router(core.clone()),
            core,
            page_reads,
            authority: "bridge.test".into(),
            credential: credential.clone(),
            deadlines: DEADLINES,
            api_slots: Arc::new(Semaphore::new(MAX_API_REQUESTS)),
        };
        let request = |auth: &str| {
            axum::http::Request::builder()
                .uri("/api/session")
                .header(header::HOST, "bridge.test")
                .header(header::AUTHORIZATION, auth)
                .body(Body::empty())
                .unwrap()
        };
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
            let worker = time::timeout(Duration::from_secs(3), entered_rx)
                .await
                .unwrap()
                .unwrap();
            assert_ne!(worker, caller);
        };
        let (result, ()) = tokio::join!(attempt, observe);
        assert_eq!(result, Err(StatusCode::TOO_MANY_REQUESTS));
        assert!(credential.fresh(|_| ()).is_none());
        assert_eq!(
            credential
                .ensure_fresh(AUTH_TIMEOUT, |_| Err(BAD_SECRET))
                .await,
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        release_tx.send(()).unwrap();
        let _released = time::timeout(AUTH_TIMEOUT, credential.refresh.acquire())
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn bridge_projection_drops_unknown_fields_and_invalid_urls() {
        let mut view = json!({"entry": {"id": "aaaaaaaaaaa.360", "error": "diagnostic",
            "stderr": "diagnostic", "source_url": "file:///not-public", "new_field": "not approved"}, "ok": true});
        JsonProjection::EntryEnvelope.project(&mut view).unwrap();
        assert_eq!(
            view,
            json!({"entry": {"id": "aaaaaaaaaaa.360", "source_url": null}, "ok": true})
        );
        for raw in [
            "invalid",
            "//example.test/path",
            "file:///secret",
            "data:text/plain,not-public",
            "https://[::1]:47879/path",
        ] {
            let mut view = json!({"video_id": "invalid", "source_url": raw, "thumb_url": raw, "media_url": raw});
            JsonProjection::Entry.project(&mut view).unwrap();
            for field in ["source_url", "thumb_url", "media_url"] {
                assert!(view[field].is_null());
            }
        }
        let mut item = json!({"video_id":"tt_7668090902816017671", "source_url":"https://example.test/opaque"});
        project_feed_item(&mut item).unwrap();
        assert_eq!(
            item["source_url"],
            "https://www.tiktok.com/@_/video/7668090902816017671"
        );
        assert_eq!(item["thumb_url"], "/thumb/tt_7668090902816017671");
        assert_eq!(
            source_video_url("tt_abcdefgh").as_deref(),
            Some("https://www.youtube.com/watch?v=tt_abcdefgh")
        );
    }

    #[test]
    fn bridge_bounds_serialized_json_including_escape_expansion() {
        let secrets = ResponseSecrets {
            core: String::new(),
            bearer: String::new(),
        };
        let text = char::from(34).to_string();
        let exact = projected_response(
            StatusCode::OK,
            json!(text.repeat(MAX_JSON_RESPONSE_BYTES / 2 - 1)),
            &secrets,
        );
        assert_eq!(exact.status(), StatusCode::OK);
        assert_eq!(
            exact.body().size_hint().exact(),
            Some(MAX_JSON_RESPONSE_BYTES as u64)
        );
        let oversized = projected_response(
            StatusCode::OK,
            json!(text.repeat(MAX_JSON_RESPONSE_BYTES / 2)),
            &secrets,
        );
        assert_eq!(oversized.status(), StatusCode::BAD_GATEWAY);
    }

    #[test]
    fn bridge_page_budget_returns_retryable_503() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let reads = Arc::new(BridgeReads::open(&core.paths.db_dir).unwrap());
        let mut req = Request::new(Body::empty());
        req.extensions_mut().insert(BridgePage {
            limit: 1,
            offset: 0,
        });
        req.extensions_mut().insert(reads);
        let response = crate::read_bridge_page(&req, |page, db| {
            // Make the wall-clock budget expire without relying on a slow
            // database fixture or the throughput of the CI runner.
            std::thread::sleep(Duration::from_millis(300));
            Ok(page.collection(core.jobs_page_view(db, 2, 0)?))
        })
        .unwrap();
        let response = remote_response(response);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "2");

        let retry = crate::read_bridge_page(&req, |page, db| {
            Ok(page.collection(core.jobs_page_view(db, 2, 0)?))
        })
        .unwrap();
        assert_eq!(remote_response(retry).status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn bridge_snapshot_endpoints_retry_while_indexes_are_pending_then_recover() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let item = muninn_core::model::Item {
            video_id: "aaaaaaaaaaa".into(),
            ..Default::default()
        };
        let id = core
            .content
            .add_snapshot("home", None, None, core.now(), &[item])
            .unwrap();
        let db_dir = core.paths.db_dir.clone();
        let mut content = rusqlite::Connection::open(db_dir.join("content.sqlite")).unwrap();
        let writer = content
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        // Keep the write lock across the entire startup window.
        let reads = time::timeout(
            Duration::from_secs(3),
            tokio::task::spawn_blocking(move || BridgeReads::open(&db_dir)),
        )
        .await
        .expect("startup kept waiting for the writer")
        .unwrap()
        .unwrap();
        let reads = Arc::new(reads);
        assert!(!reads.snapshot_indexes_ready());

        let path = dir.path().join("private");
        let secret = muninn_core::util::random_token();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(file, "{secret}").unwrap();
        drop(file);
        let app = DesktopRemote::router(
            "bridge.test".into(),
            core,
            Arc::new(Credential::new(path)),
            DEADLINES,
            reads.clone(),
        );
        let request = |uri: &str| {
            axum::http::Request::builder()
                .uri(uri)
                .header(header::HOST, "bridge.test")
                .header(header::AUTHORIZATION, format!("Bearer {secret}"))
                .body(Body::empty())
                .unwrap()
        };
        let detail = format!("/api/feeds/{id}");
        let snapshots = ["/api/feeds", "/api/feeds/latest", detail.as_str()];
        for uri in snapshots {
            let response = app.clone().oneshot(request(uri)).await.unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            assert_eq!(response.headers()[header::RETRY_AFTER], "2");
            let bytes = body::to_bytes(response.into_body(), 4096).await.unwrap();
            let view: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(view["error"], "snapshot index pending");
        }
        assert_eq!(
            app.clone()
                .oneshot(request("/api/jobs"))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        writer.rollback().unwrap();

        time::timeout(Duration::from_secs(6), async {
            while !reads.snapshot_indexes_ready() {
                time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("background index installation never completed");
        for uri in snapshots {
            let response = app.clone().oneshot(request(uri)).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            let bytes = body::to_bytes(response.into_body(), 4096).await.unwrap();
            let view: Value = serde_json::from_slice(&bytes).unwrap();
            if uri == "/api/feeds" {
                assert_eq!(view[0]["id"].as_i64(), Some(id));
                assert_eq!(view[0]["count"], 1);
            } else {
                assert_eq!(view["id"].as_i64(), Some(id));
                assert_eq!(view["items"][0]["video_id"], "aaaaaaaaaaa");
            }
        }
    }

    #[tokio::test]
    async fn bridge_snapshot_maintenance_status_is_visible_only_to_the_authenticated_owner() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let reads = BridgeReads::open(&core.paths.db_dir)
            .unwrap()
            .with_test_snapshot_index_status(SnapshotIndexStatus::MaintenanceRequired);
        let path = dir.path().join("private");
        let secret = muninn_core::util::random_token();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(file, "{secret}").unwrap();
        drop(file);
        let app = DesktopRemote::router(
            "bridge.test".into(),
            core,
            Arc::new(Credential::new(path)),
            DEADLINES,
            Arc::new(reads),
        );
        let request = |uri: &str, authenticated: bool| {
            let mut request = axum::http::Request::builder()
                .uri(uri)
                .header(header::HOST, "bridge.test");
            if authenticated {
                request = request.header(header::AUTHORIZATION, format!("Bearer {secret}"));
            }
            request.body(Body::empty()).unwrap()
        };
        let response = app
            .clone()
            .oneshot(request("/api/session", false))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = app
            .clone()
            .oneshot(request("/api/session", true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = body::to_bytes(response.into_body(), 4096).await.unwrap();
        let view: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(view["snapshot_indexes"], "maintenance_required");
        for uri in ["/api/feeds", "/api/feeds/latest", "/api/feeds/1"] {
            let response = app.clone().oneshot(request(uri, true)).await.unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            assert!(!response.headers().contains_key(header::RETRY_AFTER));
            let bytes = body::to_bytes(response.into_body(), 4096).await.unwrap();
            let view: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                view["error"],
                "snapshot index pending: run the desktop maintenance action"
            );
        }
        assert_eq!(
            app.oneshot(request("/api/jobs", true))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn bridge_snapshot_decode_times_out_without_holding_reader() {
        use muninn_core::model::Item;
        use std::{
            io::Write,
            sync::{
                atomic::{AtomicUsize, Ordering},
                mpsc,
            },
        };

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let id = core
            .content
            .add_snapshot(
                "home",
                None,
                None,
                core.now(),
                &[
                    Item {
                        video_id: "aaaaaaaaaaa".into(),
                        title: "first".into(),
                        ..Item::default()
                    },
                    Item {
                        video_id: "bbbbbbbbbbb".into(),
                        title: "x".repeat(4 * 1024 * 1024),
                        ..Item::default()
                    },
                ],
            )
            .unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(release_rx);
        let checkpoints = Arc::new(AtomicUsize::new(0));
        let decode_checkpoints = checkpoints.clone();
        let page_reads = BridgeReads::open(&core.paths.db_dir)
            .unwrap()
            .with_snapshot_decode_probe(move || {
                // Pause after the first input/output checks, during the large
                // item's decode. Don't depend on decompression speed on CI.
                if decode_checkpoints.fetch_add(1, Ordering::Relaxed) == 2 {
                    entered_tx
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .send(time::Instant::now())
                        .unwrap();
                    release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                }
            });

        let path = dir.path().join("private");
        let secret = muninn_core::util::random_token();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(file, "{secret}").unwrap();
        drop(file);
        let credential = Arc::new(Credential::new(path));
        assert!(credential.accepts(&secret).await.unwrap());
        let state = Arc::new(DesktopState {
            inner: crate::router(core.clone()),
            core,
            credential,
            page_reads: Arc::new(page_reads),
            authority: "bridge.test".into(),
            deadlines: DEADLINES,
            api_slots: Arc::new(Semaphore::new(MAX_API_REQUESTS)),
        });
        let request = |uri: &str| {
            axum::http::Request::builder()
                .uri(uri)
                .header(header::HOST, "bridge.test")
                .header(header::AUTHORIZATION, format!("Bearer {secret}"))
                .body(Body::empty())
                .unwrap()
        };
        let slow_request = request("/api/feeds/latest?limit=1&offset=1");
        let slow = {
            let state = state.clone();
            tokio::spawn(async move { authorize_and_forward(&state, slow_request).await })
        };
        let entered = time::timeout(Duration::from_secs(3), entered_rx)
            .await
            .unwrap()
            .unwrap();
        time::sleep_until(entered + Duration::from_millis(300)).await;
        // The slow page's budget is exhausted, but its decoder is still
        // paused. A fresh request for the small first item must succeed.
        let fast_uri = format!("/api/feeds/{id}?limit=1");
        let fast = time::timeout(
            Duration::from_secs(3),
            authorize_and_forward(&state, request(&fast_uri)),
        )
        .await;
        let after_fast = checkpoints.load(Ordering::Relaxed);
        release_tx.send(()).unwrap();

        let slow = time::timeout(Duration::from_secs(3), slow)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(slow.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(slow.headers()[header::RETRY_AFTER], "2");
        let fast = fast.unwrap();
        assert_eq!(fast.status(), StatusCode::OK);
        assert_eq!(fast.headers()["x-next-offset"], "1");
        // Reading the 4 MiB tail would require hundreds of checkpoints.
        assert!(
            after_fast < 16,
            "small first page decoded beyond its window"
        );
        assert!(
            checkpoints.load(Ordering::Relaxed) - after_fast < 16,
            "expired decode kept streaming"
        );
        let bytes = body::to_bytes(fast.into_body(), 4096).await.unwrap();
        let view: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(view["items"].as_array().unwrap().len(), 1);
        assert_eq!(view["items"][0]["video_id"], "aaaaaaaaaaa");
    }

    #[test]
    fn bridge_round9_rejects_oversized_compressed_snapshot_within_page_budget() {
        use muninn_core::model::Item;
        use std::{sync::mpsc, thread};

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let first = Item {
            video_id: "aaaaaaaaaaa".into(),
            title: "first".into(),
            ..Item::default()
        };
        let small_id = core
            .content
            .add_snapshot(
                "subscriptions",
                None,
                None,
                core.now(),
                std::slice::from_ref(&first),
            )
            .unwrap();
        // Incompressible enough to exceed the compressed limit even though
        // only the first (small) row of the large snapshot is requested.
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut state = 0x1234_5678u32;
        let tail = (0..16 * 1024 * 1024)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                char::from(alphabet[(state & 63) as usize])
            })
            .collect();
        let large_id = core
            .content
            .add_snapshot(
                "home",
                None,
                None,
                core.now(),
                &[
                    first,
                    Item {
                        video_id: "bbbbbbbbbbb".into(),
                        channel: Some(tail),
                        ..Item::default()
                    },
                ],
            )
            .unwrap();
        let reads = Arc::new(BridgeReads::open(&core.paths.db_dir).unwrap());
        let make_req = |reads| {
            let mut req = Request::new(Body::empty());
            req.extensions_mut().insert(BridgePage {
                limit: 1,
                offset: 0,
            });
            req.extensions_mut().insert(reads);
            req
        };
        let (entered_tx, entered_rx) = mpsc::channel();
        let slow_req = make_req(reads.clone());
        let slow = thread::spawn(move || {
            for latest in [false, true] {
                let response = crate::with_bridge_page(&slow_req, |page, read| {
                    if !latest {
                        entered_tx.send(()).unwrap();
                    }
                    let result = if latest {
                        read.latest_snapshot_page("home", page.limit, page.offset)
                    } else {
                        read.snapshot_page(large_id, page.limit, page.offset)
                    };
                    // The cap must reject the BLOB before the page deadline,
                    // not rely on an expired decode or post-fetch check.
                    assert!(read.check_budget().is_ok());
                    assert!(
                        matches!(result, Err(ref err) if muninn_core::bridge::is_retryable(err))
                    );
                    Ok(page.view(json!(result?.is_some()), false))
                })
                .unwrap();
                let response = remote_response(response);
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(response.headers()[header::RETRY_AFTER], "2");
            }
        });
        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let response = crate::with_bridge_page(&make_req(reads), |page, read| {
            let snapshot = read
                .snapshot_page(small_id, page.limit, page.offset)?
                .unwrap();
            assert_eq!(snapshot.items[0].video_id, "aaaaaaaaaaa");
            Ok(page.view(json!(true), false))
        })
        .unwrap();
        assert_eq!(remote_response(response).status(), StatusCode::OK);
        slow.join().unwrap();
    }

    #[tokio::test]
    async fn bridge_round9_entry_and_library_item_decode_leave_reader_available() {
        use muninn_core::{
            content::KIND_ITEM,
            library_links::{LinkInput, LinksImport},
            videodb::EntryRow,
        };
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let cached = "aaaaaaaaaaa";
        let saved = "bbbbbbbbbbb";
        core.video
            .insert_entry(&EntryRow::new(cached, "360", "360", "manual", 1))
            .unwrap();
        core.import_links(LinksImport {
            items: vec![LinkInput::Url(format!(
                "https://www.youtube.com/watch?v={saved}"
            ))],
            collection: "Saved".into(),
            dry_run: false,
        })
        .unwrap();
        for id in [cached, saved] {
            core.content
                .put_json(
                    KIND_ITEM,
                    id,
                    &json!({"video_id": id, "title": "captured",
                "channel": "x".repeat(1024 * 1024)}),
                    None,
                    core.now(),
                )
                .unwrap();
        }
        let router = crate::router(core.clone());
        for (uri, offset) in [
            ("/api/entries", 0),
            ("/api/library", 0),
            ("/api/library", 1),
        ] {
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let entered_tx = Mutex::new(Some(entered_tx));
            let release_rx = Mutex::new(release_rx);
            let checks = Arc::new(AtomicUsize::new(0));
            let decode_checks = checks.clone();
            let reads = Arc::new(
                BridgeReads::open(&core.paths.db_dir)
                    .unwrap()
                    .with_item_decode_probe(move || {
                        // Pause after the first input/output checks, during inflate.
                        if decode_checks.fetch_add(1, Ordering::Relaxed) == 2 {
                            entered_tx
                                .lock()
                                .unwrap()
                                .take()
                                .unwrap()
                                .send(time::Instant::now())
                                .unwrap();
                            release_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(5))
                                .unwrap();
                        }
                    }),
            );
            let request = |uri: &str, offset| {
                let mut req = axum::http::Request::builder()
                    .uri(uri)
                    .header("x-muninn-token", core.token())
                    .body(Body::empty())
                    .unwrap();
                req.extensions_mut().insert(BridgePage { limit: 1, offset });
                req.extensions_mut().insert(reads.clone());
                req
            };
            let slow_req = request(uri, offset);
            let slow_router = router.clone();
            let slow = tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current()
                    .block_on(slow_router.oneshot(slow_req))
                    .unwrap()
            });
            let entered = time::timeout(Duration::from_secs(3), entered_rx)
                .await
                .unwrap()
                .unwrap();
            time::sleep_until(entered + Duration::from_millis(300)).await;
            let fast = remote_response(
                router
                    .clone()
                    .oneshot(request("/api/jobs", 0))
                    .await
                    .unwrap(),
            );
            release_tx.send(()).unwrap();
            assert_eq!(
                fast.status(),
                StatusCode::OK,
                "reader still held by {uri} offset={offset}"
            );
            let slow = remote_response(
                time::timeout(Duration::from_secs(3), slow)
                    .await
                    .unwrap()
                    .unwrap(),
            );
            assert_eq!(slow.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(slow.headers()[header::RETRY_AFTER], "2");
            assert!(
                checks.load(Ordering::Relaxed) < 16,
                "expired metadata decode kept streaming"
            );
        }
    }

    #[test]
    fn bridge_round9_caps_inflated_item_without_changing_local_metadata() {
        use muninn_core::{content::KIND_ITEM, videodb::EntryRow};

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let id = "aaaaaaaaaaa";
        let entry = EntryRow::new(id, "360", "360", "manual", 1);
        core.video.insert_entry(&entry).unwrap();
        let now = core.now();
        core.set_now_for_tests(Some(now));
        let mut req = Request::new(Body::empty());
        req.extensions_mut().insert(BridgePage {
            limit: 1,
            offset: 0,
        });
        req.extensions_mut()
            .insert(Arc::new(BridgeReads::open(&core.paths.db_dir).unwrap()));
        let read_entries = || {
            crate::with_bridge_page(&req, |page, read| {
                let (rows, has_more) =
                    core.entries_page_view(read, None, page.limit, page.offset)?;
                Ok(page.view(Value::Array(rows), has_more))
            })
            .unwrap()
        };

        let large = 5 * 1024 * 1024;
        core.content
            .put_json(
                KIND_ITEM,
                id,
                &json!({"title": "captured", "channel": "x".repeat(large)}),
                None,
                now,
            )
            .unwrap();
        assert_eq!(
            core.entry_view(&entry)["channel"].as_str().unwrap().len(),
            large
        );
        let response = remote_response(read_entries());
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "2");

        // Ordinary fresh metadata renders identically, and both paths keep
        // the same fallback when that metadata expires.
        core.content
            .put_json(
                KIND_ITEM,
                id,
                &json!({"title": "captured", "channel": "example"}),
                Some(1),
                now,
            )
            .unwrap();
        assert_eq!(core.entry_view(&entry)["title"], "captured");
        for at in [now, now + 1] {
            core.set_now_for_tests(Some(at));
            let response = read_entries();
            assert_eq!(response.status(), StatusCode::OK);
            let view = response.extensions().get::<BridgeView>().unwrap();
            assert_eq!(view.value[0], core.entry_view(&entry));
        }
        assert_ne!(core.entry_view(&entry)["title"], "captured");
    }

    #[test]
    fn bridge_page_reader_contention_returns_503_while_reader_is_held() {
        use std::{sync::mpsc, thread};

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let reads = Arc::new(BridgeReads::open(&core.paths.db_dir).unwrap());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let holder = {
            let reads = reads.clone();
            thread::spawn(move || {
                reads.read(|_| {
                    entered_tx.send(()).unwrap();
                    let _ = release_rx.recv();
                    Ok(())
                })
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();

        let (result_tx, result_rx) = mpsc::channel();
        let contender = thread::spawn(move || {
            let mut req = Request::new(Body::empty());
            req.extensions_mut().insert(BridgePage {
                limit: 1,
                offset: 0,
            });
            req.extensions_mut().insert(reads);
            let response = crate::read_bridge_page(&req, |_, _| {
                panic!("a contended read must never acquire the held guard")
            })
            .unwrap();
            let response = remote_response(response);
            let retry_after = response.headers().get(header::RETRY_AFTER).cloned();
            result_tx.send((response.status(), retry_after)).unwrap();
        });

        // The 250 ms budget must expire while the holder is still blocked.
        // Allow scheduling slack, but never release the holder to get a response.
        let result = result_rx.recv_timeout(Duration::from_millis(750));
        drop(release_tx);
        let (status, retry_after) =
            result.expect("reader did not return within the page budget plus scheduling slack");
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry_after.unwrap().to_str().unwrap(), "2");
        contender.join().unwrap();
        assert!(muninn_core::bridge::is_retryable(
            &holder.join().unwrap().unwrap_err()
        ));
    }

    #[test]
    fn bridge_page_busy_metadata_returns_503_instead_of_defaults() {
        use muninn_core::{migrations, videodb::EntryRow};
        use rusqlite::{Connection, ErrorCode, OpenFlags};

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        // All page selection queries are against video.sqlite. Only the
        // optional content metadata lookup should encounter this lock.
        let path = dir.path().join("busy-content.sqlite");
        let mut writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode = DELETE")
            .unwrap();
        migrations::migrate(&mut writer, migrations::CONTENT_MIGRATIONS).unwrap();
        let content = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let reads = Arc::new(BridgeReads::with_test_content(&core.paths.db_dir, content).unwrap());
        let entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", 1);
        core.video.insert_entry(&entry).unwrap();
        let mut req = Request::new(Body::empty());
        req.extensions_mut().insert(BridgePage {
            limit: 1,
            offset: 0,
        });
        req.extensions_mut().insert(reads);

        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let response = crate::with_bridge_page(&req, |page, read| {
            let result = core.entries_page_view(read, None, page.limit, page.offset);
            // Make sure this exercises retryable lookup errors, not the
            // separate path that replaces an expired result with a 503.
            read.check_budget().unwrap();
            assert!(matches!(&result, Err(muninn_core::Error::Db(rusqlite::Error::SqliteFailure(code, _)))
                if code.code == ErrorCode::DatabaseBusy));
            let (rows, has_more) = result?;
            Ok(page.view(Value::Array(rows), has_more))
        }).unwrap();
        let response = remote_response(response);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "2");

        writer.execute_batch("ROLLBACK").unwrap();
        let retry = crate::with_bridge_page(&req, |page, read| {
            let (rows, has_more) = core.entries_page_view(read, None, page.limit, page.offset)?;
            Ok(page.view(Value::Array(rows), has_more))
        })
        .unwrap();
        assert_eq!(remote_response(retry).status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn bridge_expensive_requests_are_off_thread_and_queue_returns_retryable_503() {
        use std::{io::Write, sync::Condvar};

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let token = muninn_core::util::random_token();
        let path = dir.path().join("private");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(file, "{token}").unwrap();
        drop(file);
        let credential = Arc::new(Credential::new(path));
        assert!(credential.accepts(&token).await.unwrap());

        let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let handler_gate = gate.clone();
        let inner = Router::new().fallback(move |req: Request| {
            let entered = entered_tx.clone();
            let gate = handler_gate.clone();
            async move {
                entered.send(std::thread::current().id()).unwrap();
                let (release, cv) = &*gate;
                let _guard = cv
                    .wait_timeout_while(release.lock().unwrap(), Duration::from_secs(8), |ready| {
                        !*ready
                    })
                    .unwrap();
                req.extensions()
                    .get::<BridgePage>()
                    .unwrap()
                    .collection(Vec::new())
            }
        });
        let page_reads = Arc::new(BridgeReads::open(&core.paths.db_dir).unwrap());
        let state = Arc::new(DesktopState {
            inner,
            core,
            page_reads,
            authority: "bridge.test".into(),
            credential,
            deadlines: DEADLINES,
            api_slots: Arc::new(Semaphore::new(MAX_API_REQUESTS)),
        });
        let app = Router::new().fallback(dispatch).with_state(state);
        let request = || {
            axum::http::Request::builder()
                .uri("/api/entries")
                .header(header::HOST, "bridge.test")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap()
        };
        let mut workers = Vec::new();
        let caller = std::thread::current().id();
        for _ in 0..MAX_API_REQUESTS {
            workers.push(tokio::spawn(app.clone().oneshot(request())));
            let thread = time::timeout(Duration::from_secs(3), entered_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_ne!(thread, caller);
        }
        // Cancel one caller: its blocking handler still owns the slot.
        workers.pop().unwrap().abort();
        let response = app.oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "2");
        assert!(entered_rx.try_recv().is_err());
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        for worker in workers {
            assert_eq!(worker.await.unwrap().unwrap().status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn bridge_assets_share_the_setup_budget_and_release_it_before_streaming() {
        use muninn_core::{
            content::KIND_THUMB,
            videodb::{EntryRow, STATUS_COMPLETE},
        };
        use std::{fs, io::Write};

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let video_id = "aaaaaaaaaaa";
        let data = b"video data";
        let jpeg = [0xff, 0xd8, 0xff, 0xe0];
        let mut entry = EntryRow::new(video_id, "360", "360", "manual", core.now());
        let media_file = core.paths.video_dir.join("fixture.mp4");
        fs::write(&media_file, data).unwrap();
        entry.file_path = Some(media_file.display().to_string());
        entry.status = STATUS_COMPLETE.into();
        entry.ext = Some("mp4".into());
        entry.size_bytes = data.len() as u64;
        core.video.insert_entry(&entry).unwrap();
        core.content
            .put_raw(KIND_THUMB, video_id, &jpeg, Some(60_000), core.now())
            .unwrap();

        let token = muninn_core::util::random_token();
        let path = dir.path().join("private");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        writeln!(file, "{token}").unwrap();
        drop(file);
        let credential = Arc::new(Credential::new(path));
        assert!(credential.accepts(&token).await.unwrap());

        let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel();
        let inner = crate::router(core.clone()).layer(axum::middleware::from_fn(
            move |req: Request, next: axum::middleware::Next| {
                let entered_tx = entered_tx.clone();
                async move {
                    entered_tx.send(std::thread::current().id()).unwrap();
                    next.run(req).await
                }
            },
        ));
        let api_slots = Arc::new(Semaphore::new(MAX_API_REQUESTS));
        let page_reads = Arc::new(BridgeReads::open(&core.paths.db_dir).unwrap());
        let state = DesktopState {
            inner,
            core,
            page_reads,
            authority: "bridge.test".into(),
            credential,
            deadlines: DEADLINES,
            api_slots: api_slots.clone(),
        };
        let media = format!("/media/{}", entry.id);
        let thumb = format!("/thumb/{video_id}");
        let missing_media = "/media/bbbbbbbbbbb.360";
        let request = |path: &str| {
            axum::http::Request::builder()
                .uri(path)
                .header(header::HOST, "bridge.test")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap()
        };

        let held = api_slots.try_acquire_many(MAX_API_REQUESTS as u32).unwrap();
        let (video, thumbnail, missing) = tokio::join!(
            authorize_and_forward(&state, request(&media)),
            authorize_and_forward(&state, request(&thumb)),
            // Even the completeness lookup for a missing entry must wait.
            authorize_and_forward(&state, request(missing_media)),
        );
        for response in [video, thumbnail, missing] {
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[header::RETRY_AFTER], "2");
        }
        assert!(entered_rx.try_recv().is_err());
        drop(held);
        let missing = authorize_and_forward(&state, request(missing_media)).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert!(entered_rx.try_recv().is_err());

        let caller = std::thread::current().id();
        for (path, expected) in [(media.as_str(), &data[..]), (thumb.as_str(), &jpeg[..])] {
            let response = authorize_and_forward(&state, request(path)).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_ne!(entered_rx.try_recv().unwrap(), caller);
            // All setup slots are available even though we have not read the body.
            let _held = api_slots.try_acquire_many(MAX_API_REQUESTS as u32).unwrap();
            let bytes = body::to_bytes(response.into_body(), 64).await.unwrap();
            assert_eq!(bytes.as_ref(), expected);
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn darwin_pins_both_socket_families_to_the_selected_index() {
        use std::os::fd::AsRawFd;

        let index = interface_index(Ipv4Addr::LOCALHOST.into(), |name, _| name == c"lo0").unwrap();
        for (ip, socket, level, option) in [
            (
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                TcpSocket::new_v4().unwrap(),
                libc::IPPROTO_IP,
                libc::IP_BOUND_IF,
            ),
            (
                IpAddr::V6(Ipv6Addr::LOCALHOST),
                TcpSocket::new_v6().unwrap(),
                libc::IPPROTO_IPV6,
                libc::IPV6_BOUND_IF,
            ),
        ] {
            bind_to_interface(&socket, ip, index).unwrap();
            let mut observed: libc::c_uint = 0;
            let mut len = std::mem::size_of_val(&observed) as libc::socklen_t;
            // SAFETY: the live fd and both initialized output buffers are valid.
            let result = unsafe {
                libc::getsockopt(
                    socket.as_raw_fd(),
                    level,
                    option,
                    std::ptr::from_mut(&mut observed).cast(),
                    &mut len,
                )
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
        assert_eq!(
            interface_index(loopback, |candidate, _| candidate == name),
            Some(index)
        );
        assert!(interface_index(loopback, tailnet_interface).is_none());
        assert!(tailnet_interface(c"utun12", flags));
        for name in [c"en0", c"lo0", c"utun", c"utunfoo"] {
            assert!(!tailnet_interface(name, flags));
        }
        assert!(!tailnet_interface(c"utun12", up));
    }
}
