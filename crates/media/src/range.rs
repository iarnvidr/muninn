//! HTTP Range serving for media files, including files that are still being
//! written by the download worker.
//!
//! * Complete file: ordinary 200/206/416 semantics.
//! * Growing file whose final size is known: the advertised total is the final
//!   size; the body tails the file, waiting for bytes the writer has not produced
//!   yet, and is aborted (so the client notices) if the writer dies or stalls.
//! * Growing file of unknown size: ranges are answered with what is on disk now
//!   (`Content-Range: bytes a-b/*`); a range that starts beyond the written part
//!   waits briefly for data.

// This adapter serves bytes from local cache files, including files still growing.
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use std::io::SeekFrom;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const CHUNK: usize = 256 * 1024;

#[derive(Clone)]
pub struct MediaFile {
    pub path: PathBuf,
    pub content_type: String,
    /// Final size when known although the file is still growing.
    pub final_size: Option<u64>,
    /// True while the writer may still append.
    pub growing: Arc<dyn Fn() -> bool + Send + Sync>,
    /// How long a request may wait for the first byte it asked for.
    pub first_byte_wait: Duration,
    /// How long a tailing body tolerates no growth before it is aborted.
    pub stall_timeout: Duration,
}

impl MediaFile {
    pub fn complete(path: PathBuf, content_type: &str) -> MediaFile {
        MediaFile {
            path,
            content_type: content_type.into(),
            final_size: None,
            growing: Arc::new(|| false),
            first_byte_wait: Duration::from_secs(15),
            stall_timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// `bytes=a-` or `bytes=a-b`
    From { start: u64, end: Option<u64> },
    /// `bytes=-n`
    Suffix(u64),
}

/// Parses a single-range `Range` header. Anything unparseable or multi-range
/// returns `None`, which means "ignore the header and send the whole file".
pub fn parse_range(header: &str) -> Option<ByteRange> {
    let spec = header
        .trim()
        .strip_prefix("bytes")?
        .trim_start()
        .strip_prefix('=')?
        .trim();
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    match (a.is_empty(), b.is_empty()) {
        (true, true) => None,
        (true, false) => Some(ByteRange::Suffix(b.parse().ok()?)),
        (false, true) => Some(ByteRange::From {
            start: a.parse().ok()?,
            end: None,
        }),
        (false, false) => {
            let (start, end): (u64, u64) = (a.parse().ok()?, b.parse().ok()?);
            if end < start {
                return None;
            }
            Some(ByteRange::From {
                start,
                end: Some(end),
            })
        }
    }
}

/// Resolves a range against a known total. `Err(())` = unsatisfiable (416).
pub fn resolve(range: ByteRange, total: u64) -> Result<(u64, u64), ()> {
    if total == 0 {
        return Err(());
    }
    match range {
        ByteRange::From { start, end } => {
            if start >= total {
                return Err(());
            }
            Ok((start, end.map_or(total - 1, |e| e.min(total - 1))))
        }
        ByteRange::Suffix(n) => {
            if n == 0 {
                return Err(());
            }
            Ok((total.saturating_sub(n), total - 1))
        }
    }
}

fn base(status: StatusCode, media: &MediaFile, growing: bool) -> axum::http::response::Builder {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, media.content_type.as_str())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(
            header::CACHE_CONTROL,
            if growing {
                "no-store"
            } else {
                "private, no-cache"
            },
        )
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(text))
        .unwrap()
}

fn report_without_body(
    callback: &Option<DeliveryCallback>,
    status: StatusCode,
    outcome: &'static str,
    requested: Instant,
) {
    if let Some(callback) = callback {
        callback(Delivery {
            advertised_length: 0,
            delivered_bytes: 0,
            elapsed_ms: requested.elapsed().as_millis() as u64,
            first_byte_ms: None,
            max_gap_ms: 0,
            outcome,
            status: status.as_u16(),
        });
    }
}

