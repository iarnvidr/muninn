//! Mac opt-in only. A bridge is for the Authelia gateway over the tailnet;
//! direct mode is instead for owner-only Tailscale Serve HTTPS on loopback.
use super::{error, Config, Core, Response};
use axum::http::{header, uri::Authority, HeaderMap, StatusCode, Uri};
use std::{
    fs::{self, File},
    io::Read,
    net::{IpAddr, SocketAddr, TcpListener},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::runtime::Handle;

use muninn_core::util::ct_eq;

const BAD_CONFIG: &str = "invalid configuration";
const BAD_SECRET: &str = "missing or invalid private credential";
const BIND_FAILED: &str = "could not open configured socket";

pub(super) struct Machine {
    token_file: PathBuf,
}

impl Machine {
    pub(super) async fn check(
        &self, headers: &HeaderMap, uri: &Uri, core: &Core, authority: &str,
    ) -> Option<Response> {
        if headers.get_all(header::HOST).iter().count() != 1
            || !headers.get(header::HOST).is_some_and(|v| v.as_bytes() == authority.as_bytes())
            || uri.authority().is_some_and(|v| v.as_str() != authority)
            || headers.contains_key(header::ORIGIN)
        {
            return Some(error(StatusCode::FORBIDDEN, "unexpected Host or Origin"));
        }
        // Keep only query keys understood by the scoped read operations. In
        // particular this rejects URL credentials, including encoded aliases.
        if uri.query().is_some_and(|query| !query.is_empty() && query.split('&').any(|pair| {
            !matches!((uri.path(), pair.split_once('=').map(|(key, _)| key)),
                ("/api/entries", Some("state")) | ("/api/feeds", Some("limit" | "kind"))
                | ("/api/feeds/latest", Some("kind")))
        })) {
            return Some(error(StatusCode::BAD_REQUEST, "unsupported query parameter"));
        }
        let provided = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
            .and_then(|v| v.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, secret)| secret)
            .filter(|value| valid_bearer(value) && !core.check_token(value)
                && headers.get_all(header::AUTHORIZATION).iter().count() == 1)
            .map(str::to_owned);
        if let Some(provided) = provided {
            let path = self.token_file.clone();
            // Fail closed on deletion, rotation or permission changes without
            // restarting the desktop. Never use a cookie or identity header.
            let valid = tokio::task::spawn_blocking(move || {
                read_private_secret(&path).is_ok_and(|secret| ct_eq(&provided, &secret))
            }).await.unwrap_or(false);
            if valid { return None; }
        }
        Some(error(StatusCode::UNAUTHORIZED, "bridge authentication required"))
    }
}

fn valid_bearer(secret: &str) -> bool {
    (32..=256).contains(&secret.len()) && secret.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
    })
}

fn read_private_secret(path: &Path) -> Result<String, &'static str> {
    let private = |meta: &fs::Metadata| meta.is_file() && meta.mode() & 0o077 == 0 && meta.len() <= 1024;
    let before = fs::symlink_metadata(path).map_err(|_| BAD_SECRET)?;
    if !private(&before) { return Err(BAD_SECRET); }
    let file = File::open(path).map_err(|_| BAD_SECRET)?;
    let opened = file.metadata().map_err(|_| BAD_SECRET)?;
    if !private(&opened) || (before.dev(), before.ino()) != (opened.dev(), opened.ino()) {
        return Err(BAD_SECRET);
    }
    let mut secret = String::new();
    file.take(1025).read_to_string(&mut secret).map_err(|_| BAD_SECRET)?;
    if secret.len() > 1024 { return Err(BAD_SECRET); }
    Ok(secret.trim().to_owned())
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

pub(crate) struct DesktopRemote {
    addr: SocketAddr,
    config: Config,
}

