use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Method},
    response::Response,
    routing::any,
    Router,
};
use muninn_media::range::{self, MediaFile};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const FILE_SIZE: usize = 8 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct App(MediaFile);

async fn serve(
    State(app): State<App>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    range::serve(&method, &headers, app.0).await
}

fn fixture() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(FILE_SIZE);
    for (index, (kind, payload)) in [(b"ftyp", 8), (b"mdat", FILE_SIZE - 48), (b"moov", 16)]
        .into_iter()
        .enumerate()
    {
        bytes.extend_from_slice(&((payload + 8) as u32).to_be_bytes());
        bytes.extend_from_slice(kind);
        bytes.extend((0..payload).map(|offset| ((index * 53 + offset * 31) % 251) as u8));
    }
    bytes
}

async fn server() -> (std::net::SocketAddr, tempfile::TempDir, Arc<Vec<u8>>) {
    let bytes = Arc::new(fixture());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("parallel.mp4");
    std::fs::write(&path, bytes.as_slice()).unwrap();
    let app = Router::new()
        .route("/media", any(serve))
        .with_state(App(MediaFile::complete(path, "video/mp4")));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, dir, bytes)
}

async fn request(addr: std::net::SocketAddr, range: &str) -> (TcpStream, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!(
                "GET /media HTTP/1.1\r\nHost: localhost\r\nRange: {range}\r\nConnection: keep-alive\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(DEADLINE, async {
        while !response.windows(4).any(|window| window == b"\r\n\r\n") {
            let mut buffer = [0; 4096];
            let count = stream.read(&mut buffer).await.unwrap();
            assert_ne!(count, 0);
            response.extend_from_slice(&buffer[..count]);
        }
    })
    .await
    .unwrap();
    (stream, response)
}

fn split(response: &[u8]) -> (&str, &[u8]) {
    let at = response.windows(4).position(|window| window == b"\r\n\r\n").unwrap();
    (std::str::from_utf8(&response[..at]).unwrap(), &response[at + 4..])
}

async fn read_body(stream: &mut TcpStream, mut body: Vec<u8>, length: usize) -> Vec<u8> {
    tokio::time::timeout(DEADLINE, async {
        while body.len() < length {
            let mut buffer = vec![0; (length - body.len()).min(64 * 1024)];
            let count = stream.read(&mut buffer).await.unwrap();
            assert_ne!(count, 0);
            body.extend_from_slice(&buffer[..count]);
        }
    })
    .await
    .unwrap();
    body
}

fn assert_range(head: &str, start: usize, end: usize, total: usize) {
    let lower = head.to_ascii_lowercase();
    assert!(head.starts_with("HTTP/1.1 206 Partial Content"));
    assert!(lower.contains(&format!("content-range: bytes {start}-{end}/{total}")));
    assert!(lower.contains(&format!("content-length: {}", end - start + 1)));
}

#[tokio::test]
async fn slow_reader_does_not_block_parallel_ranges() {
    let (addr, _dir, bytes) = server().await;
    let (mut slow, initial) = request(addr, "bytes=0-").await;
    let (head, initial_body) = split(&initial);
    assert!(head.starts_with("HTTP/1.1 200 OK"));
    let mut received = initial_body.to_vec();
    received = read_body(&mut slow, received, 64 * 1024).await;

    tokio::time::sleep(Duration::from_millis(100)).await;
    let (mut fast, response) = request(addr, "bytes=7000000-7004095").await;
    let (head, initial_body) = split(&response);
    assert_range(head, 7_000_000, 7_004_095, bytes.len());
    assert_eq!(read_body(&mut fast, initial_body.to_vec(), 4096).await, bytes[7_000_000..7_004_096]);

    fast.write_all(b"GET /media HTTP/1.1\r\nHost: localhost\r\nRange: bytes=100-199\r\nConnection: keep-alive\r\n\r\n").await.unwrap();
    let response = tokio::time::timeout(DEADLINE, async {
        let mut response = Vec::new();
        while !response.windows(4).any(|window| window == b"\r\n\r\n") {
            let mut buffer = [0; 4096];
            let count = fast.read(&mut buffer).await.unwrap();
            assert_ne!(count, 0);
            response.extend_from_slice(&buffer[..count]);
        }
        response
    }).await.unwrap();
    let (head, initial_body) = split(&response);
    assert_range(head, 100, 199, bytes.len());
    assert_eq!(read_body(&mut fast, initial_body.to_vec(), 100).await, bytes[100..200]);

    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(received, bytes[..received.len()]);
    let next = read_body(&mut slow, received, 512 * 1024).await;
    assert_eq!(next, bytes[..512 * 1024]);
    drop(slow);
}

#[tokio::test]
async fn aborted_range_releases_body_and_allows_followup() {
    let (addr, _dir, bytes) = server().await;
    let (mut abandoned, response) = request(addr, "bytes=0-").await;
    let (head, initial_body) = split(&response);
    assert!(head.starts_with("HTTP/1.1 200 OK"));
    let prefix = read_body(&mut abandoned, initial_body.to_vec(), 64 * 1024).await;
    assert_eq!(prefix, bytes[..64 * 1024]);
    drop(abandoned);

    let (mut followup, response) = request(addr, "bytes=12345-13200").await;
    let (head, body) = split(&response);
    assert_range(head, 12345, 13200, bytes.len());
    assert_eq!(read_body(&mut followup, body.to_vec(), 856).await, bytes[12345..13201]);

    let (mut baseline, response) = request(addr, "bytes=0-524287").await;
    let (head, body) = split(&response);
    assert_range(head, 0, 524287, bytes.len());
    assert_eq!(read_body(&mut baseline, body.to_vec(), 512 * 1024).await, bytes[..512 * 1024]);
}
