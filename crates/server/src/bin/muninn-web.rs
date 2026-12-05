//! Opt-in server + PWA. This never replaces the desktop's embedded Service.
#[path = "../web/browser_capture.rs"]
mod browser_capture;
#[path = "../web/mod.rs"]
mod web;
use muninn_core::{Core, CoreConfig};
<<<<<<< HEAD
use muninn_server::web;
use std::{net::{SocketAddr, ToSocketAddrs}, path::PathBuf};
=======
use std::{
    net::{SocketAddr, ToSocketAddrs},
    path::PathBuf,
};
>>>>>>> origin/main

fn main() {
    if let Err(error) = run() {
        eprintln!("muninn-web: {error}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut bind = std::env::var("MUNINN_WEB_BIND").unwrap_or_else(|_| "127.0.0.1:47872".into());
    let mut origin = std::env::var("MUNINN_WEB_ORIGIN").ok();
    let mut token_file = std::env::var_os("MUNINN_WEB_TOKEN_FILE").map(PathBuf::from);
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut data_dir = std::env::var_os("MUNINN_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share/muninn-server"));
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = |args: &mut std::iter::Skip<std::env::Args>| {
            args.next().ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--bind" => bind = value(&mut args)?,
            "--origin" => origin = Some(value(&mut args)?),
            "--token-file" => token_file = Some(PathBuf::from(value(&mut args)?)),
            "--data-dir" => data_dir = PathBuf::from(value(&mut args)?),
            "--init-token" => {
                use std::io::Write;
                let path = PathBuf::from(value(&mut args)?);
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut file = options.open(&path)?;
                writeln!(file, "{}", muninn_core::util::random_token())?;
                file.sync_all()?;
                println!(
                    "Created token file {} (secret not printed).",
                    path.display()
                );
                return Ok(());
            }
            "--help" | "-h" => {
                println!("muninn-web --token-file FILE [--bind 127.0.0.1:47872] [--origin https://muninn.example] [--data-dir DIR]\nmuninn-web --init-token FILE\nUse a dedicated server data directory, not a running desktop app's directory.");
                return Ok(());
            }
            _ => return Err(format!("unknown option: {arg}").into()),
        }
    }
    let addr: SocketAddr = bind.parse()?;
    if addr.port() == 0 {
        return Err("choose an explicit port".into());
    }
    let origin = match origin {
        Some(origin) => origin,
        None if addr.ip().is_loopback() => format!("http://{addr}"),
        None => return Err("--origin is required for non-loopback listeners".into()),
    };
    if !addr.ip().is_loopback() && !origin.starts_with("https://") {
        return Err(
            "non-loopback listeners require an HTTPS public origin and a trusted TLS reverse proxy"
                .into(),
        );
    }
    let config = match std::env::var("MUNINN_WEB_AUTH") {
        Ok(mode) if mode == "authelia" => {
            // The preview image has a Python gateway in front of this loopback
            // Rust adapter. Only the gateway validates the actual Traefik TCP
            // peer, and each internal request carries a per-start random secret.
            // A direct Rust deployment instead pins the Traefik socket itself.
            match std::env::var("MUNINN_WEB_GATEWAY_SECRET") {
                Ok(secret) => {
                    if !addr.ip().is_loopback() {
                        return Err("an authenticated internal gateway requires a loopback-only Rust listener".into());
                    }
                    web::Config::authelia_gateway(&origin, &secret)?
                }
                Err(std::env::VarError::NotPresent) => {
                    let mut peers = ("traefik", 8082)
                        .to_socket_addrs()?
                        .map(|addr| addr.ip())
                        .collect::<Vec<_>>();
                    peers.sort_unstable();
                    peers.dedup();
                    web::Config::authelia(&origin, peers)?
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(mode) if mode != "token" => {
            return Err("MUNINN_WEB_AUTH must be token or authelia".into());
        }
        Err(error) if error != std::env::VarError::NotPresent => return Err(error.into()),
        _ => {
            let path = token_file.ok_or(
                "--token-file is required for token mode; create one with --init-token first",
            )?;
            let metadata = std::fs::metadata(&path)?;
            if !metadata.is_file() || metadata.len() > 1024 {
                return Err("invalid token file".into());
            }
            web::Config::new(&origin, &std::fs::read_to_string(path)?)?
        }
    };
    // Bind both listeners before starting workers. The capture adapter is never
    // public, even when the public PWA listener is explicitly non-loopback.
    let socket = std::net::TcpListener::bind(addr)?;
    socket.set_nonblocking(true)?;
    let client_proxy = std::env::var("MUNINN_CLIENT_CAPTURE_PROXY").as_deref() == Ok("1");
    if client_proxy && std::env::var("MUNINN_BROWSER_CAPTURE").as_deref() == Ok("1") {
        return Err(
            "client capture proxy and legacy browser capture are mutually exclusive".into(),
        );
    }
    let capture_socket = if std::env::var("MUNINN_BROWSER_CAPTURE").as_deref() == Ok("1") {
        let socket = std::net::TcpListener::bind("127.0.0.1:47873")?;
        socket.set_nonblocking(true)?;
        Some(socket)
    } else {
        None
    };
    let youtube_cookie_reader = if capture_socket.is_some() {
        std::env::var_os("MUNINN_BROWSER_COOKIE_FILE")
            .map(|p| browser_capture::cookie_reader(PathBuf::from(p)))
    } else {
        None
    };
    // ffmpeg reads registered source bytes through the existing feeder. Do
    // not put that token-in-path route on the owner-facing PWA listener.
    let feeder_socket = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    feeder_socket.set_nonblocking(true)?;
    let core = Core::open_with_feeder_port(
        CoreConfig {
            data_dir,
            spawn_workers: true,
            youtube_cookie_reader,
            ..CoreConfig::default()
        },
        feeder_socket.local_addr()?.port(),
    )?;
    let app = web::router(core.clone(), config);
    let feeder_app = muninn_server::feeder_router(core.clone());
    let capture_app = browser_capture::router(core.clone());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    // The local client (not a server browser) uses this existing Rust proxy
    // through a private, authenticated transport. No public CONNECT route.
    let _capture_proxy = if client_proxy {
        Some(muninn_core::proxy::Proxy::spawn_client(
            core.clone(),
            runtime.handle(),
            muninn_core::proxy::ProxyConfig {
                ca_dir: core.paths.data_dir.join("ca"),
                ..Default::default()
            },
            47874,
        )?)
    } else {
        None
    };
    println!(
        "Muninn server PWA: {}/app/ (listener {addr})",
        origin.trim_end_matches('/')
    );
    let result = runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(socket)?;
        let feeder = tokio::net::TcpListener::from_std(feeder_socket)?;
        let capture = async {
            if let Some(socket) = capture_socket {
                let private = tokio::net::TcpListener::from_std(socket)?;
                axum::serve(private, capture_app).await
            } else {
                std::future::pending::<std::io::Result<()>>().await
            }
        };
        tokio::select! {
            result = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).into_future() => result,
            result = axum::serve(feeder, feeder_app).into_future() => result,
            result = capture => result,
        }
    });
    core.shutdown();
    result?;
    Ok(())
}
use std::future::IntoFuture;