fn unsatisfiable(total: Option<u64>, media: &MediaFile) -> Response {
    let value = match total {
        Some(t) => format!("bytes */{t}"),
        None => "bytes */*".to_string(),
    };
    base(StatusCode::RANGE_NOT_SATISFIABLE, media, false)
        .header(header::CONTENT_RANGE, value)
        .header(header::CONTENT_LENGTH, "0")
        .body(Body::empty())
        .unwrap()
}

pub async fn serve(method: &Method, headers: &HeaderMap, media: MediaFile) -> Response {
    serve_with_delivery(method, headers, media, None).await
}

pub type DeliveryCallback = Arc<dyn Fn(Delivery) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct Delivery {
    pub advertised_length: u64,
    pub delivered_bytes: u64,
    pub elapsed_ms: u64,
    pub first_byte_ms: Option<u64>,
    pub max_gap_ms: u64,
    pub outcome: &'static str,
    pub status: u16,
}

pub async fn serve_with_delivery(
    method: &Method,
    headers: &HeaderMap,
    media: MediaFile,
    callback: Option<DeliveryCallback>,
) -> Response {
    serve_with_delivery_since(method, headers, media, callback, Instant::now()).await
}

/// Serve a media response with delivery timing measured from the original request start.
pub async fn serve_with_delivery_since(
    method: &Method,
    headers: &HeaderMap,
    media: MediaFile,
    callback: Option<DeliveryCallback>,
    requested: Instant,
) -> Response {
    serve_with_delivery_from(method, headers, media, callback, requested).await
}

async fn serve_with_delivery_from(
    method: &Method,
    headers: &HeaderMap,
    media: MediaFile,
    callback: Option<DeliveryCallback>,
    requested: Instant,
) -> Response {
    let len_now = |path: &PathBuf| std::fs::metadata(path).map(|m| m.len());
    let mut cur = match len_now(&media.path) {
        Ok(n) => n,
        Err(_) => {
            report_without_body(&callback, StatusCode::NOT_FOUND, "refused", requested);
            return plain(StatusCode::NOT_FOUND, "media file missing");
        }
    };
    let growing = (media.growing)();
    // A complete file ignores `final_size`; a growing one advertises it when known.
    let total: Option<u64> = if growing { media.final_size } else { Some(cur) };
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_range);
    let head = method == Method::HEAD;

    // Decide (start, end_inclusive, content_range_total, advertised_length, tail)
    let (start, end, range_total, status) = match (range, total) {
        (None, Some(t)) => {
            if t == 0 {
                report_without_body(&callback, StatusCode::OK, "refused", requested);
                return base(StatusCode::OK, &media, growing)
                    .header(header::CONTENT_LENGTH, "0")
                    .body(Body::empty())
                    .unwrap();
            }
            (0, t - 1, Some(t), StatusCode::OK)
        }
        (Some(r), Some(t)) => match resolve(r, t) {
            Ok((s, e)) => (s, e, Some(t), StatusCode::PARTIAL_CONTENT),
            Err(()) => {
                report_without_body(&callback, StatusCode::RANGE_NOT_SATISFIABLE, "refused", requested);
                return unsatisfiable(Some(t), &media);
            }
        },
        // Growing, final size unknown.
        (r, None) => {
            let wanted_start = match r {
                Some(ByteRange::From { start, .. }) => start,
                _ => 0,
            };
            let deadline = Instant::now() + media.first_byte_wait;
            while cur <= wanted_start && (media.growing)() && Instant::now() < deadline && !head {
                tokio::time::sleep(Duration::from_millis(50)).await;
                cur = len_now(&media.path).unwrap_or(cur);
            }
            if cur <= wanted_start && (r.is_some() || cur == 0) {
                let status = if r.is_some() {
                    StatusCode::RANGE_NOT_SATISFIABLE
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                };
                report_without_body(&callback, status, "refused", requested);
                return if r.is_some() {
                    unsatisfiable(None, &media)
                } else {
                    plain(StatusCode::SERVICE_UNAVAILABLE, "no data yet")
                };
            }
            let resolved = match r {
                Some(ByteRange::Suffix(n)) => resolve(ByteRange::Suffix(n), cur),
                Some(range) => resolve(range, cur),
                None => resolve(
                    ByteRange::From {
                        start: 0,
                        end: None,
                    },
                    cur,
                ),
            };
            match resolved {
                Ok((s, e)) => (
                    s,
                    e,
                    None,
                    if r.is_some() {
                        StatusCode::PARTIAL_CONTENT
                    } else {
                        StatusCode::OK
                    },
                ),
                Err(()) => {
                    report_without_body(&callback, StatusCode::RANGE_NOT_SATISFIABLE, "refused", requested);
                    return unsatisfiable(None, &media);
                }
            }
        }
    };

    let length = end - start + 1;
    let mut builder = base(status, &media, growing);
    if status == StatusCode::PARTIAL_CONTENT {
        let total_text = range_total.map_or("*".to_string(), |t| t.to_string());
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total_text}"),
        );
    }
    builder = builder.header(header::CONTENT_LENGTH, length.to_string());
    if head {
        report_without_body(&callback, status, "no_body", requested);
        return builder.body(Body::empty()).unwrap();
    }
    let file = match tokio::fs::File::open(&media.path).await {
        Ok(f) => f,
        Err(_) => {
            report_without_body(&callback, StatusCode::NOT_FOUND, "refused", requested);
            return plain(StatusCode::NOT_FOUND, "media file missing");
        }
    };
    let stream = body_stream(file, start, end, media);
    let stream = match callback {
        Some(callback) => Box::pin(DeliveryStream::new(
            Box::pin(stream),
            length,
            status.as_u16(),
            callback,
            requested,
        )) as std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send>>,
        None => Box::pin(stream)
            as std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send>>,
    };
    builder.body(Body::from_stream(stream)).unwrap_or_else(|_| {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        r.headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        r
    })
}

