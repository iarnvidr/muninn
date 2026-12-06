use axum::{
    extract::State,
    http::{HeaderMap, Method},
    routing::any,
    Router,
};
use muninn_media::range::{self, MediaFile};
use std::{io, sync::Arc, time::Duration};
mod http_response;
use http_response::read_response;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const CHUNK: usize = 256 * 1024;

#[derive(Clone)]
struct App(MediaFile);

async fn serve(
    State(app): State<App>,
    method: Method,
    headers: HeaderMap,
) -> axum::response::Response {
    range::serve(&method, &headers, app.0).await
}

fn fixture() -> Vec<u8> {
    let mut bytes = Vec::new();
    for (kind, payload, fill) in [
        (b"ftyp", 8, b'F'),
        (b"mdat", CHUNK * 2 + 64, b'M'),
        (b"moov", 32, b'V'),
    ] {
        bytes.extend_from_slice(&((payload + 8) as u32).to_be_bytes());
        bytes.extend_from_slice(kind);
        bytes.resize(bytes.len() + payload, fill);
    }
    bytes
}

#[derive(Clone, Copy)]
enum Action {
    Drain,
    DisconnectAfterPrefix,
}
#[derive(Clone, Copy)]
struct Replay {
    method: &'static str,
    range: &'static str,
    action: Action,
}

const SYNTHETIC_BROWSER_SHAPED_REPLAY: &[Replay] = &[
    Replay {
        method: "GET",
        range: "bytes=0-63",
        action: Action::Drain,
    },
    Replay {
        method: "GET",
        range: "bytes=64-",
        action: Action::DisconnectAfterPrefix,
    },
    Replay {
        method: "GET",
        range: "bytes=-40",
        action: Action::Drain,
    },
    Replay {
        method: "GET",
        range: "bytes=32-95",
        action: Action::Drain,
    },
];

async fn connection(addr: std::net::SocketAddr, step: Replay) -> (TcpStream, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!(
                "{} /media HTTP/1.1\r\nHost: localhost\r\nRange: {}\r\nConnection: close\r\n\r\n",
                step.method, step.range
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !response.windows(4).any(|w| w == b"\r\n\r\n") {
            let mut buf = [0; 1024];
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "headers ended",
                ));
            }
            response.extend_from_slice(&buf[..n]);
        }
        Ok::<_, io::Error>(())
    })
    .await
    .unwrap()
    .unwrap();
    (stream, response)
}

fn split_response(bytes: &[u8]) -> (&str, &[u8]) {
    let at = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (std::str::from_utf8(&bytes[..at]).unwrap(), &bytes[at + 4..])
}

#[tokio::test]
async fn tail_moov_probe_abort_tail_and_seek_back() {
    let bytes = Arc::new(fixture());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.mp4");
    std::fs::write(&path, bytes.as_slice()).unwrap();
    let app = Router::new()
        .route("/media", any(serve))
        .with_state(App(MediaFile::complete(path, "video/mp4")));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    for step in SYNTHETIC_BROWSER_SHAPED_REPLAY {
        let step = *step;
        let (mut stream, mut received) = connection(addr, step).await;
        let (head, initial_body) = split_response(&received);
        if matches!(step.action, Action::DisconnectAfterPrefix) {
            assert!(head.contains("206 Partial Content"));
            assert!(head.contains(&format!("content-length: {}", bytes.len() - 64)));
            received = initial_body.to_vec();
            while received.len() < 1024 {
                let mut buf = [0; 1024];
                let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
                assert_ne!(n, 0);
                received.extend_from_slice(&buf[..n]);
            }
            assert_eq!(received, bytes[64..64 + received.len()]);
            assert!(received.len() < bytes.len() - 64);
            drop(stream);
            continue;
        }
        let content_length = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length: ")
                    .and_then(|v| v.parse::<usize>().ok())
            })
            .unwrap();
        let mut body = initial_body.to_vec();
        while body.len() < content_length {
            let mut buf = [0; 4096];
            let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n]);
        }
        assert_eq!(body.len(), content_length);
        assert_eq!(head.lines().next().unwrap(), "HTTP/1.1 206 Partial Content");
        assert!(head.to_ascii_lowercase().contains("accept-ranges: bytes"));
        let (start, end) = match step.range {
            "bytes=0-63" => (0, 64),
            "bytes=-40" => (bytes.len() - 40, bytes.len()),
            _ => (32, 96),
        };
        let expected = &bytes[start..end];
        assert!(
            head.contains(&format!(
                "Content-Range: bytes {}-{}/{}",
                start,
                start + expected.len() - 1,
                bytes.len()
            )) || head.to_ascii_lowercase().contains(&format!(
                "content-range: bytes {}-{}/{}",
                start,
                start + expected.len() - 1,
                bytes.len()
            ))
        );
        assert!(head
            .to_ascii_lowercase()
            .contains(&format!("content-length: {}", expected.len())));
        assert_eq!(body, expected);
        let mut eof = [0; 1];
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), stream.read(&mut eof))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn complete_mp4_tail_first_and_late_seek_match_disk() {
    let bytes = fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("complete.mp4");
    std::fs::write(&path, &bytes).unwrap();
    let app = Router::new()
        .route("/media", any(serve))
        .with_state(App(MediaFile::complete(path, "video/mp4")));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    for (range, start, end) in [
        ("bytes=-64", bytes.len() - 64, bytes.len()),
        ("bytes=0-1", 0, 2),
        ("bytes=", 0, bytes.len()),
    ] {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(
                format!(
                    "GET /media HTTP/1.1\r\nHost: localhost\r\nRange: {}\r\nConnection: close\r\n\r\n",
                    range
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let (head, initial, surplus) =
            tokio::time::timeout(Duration::from_secs(30), read_response(&mut stream, false))
                .await
                .unwrap()
                .unwrap();
        assert!(head.starts_with(if range == "bytes=" {
            "HTTP/1.1 200"
        } else {
            "HTTP/1.1 206"
        }));
        assert!(head
            .to_ascii_lowercase()
            .contains(&format!("content-length: {}", end - start)));
        let length = end - start;
        let mut body = initial;
        body.extend_from_slice(&surplus);
        while body.len() < length {
            let mut chunk = [0; 4096];
            let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut chunk))
                .await
                .unwrap()
                .unwrap();
            assert_ne!(n, 0);
            body.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(body, bytes[start..end]);
    }
}

#[tokio::test]
async fn complete_mp4_head_does_not_poison_reused_connection() {
    let bytes = fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("complete.mp4");
    std::fs::write(&path, &bytes).unwrap();
    let app = Router::new()
        .route("/media", any(serve))
        .with_state(App(MediaFile::complete(path, "video/mp4")));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"HEAD /media HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n")
        .await
        .unwrap();
    let (head, head_body, head_surplus) =
        tokio::time::timeout(Duration::from_secs(30), read_response(&mut stream, true))
            .await
            .unwrap()
            .unwrap();
    assert!(head.starts_with("HTTP/1.1 200"));
    assert!(head_body.is_empty());
    assert!(head_surplus.is_empty());
    stream
        .write_all(b"GET /media HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let (get_head, get_body, get_surplus) =
        tokio::time::timeout(Duration::from_secs(30), read_response(&mut stream, false))
            .await
            .unwrap()
            .unwrap();
    assert!(get_head.starts_with("HTTP/1.1 200"));
    assert!(get_head
        .to_ascii_lowercase()
        .contains(&format!("content-length: {}", bytes.len())));
    assert_eq!(get_body, bytes);
    assert!(get_surplus.is_empty());
}
