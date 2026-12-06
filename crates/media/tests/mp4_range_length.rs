use axum::{
    extract::State,
    http::{HeaderMap, Method},
    routing::any,
    Router,
};
use http_body_util::BodyExt;
use muninn_media::range::{self, MediaFile};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

#[derive(Clone)]
struct App(MediaFile);

async fn serve(
    State(app): State<App>,
    method: Method,
    headers: HeaderMap,
) -> axum::response::Response {
    range::serve(&method, &headers, app.0).await
}

fn mp4_bytes(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| match i {
            0..=3 => 0,
            4..=7 => b'f',
            _ => (i % 251) as u8,
        })
        .collect()
}

async fn get(addr: std::net::SocketAddr, range: Option<&str>) -> (String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let range = range.map_or(String::new(), |v| format!("Range: {v}\r\n"));
    stream
        .write_all(
            format!("GET /media HTTP/1.1\r\nHost: localhost\r\n{range}Connection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (
        String::from_utf8(response[..split].to_vec()).unwrap(),
        response[split + 4..].to_vec(),
    )
}

async fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::net::SocketAddr) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.mp4");
    std::fs::write(&path, mp4_bytes(1000)).unwrap();
    let mut media = MediaFile::complete(path.clone(), "video/mp4");
    media.final_size = Some(9000);
    let app = Router::new()
        .route("/media", any(serve))
        .with_state(App(media));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (dir, path, addr)
}

#[tokio::test]
async fn cached_mp4_length_changes_use_current_disk_size_for_each_request() {
    let (_dir, path, addr) = fixture().await;
    for (range, start, end) in [(None, 0, 1000), (Some("bytes=-10"), 990, 1000)] {
        let (head, body) = get(addr, range).await;
        assert!(
            head.starts_with("HTTP/1.1 200 OK") || head.starts_with("HTTP/1.1 206 Partial Content")
        );
        assert!(head
            .to_ascii_lowercase()
            .contains(&format!("content-length: {}", end - start)));
        assert_eq!(body, mp4_bytes(1000)[start..end]);
    }

    std::fs::write(&path, mp4_bytes(1200)).unwrap();
    let (head, body) = get(addr, Some("bytes=-10")).await;
    assert!(head
        .to_ascii_lowercase()
        .contains("content-range: bytes 1190-1199/1200"));
    assert!(head.to_ascii_lowercase().contains("content-length: 10"));
    assert_eq!(body, mp4_bytes(1200)[1190..]);

    let (head, body) = get(addr, Some("bytes=1000-")).await;
    assert!(head.starts_with("HTTP/1.1 206 Partial Content"));
    assert!(head
        .to_ascii_lowercase()
        .contains("content-range: bytes 1000-1199/1200"));
    assert_eq!(body, mp4_bytes(1200)[1000..]);
    std::fs::write(&path, mp4_bytes(800)).unwrap();
    let (head, body) = get(addr, Some("bytes=1000-")).await;
    assert!(head.starts_with("HTTP/1.1 416 Range Not Satisfiable"));
    assert!(head
        .to_ascii_lowercase()
        .contains("content-range: bytes */800"));
    assert!(body.is_empty());
}

#[tokio::test]
async fn complete_response_snapshot_reports_external_truncate_during_body() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.mp4");
    let original = mp4_bytes(600_000);
    std::fs::write(&path, &original).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("range", "bytes=0-599999".parse().unwrap());
    let media = MediaFile::complete(path.clone(), "video/mp4");
    let mut response = range::serve(&Method::GET, &headers, media).await;
    assert_eq!(response.headers()["content-length"], "600000");
    let first = response
        .body_mut()
        .frame()
        .await
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert!(first.len() < original.len());
    assert_eq!(first.as_ref(), &original[..first.len()]);
    std::fs::write(path, mp4_bytes(100_000)).unwrap();
    // The next pull observes that the snapshotted response can no longer be fulfilled.
    let result = response.into_body().collect().await;
    assert!(result.is_err());
}