struct DeliveryStream<S> {
    inner: S,
    callback: DeliveryCallback,
    requested: Instant,
    started: Option<Instant>,
    last: Option<Instant>,
    first_byte_ms: Option<u64>,
    delivered: u64,
    max_gap: u64,
    length: u64,
    status: u16,
    outcome: &'static str,
    ended: bool,
}

impl<S> DeliveryStream<S> {
    fn new(
        inner: S,
        length: u64,
        status: u16,
        callback: DeliveryCallback,
        requested: Instant,
    ) -> Self {
        Self {
            inner,
            callback,
            requested,
            started: None,
            last: None,
            first_byte_ms: None,
            delivered: 0,
            max_gap: 0,
            length,
            status,
            outcome: "aborted",
            ended: false,
        }
    }
}

impl<S> futures_util::Stream for DeliveryStream<S>
where
    S: futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Unpin,
{
    type Item = Result<Vec<u8>, std::io::Error>;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.started.get_or_insert_with(Instant::now);
        match std::pin::Pin::new(&mut self.inner).poll_next(cx) {
            std::task::Poll::Ready(Some(Ok(bytes))) => {
                let now = Instant::now();
                self.started.get_or_insert(now);
                if self.first_byte_ms.is_none() {
                    self.first_byte_ms =
                        Some(now.duration_since(self.requested).as_millis() as u64);
                }
                if let Some(last) = self.last {
                    self.max_gap = self
                        .max_gap
                        .max(now.duration_since(last).as_millis() as u64);
                }
                self.last = Some(now);
                self.delivered += bytes.len() as u64;
                std::task::Poll::Ready(Some(Ok(bytes)))
            }
            std::task::Poll::Ready(Some(Err(e))) => {
                self.started.get_or_insert_with(Instant::now);
                self.outcome = "error";
                self.ended = true;
                std::task::Poll::Ready(Some(Err(e)))
            }
            std::task::Poll::Ready(None) => {
                self.started.get_or_insert_with(Instant::now);
                self.outcome = if self.delivered == self.length {
                    "complete"
                } else {
                    "aborted"
                };
                self.ended = true;
                std::task::Poll::Ready(None)
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl<S> Drop for DeliveryStream<S> {
    fn drop(&mut self) {
        if !self.ended && self.outcome != "error" {
            self.outcome = "aborted";
        }
        (self.callback)(Delivery {
            advertised_length: self.length,
            delivered_bytes: self.delivered,
            // elapsed_ms is request-to-end, matching first_byte_ms and bodyless responses.
            // max_gap_ms remains measured between stream chunks.
            elapsed_ms: self.requested.elapsed().as_millis() as u64,
            first_byte_ms: self.first_byte_ms,
            max_gap_ms: self.max_gap,
            outcome: self.outcome,
            status: self.status,
        });
    }
}

struct StreamState {
    file: tokio::fs::File,
    pos: u64,
    end: u64,
    media: MediaFile,
    last_growth: Instant,
    seeked: bool,
}

fn body_stream(
    file: tokio::fs::File,
    start: u64,
    end: u64,
    media: MediaFile,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> {
    let state = StreamState {
        file,
        pos: start,
        end,
        media,
        last_growth: Instant::now(),
        seeked: false,
    };
    futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if st.pos > st.end {
                return None;
            }
            let available = std::fs::metadata(&st.media.path)
                .map(|m| m.len())
                .unwrap_or(0);
            if st.pos < available {
                if !st.seeked {
                    if let Err(e) = st.file.seek(SeekFrom::Start(st.pos)).await {
                        return Some((Err(e), st));
                    }
                    st.seeked = true;
                }
                let want =
                    ((available - st.pos).min(st.end - st.pos + 1)).min(CHUNK as u64) as usize;
                let mut buf = vec![0u8; want];
                match st.file.read_exact(&mut buf).await {
                    Ok(_) => {
                        st.pos += want as u64;
                        st.last_growth = Instant::now();
                        return Some((Ok(buf), st));
                    }
                    Err(e) => return Some((Err(e), st)),
                }
            }
            // Need bytes the writer has not produced yet.
            if !(st.media.growing)() {
                // The writer finished; re-check once to close the race with its last write.
                let available = std::fs::metadata(&st.media.path)
                    .map(|m| m.len())
                    .unwrap_or(0);
                if st.pos < available {
                    continue;
                }
                let e = std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "download ended before the advertised size",
                );
                st.pos = st.end + 1;
                return Some((Err(e), st));
            }
            if st.last_growth.elapsed() > st.media.stall_timeout {
                let e = std::io::Error::new(std::io::ErrorKind::TimedOut, "download stalled");
                st.pos = st.end + 1;
                return Some((Err(e), st));
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
}

pub fn content_type_for(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "m4a" => "audio/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "opus" | "ogg" => "audio/ogg",
        "aac" => "audio/aac",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn pattern(from: usize, to: usize) -> Vec<u8> {
        (from..to).map(|i| (i % 251) as u8).collect()
    }

    fn headers(range: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(r) = range {
            h.insert(header::RANGE, HeaderValue::from_str(r).unwrap());
        }
        h
    }

    async fn body(resp: Response) -> Result<Vec<u8>, String> {
        resp.into_body()
            .collect()
            .await
            .map(|c| c.to_bytes().to_vec())
            .map_err(|e| e.to_string())
    }

    fn header_str(resp: &Response, name: header::HeaderName) -> String {
        resp.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    }

    fn mp4_file(moov_first: bool) -> (tempfile::TempDir, MediaFile) {
        fn atom(kind: &[u8; 4], payload_len: usize) -> Vec<u8> {
            let mut bytes = Vec::with_capacity(payload_len + 8);
            bytes.extend_from_slice(&((payload_len + 8) as u32).to_be_bytes());
            bytes.extend_from_slice(kind);
            bytes.resize(payload_len + 8, 0);
            bytes
        }
        let ftyp = atom(b"ftyp", 8);
        let mdat = atom(b"mdat", 968);
        let moov = atom(b"moov", 0);
        let mut bytes = Vec::with_capacity(1000);
        if moov_first {
            bytes.extend(moov);
            bytes.extend(ftyp);
            bytes.extend(mdat);
        } else {
            bytes.extend(ftyp);
            bytes.extend(mdat);
            bytes.extend(moov);
        }
        assert_eq!(bytes.len(), 1000);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.mp4");
        std::fs::write(&path, bytes).unwrap();
        (dir, MediaFile::complete(path, "video/mp4"))
    }

    fn complete_file(len: usize) -> (tempfile::TempDir, MediaFile) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.mp4");
        std::fs::write(&path, pattern(0, len)).unwrap();
        (dir, MediaFile::complete(path, "video/mp4"))
    }

    #[test]
    fn parses_range_headers() {
        assert_eq!(
            parse_range("bytes=0-99"),
            Some(ByteRange::From {
                start: 0,
                end: Some(99)
            })
        );
        assert_eq!(
            parse_range("bytes=100-"),
            Some(ByteRange::From {
                start: 100,
                end: None
            })
        );
        assert_eq!(parse_range("bytes=-500"), Some(ByteRange::Suffix(500)));
        assert_eq!(
            parse_range(" bytes = 5-6 "),
            Some(ByteRange::From {
                start: 5,
                end: Some(6)
            })
        );
        assert_eq!(parse_range("bytes=0-1,5-6"), None, "multi-range is ignored");
        assert_eq!(parse_range("bytes=9-3"), None);
        assert_eq!(parse_range("bytes=-"), None);
        assert_eq!(parse_range("items=0-1"), None);
        assert_eq!(parse_range("bytes=a-b"), None);
        assert_eq!(parse_range(""), None);
    }

    #[test]
    fn resolves_against_total() {
        assert_eq!(
            resolve(
                ByteRange::From {
                    start: 0,
                    end: Some(9999)
                },
                100
            ),
            Ok((0, 99))
        );
        assert_eq!(
            resolve(
                ByteRange::From {
                    start: 100,
                    end: None
                },
                100
            ),
            Err(())
        );
        assert_eq!(resolve(ByteRange::Suffix(30), 100), Ok((70, 99)));
        assert_eq!(resolve(ByteRange::Suffix(300), 100), Ok((0, 99)));
        assert_eq!(resolve(ByteRange::Suffix(0), 100), Err(()));
        assert_eq!(
            resolve(
                ByteRange::From {
                    start: 0,
                    end: None
                },
                0
            ),
            Err(())
        );
    }

    #[tokio::test]
    async fn complete_file_full_partial_and_suffix() {
        let (_d, media) = complete_file(1000);
        let r = serve(&Method::GET, &headers(None), media.clone()).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(header_str(&r, header::CONTENT_LENGTH), "1000");
        assert_eq!(header_str(&r, header::ACCEPT_RANGES), "bytes");
        assert_eq!(body(r).await.unwrap(), pattern(0, 1000));

        let r = serve(&Method::GET, &headers(Some("bytes=100-199")), media.clone()).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes 100-199/1000");
        assert_eq!(header_str(&r, header::CONTENT_LENGTH), "100");
        assert_eq!(body(r).await.unwrap(), pattern(100, 200));

        let r = serve(&Method::GET, &headers(Some("bytes=900-")), media.clone()).await;
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes 900-999/1000");
        assert_eq!(body(r).await.unwrap(), pattern(900, 1000));

        let r = serve(&Method::GET, &headers(Some("bytes=-10")), media.clone()).await;
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes 990-999/1000");
        assert_eq!(body(r).await.unwrap(), pattern(990, 1000));

        // End beyond the file is clamped.
        let r = serve(
            &Method::GET,
            &headers(Some("bytes=990-5000")),
            media.clone(),
        )
        .await;
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes 990-999/1000");
    }

    #[tokio::test]
    async fn complete_file_ranges_use_disk_length_not_stale_final_size() {
        let (_d, mut media) = complete_file(1000);
        media.final_size = Some(1500);

        let r = serve(&Method::GET, &headers(Some("bytes=900-")), media.clone()).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes 900-999/1000");
        assert_eq!(header_str(&r, header::CONTENT_LENGTH), "100");
        assert_eq!(body(r).await.unwrap(), pattern(900, 1000));

        let r = serve(&Method::GET, &headers(Some("bytes=-10")), media.clone()).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes 990-999/1000");
        assert_eq!(header_str(&r, header::CONTENT_LENGTH), "10");
        assert_eq!(body(r).await.unwrap(), pattern(990, 1000));

        let r = serve(&Method::GET, &headers(Some("bytes=1000-")), media).await;
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes */1000");
    }

    #[tokio::test]
    async fn cached_mp4_tail_ranges_and_partially_grown_file_headers() {
        // Exercise real atom layouts with moov at the tail and at the front.
        for moov_first in [false, true] {
            let (_dir, media) = mp4_file(moov_first);
            for range in ["bytes=990-", "bytes=-10"] {
                let response = serve(&Method::GET, &headers(Some(range)), media.clone()).await;
                assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
                assert_eq!(
                    header_str(&response, header::CONTENT_RANGE),
                    "bytes 990-999/1000"
                );
                assert_eq!(header_str(&response, header::CONTENT_LENGTH), "10");
                assert_eq!(header_str(&response, header::ACCEPT_RANGES), "bytes");
            }
            let response = serve(&Method::GET, &headers(Some("bytes=0-31")), media).await;
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(
                header_str(&response, header::CONTENT_RANGE),
                "bytes 0-31/1000"
            );
            assert_eq!(header_str(&response, header::CONTENT_LENGTH), "32");
            assert_eq!(header_str(&response, header::ACCEPT_RANGES), "bytes");
        }

        let (_dir, path_media) = complete_file(1000);
        let mut growing = path_media;
        growing.final_size = Some(1200);
        growing.growing = Arc::new(|| true);
        let response = serve(&Method::GET, &headers(Some("bytes=1100-")), growing).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_str(&response, header::CONTENT_RANGE),
            "bytes 1100-1199/1200"
        );
        assert_eq!(header_str(&response, header::CONTENT_LENGTH), "100");
        assert_eq!(header_str(&response, header::ACCEPT_RANGES), "bytes");
        // The advertised range is beyond current disk length. Verify its body
        // remains pending while the requested bytes are absent.
        let mut body = response.into_body();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), body.frame())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn unsatisfiable_invalid_and_head() {
        let (_d, media) = complete_file(1000);
        let r = serve(&Method::GET, &headers(Some("bytes=1000-")), media.clone()).await;
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes */1000");
        // Garbage Range header: serve the whole file.
        let r = serve(&Method::GET, &headers(Some("bytes=oops")), media.clone()).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(body(r).await.unwrap().len(), 1000);
        // HEAD: headers only.
        let r = serve(&Method::HEAD, &headers(Some("bytes=0-9")), media.clone()).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_str(&r, header::CONTENT_LENGTH), "10");
        assert!(body(r).await.unwrap().is_empty());
        // Missing file.
        let missing = MediaFile::complete("/nonexistent/x.mp4".into(), "video/mp4");
        assert_eq!(
            serve(&Method::GET, &headers(None), missing).await.status(),
            StatusCode::NOT_FOUND
        );
    }

    /// Spawns a writer that appends the pattern in steps until `total` bytes exist.
    fn spawn_writer(
        path: PathBuf,
        from: usize,
        total: usize,
        flag: Arc<AtomicBool>,
        delay_ms: u64,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            let mut at = from;
            while at < total {
                let next = (at + 700).min(total);
                f.write_all(&pattern(at, next)).unwrap();
                f.flush().unwrap();
                at = next;
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            flag.store(false, Ordering::SeqCst);
        })
    }

    #[tokio::test]
    async fn growing_file_with_known_size_streams_as_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.mp4");
        std::fs::write(&path, pattern(0, 1000)).unwrap();
        let growing = Arc::new(AtomicBool::new(true));
        let flag = growing.clone();
        let mut media = MediaFile::complete(path.clone(), "video/mp4");
        media.final_size = Some(5000);
        media.growing = Arc::new(move || flag.load(Ordering::SeqCst));
        let writer = spawn_writer(path, 1000, 5000, growing, 60);

        // Total is the final size even though only 1000 bytes exist.
        let r = serve(&Method::GET, &headers(Some("bytes=500-")), media.clone()).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes 500-4999/5000");
        assert_eq!(header_str(&r, header::CONTENT_LENGTH), "4500");
        // The body arrives complete and correct although most of it was not on disk yet.
        assert_eq!(body(r).await.unwrap(), pattern(500, 5000));
        writer.join().unwrap();

        // A seek past the written part waits for it rather than failing.
        let r = serve(
            &Method::GET,
            &headers(Some("bytes=4990-4999")),
            media.clone(),
        )
        .await;
        assert_eq!(body(r).await.unwrap(), pattern(4990, 5000));
    }

    #[tokio::test]
    async fn growing_file_whose_writer_dies_aborts_the_body() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.mp4");
        std::fs::write(&path, pattern(0, 1000)).unwrap();
        let growing = Arc::new(AtomicBool::new(true));
        let flag = growing.clone();
        let mut media = MediaFile::complete(path, "video/mp4");
        media.final_size = Some(5000);
        media.growing = Arc::new(move || flag.load(Ordering::SeqCst));
        let r = serve(&Method::GET, &headers(Some("bytes=0-")), media).await;
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            growing.store(false, Ordering::SeqCst);
        });
        let result = body(r).await;
        killer.join().unwrap();
        assert!(
            result.is_err(),
            "a truncated download must not look like a complete body"
        );
    }

    #[tokio::test]
    async fn growing_file_of_unknown_size_uses_star_total() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.m4a");
        std::fs::write(&path, pattern(0, 1000)).unwrap();
        let growing = Arc::new(AtomicBool::new(true));
        let flag = growing.clone();
        let mut media = MediaFile::complete(path.clone(), "audio/mp4");
        media.first_byte_wait = Duration::from_millis(300);
        media.growing = Arc::new(move || flag.load(Ordering::SeqCst));

        let r = serve(&Method::GET, &headers(Some("bytes=0-")), media.clone()).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes 0-999/*");
        assert_eq!(body(r).await.unwrap(), pattern(0, 1000));

        // Starting past what exists, with no writer progress: 416 after the wait.
        let r = serve(&Method::GET, &headers(Some("bytes=2000-")), media.clone()).await;
        assert_eq!(r.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(header_str(&r, header::CONTENT_RANGE), "bytes */*");

        // ... but data that arrives during the wait is served.
        let mut slow = media.clone();
        slow.first_byte_wait = Duration::from_secs(5);
        let writer = spawn_writer(path, 1000, 3000, growing, 80);
        let r = serve(&Method::GET, &headers(Some("bytes=1500-")), slow).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        let got = body(r).await.unwrap();
        assert_eq!(got[0..10], pattern(1500, 1510)[..]);
        writer.join().unwrap();
    }

    #[tokio::test]
    async fn delivery_stream_reports_complete_aborted_and_error() {
        let (_dir, media) = complete_file(600_000);
        let result = Arc::new(std::sync::Mutex::new(None));
        let sink = result.clone();
        let callback: DeliveryCallback = Arc::new(move |delivery| {
            *sink.lock().unwrap() = Some(delivery);
        });
        let response =
            serve_with_delivery(&Method::GET, &headers(None), media.clone(), Some(callback)).await;
        let bytes = body(response).await.unwrap();
        assert_eq!(bytes.len(), 600_000);
        let delivery = result.lock().unwrap().take().unwrap();
        assert_eq!(delivery.outcome, "complete");
        assert_eq!(delivery.delivered_bytes, 600_000);
        assert!(delivery.first_byte_ms.is_some());

        let result = Arc::new(std::sync::Mutex::new(None));
        let sink = result.clone();
        let callback: DeliveryCallback = Arc::new(move |delivery| {
            *sink.lock().unwrap() = Some(delivery);
        });
        let response =
            serve_with_delivery(&Method::GET, &headers(None), media, Some(callback)).await;
        let mut body = response.into_body();
        let _ = body.frame().await.unwrap().unwrap();
        drop(body);
        let delivery = result.lock().unwrap().take().unwrap();
        assert_eq!(delivery.outcome, "aborted");
        assert!(delivery.delivered_bytes > 0);
        assert!(delivery.delivered_bytes < 600_000);

        let result = Arc::new(std::sync::Mutex::new(None));
        let sink = result.clone();
        let callback: DeliveryCallback = Arc::new(move |delivery| {
            *sink.lock().unwrap() = Some(delivery);
        });
        let failing = futures_util::stream::iter(vec![Err(std::io::Error::other("failure"))]);
        let mut stream = DeliveryStream::new(Box::pin(failing), 1, 200, callback, Instant::now());
        use futures_util::StreamExt;
        let _ = stream.next().await;
        drop(stream);
        assert_eq!(result.lock().unwrap().take().unwrap().outcome, "error");
    }

    #[tokio::test]
    async fn delivery_timing_uses_supplied_request_start_for_get_and_head() {
        let (_dir, media) = complete_file(16);
        for method in [Method::GET, Method::HEAD] {
            let events = Arc::new(std::sync::Mutex::new(Vec::new()));
            let sink = events.clone();
            let callback: DeliveryCallback = Arc::new(move |delivery| {
                sink.lock().unwrap().push(delivery);
            });
            let requested = Instant::now() - Duration::from_secs(2);
            let response = serve_with_delivery_since(
                &method,
                &headers(None),
                media.clone(),
                Some(callback),
                requested,
            )
            .await;
            if method == Method::GET {
                assert_eq!(body(response).await.unwrap().len(), 16);
            } else {
                drop(response);
            }
            let events = events.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert!(events[0].elapsed_ms >= 1_500, "{:?}", events[0]);
        }
    }

    #[tokio::test]
    async fn early_range_and_head_responses_report_once() {
        let (_dir, media) = complete_file(1000);
        for (method, range, outcome) in [
            (Method::GET, Some("bytes=1000-"), "refused"),
            (Method::HEAD, None, "no_body"),
        ] {
            let events = Arc::new(std::sync::Mutex::new(Vec::new()));
            let sink = events.clone();
            let callback: DeliveryCallback = Arc::new(move |delivery| {
                sink.lock().unwrap().push(delivery);
            });
            let response =
                serve_with_delivery(&method, &headers(range), media.clone(), Some(callback)).await;
            if method == Method::GET {
                assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
            }
            drop(response);
            let events = events.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].outcome, outcome);
            assert_eq!(events[0].delivered_bytes, 0);
            assert!(events[0].elapsed_ms < 1000);
            assert_eq!(events[0].first_byte_ms, None);
            assert_eq!(events[0].max_gap_ms, 0);
        }
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type_for("mp4"), "video/mp4");
        assert_eq!(content_type_for("M4A"), "audio/mp4");
        assert_eq!(content_type_for("mov"), "video/quicktime");
        assert_eq!(content_type_for("aac"), "audio/aac");
        assert_eq!(content_type_for("wav"), "audio/wav");
        assert_eq!(content_type_for("xyz"), "application/octet-stream");
    }
}
