use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use http_body_util::BodyExt;
use muninn_media::range::{self, MediaFile};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

fn mp4() -> Vec<u8> {
    let mut bytes = Vec::new();
    for (kind, size, fill) in [(b"ftyp", 8, b'F'), (b"mdat", 64, b'M'), (b"moov", 8, b'V')] {
        bytes.extend_from_slice(&((size + 8) as u32).to_be_bytes());
        bytes.extend_from_slice(kind);
        bytes.resize(bytes.len() + size, fill);
    }
    bytes
}

fn ranged(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, HeaderValue::from_str(value).unwrap());
    headers
}

fn media(path: std::path::PathBuf, growing: Arc<AtomicBool>, total: Option<u64>) -> MediaFile {
    let mut media = MediaFile::complete(path, "video/mp4");
    media.final_size = total;
    media.growing = Arc::new(move || growing.load(Ordering::SeqCst));
    media.first_byte_wait = Duration::from_secs(3);
    media.stall_timeout = Duration::from_secs(3);
    media
}

#[tokio::test]
async fn known_size_tail_waits_and_finished_requests_use_disk_length() {
    let bytes = mp4();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("growing.mp4");
    let split = bytes.len() - 8;
    std::fs::write(&path, &bytes[..split]).unwrap();
    let alive = Arc::new(AtomicBool::new(true));
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let writer_path = path.clone();
    let writer_bytes = bytes.clone();
    let writer_alive = alive.clone();
    let writer = tokio::task::spawn_blocking(move || {
        release_rx.blocking_recv().unwrap();
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(writer_path)
            .unwrap();
        file.write_all(&writer_bytes[split..]).unwrap();
        file.flush().unwrap();
        writer_alive.store(false, Ordering::SeqCst);
    });
    let tail_media = media(path.clone(), alive.clone(), Some(bytes.len() as u64));
    let tail = tokio::spawn(async move {
        range::serve(
            &Method::GET,
            &ranged(&format!("bytes={}-", split)),
            tail_media,
        )
        .await
    });
    let prefix = range::serve(
        &Method::GET,
        &ranged("bytes=0-7"),
        media(path.clone(), alive.clone(), Some(bytes.len() as u64)),
    )
    .await;
    assert_eq!(prefix.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        prefix.headers()[header::CONTENT_RANGE],
        format!("bytes 0-7/{}", bytes.len())
    );
    assert_eq!(
        prefix
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        &bytes[..8]
    );
    release_tx.send(()).unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), tail)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "8");
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        &bytes[split..]
    );
    writer.await.unwrap();

    let stale_alive = Arc::new(AtomicBool::new(true));
    let stale = media(
        path.clone(),
        stale_alive.clone(),
        Some(bytes.len() as u64 + 9),
    );
    let short = range::serve(
        &Method::GET,
        &ranged(&format!("bytes={}-", bytes.len() - 4)),
        stale,
    )
    .await;
    assert_eq!(
        short.headers()[header::CONTENT_RANGE],
        format!(
            "bytes {}-{}/{}",
            bytes.len() - 4,
            bytes.len() + 8,
            bytes.len() + 9
        )
    );
    stale_alive.store(false, Ordering::SeqCst);
    assert!(short.into_body().collect().await.is_err());

    let complete = media(path.clone(), alive.clone(), Some(bytes.len() as u64 + 9));
    let suffix = range::serve(&Method::GET, &ranged("bytes=-4"), complete.clone()).await;
    assert_eq!(
        suffix.headers()[header::CONTENT_RANGE],
        format!(
            "bytes {}-{}/{}",
            bytes.len() - 4,
            bytes.len() - 1,
            bytes.len()
        )
    );
    assert_eq!(
        suffix
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        &bytes[bytes.len() - 4..]
    );
    assert_eq!(
        range::serve(
            &Method::GET,
            &ranged(&format!("bytes={}-", bytes.len())),
            complete
        )
        .await
        .status(),
        StatusCode::RANGE_NOT_SATISFIABLE
    );
}

#[tokio::test]
async fn unknown_size_get_waits_without_holding_head() {
    let bytes = mp4();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unknown.mp4");
    std::fs::write(&path, &bytes[..16]).unwrap();
    let alive = Arc::new(AtomicBool::new(true));
    let get_media = media(path.clone(), alive.clone(), None);
    let get =
        tokio::spawn(
            async move { range::serve(&Method::GET, &ranged("bytes=32-47"), get_media).await },
        );
    // The GET is expected to be waiting for bytes; the test cannot observe the waiter directly.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut get = get;
    let mut pending_checks = 0;
    while pending_checks < 3 {
        match tokio::time::timeout(Duration::from_millis(50), &mut get).await {
            Err(_) => pending_checks += 1,
            Ok(_) => panic!("GET completed before the file grew"),
        }
    }
    let head = tokio::time::timeout(
        Duration::from_secs(1),
        range::serve(
            &Method::HEAD,
            &ranged("bytes=32-"),
            media(path.clone(), alive.clone(), None),
        ),
    )
    .await
    .expect("HEAD should complete while GET is waiting");
    assert!(!get.is_finished(), "GET should still be pending after HEAD");
    assert_eq!(head.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(head.headers()[header::CONTENT_RANGE], "bytes */*");
    assert!(head
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&bytes[16..])
        .unwrap();
    alive.store(false, Ordering::SeqCst);
    let response = tokio::time::timeout(Duration::from_secs(5), get)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 32-47/*");
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "16");
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        &bytes[32..48]
    );
}