impl DesktopRemote {
    /// No settings are read unless MUNINN_DESKTOP_REMOTE is `bridge` or
    /// `direct`. Both modes require MUNINN_DESKTOP_REMOTE_BIND (fixed port)
    /// and MUNINN_DESKTOP_REMOTE_TOKEN_FILE (private, under an owner-controlled
    /// directory). Bridge also needs MUNINN_DESKTOP_REMOTE_HOST, the exact Host
    /// sent by the gateway (normally the authority of MUNINN_DESKTOP_URL).
    /// The tailnet policy must restrict that socket to the trusted gateway.
    /// Keep the browser's CSRF checks at that gateway; forward neither Origin
    /// nor browser credentials. Replace or delete the file to revoke a bearer.
    /// Direct needs MUNINN_DESKTOP_REMOTE_ORIGIN and an owner-only Serve ACL;
    /// set MUNINN_DESKTOP_REMOTE_OWNER_ONLY=1 only after applying that ACL and
    /// configuring private Serve HTTPS (not Funnel) to preserve public Host.
    #[cfg(target_os = "macos")]
    pub(crate) fn from_env() -> Result<Option<Self>, &'static str> {
        Self::configured(|key| std::env::var_os(key))
    }

    pub(super) fn configured(
        var: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Option<Self>, &'static str> {
        let Some(mode) = var("MUNINN_DESKTOP_REMOTE") else { return Ok(None); };
        if mode == "0" { return Ok(None); }
        if mode != "bridge" && mode != "direct" { return Err(BAD_CONFIG); }
        let required = |key| var(key).and_then(|value| value.into_string().ok()).ok_or(BAD_CONFIG);
        let addr = required("MUNINN_DESKTOP_REMOTE_BIND")?.parse().map_err(|_| BAD_CONFIG)?;
        let path = var("MUNINN_DESKTOP_REMOTE_TOKEN_FILE").map(PathBuf::from).ok_or(BAD_CONFIG)?;
        if mode == "bridge" {
            Self::bridge(addr, &required("MUNINN_DESKTOP_REMOTE_HOST")?, path).map(Some)
        } else {
            if required("MUNINN_DESKTOP_REMOTE_OWNER_ONLY")? != "1" { return Err(BAD_CONFIG); }
            Self::direct(addr, &required("MUNINN_DESKTOP_REMOTE_ORIGIN")?, &path).map(Some)
        }
    }

    fn bridge(addr: SocketAddr, host: &str, token_file: PathBuf) -> Result<Self, &'static str> {
        let authority: Authority = host.parse().map_err(|_| BAD_CONFIG)?;
        if addr.port() == 0 || !is_tailnet(addr.ip()) || host.contains('@')
            || authority.as_str() != host || authority.host().is_empty()
            || (authority.host() != host && authority.port_u16().is_none_or(|port| port == 0))
        {
            return Err(BAD_CONFIG);
        }
        Ok(Self { addr, config: Config {
            origin: String::new(), authority: host.to_owned(), secure: false, secret: None,
            authelia: None, direct: false, machine: Some(Machine { token_file }),
        } })
    }

    fn direct(addr: SocketAddr, origin: &str, path: &Path) -> Result<Self, &'static str> {
        if !addr.ip().is_loopback() || addr.port() == 0 { return Err(BAD_CONFIG); }
        let (_, authority, secure) = Config::parse_origin(origin).map_err(|_| BAD_CONFIG)?;
        let authority: Authority = authority.parse().map_err(|_| BAD_CONFIG)?;
        let host = authority.host();
        let name = host.strip_suffix(".ts.net").ok_or(BAD_CONFIG)?;
        if !secure || host.len() > 253 || !name.contains('.')
            || (host != authority.as_str() && authority.port_u16().is_none_or(|port| port == 0 || port == 443))
            || !name.split('.').all(|label| {
                !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err(BAD_CONFIG);
        }
        let mut config = Config::new(origin, &read_private_secret(path)?).map_err(|_| BAD_SECRET)?;
        config.direct = true;
        Ok(Self { addr, config })
    }

    pub(crate) fn start(self, core: Arc<Core>, runtime: &Handle) -> Result<(), &'static str> {
        if self.config.machine.is_none() && self.addr.port() == core.port() { return Err(BIND_FAILED); }
        if let Some(machine) = &self.config.machine {
            let secret = read_private_secret(&machine.token_file)?;
            if !valid_bearer(&secret) || core.check_token(&secret) { return Err(BAD_SECRET); }
        } else if self.config.secret.as_deref().is_some_and(|secret| core.check_token(secret)) {
            return Err(BAD_SECRET);
        }
        let socket = TcpListener::bind(self.addr).map_err(|_| BIND_FAILED)?;
        socket.set_nonblocking(true).map_err(|_| BIND_FAILED)?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(socket).map_err(|_| BIND_FAILED)?
        };
        let app = super::router(core, self.config);
        runtime.spawn(async move {
            if axum::serve(listener, app).await.is_err() {
                eprintln!("muninn: optional desktop remote listener stopped");
            }
        });
        Ok(())
    }

    // Check OS-level bind failures without requiring a tailnet address in CI.
    #[cfg(test)]
    pub(super) fn with_test_addr(mut self, addr: SocketAddr) -> Self {
        self.addr = addr;
        self
    }

    #[cfg(test)]
    pub(super) fn into_router(self, core: Arc<Core>) -> axum::Router {
        super::router(core, self.config)
    }
}
