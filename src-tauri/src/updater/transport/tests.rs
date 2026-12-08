use super::*;
use std::{
    collections::VecDeque,
    future::pending,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Instant as StdInstant,
};

const IDLE: Duration = Duration::from_secs(10);
const URL: &str = "https://example.test/asset";
const TAG: &str = "\"stable\"";

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<(Instant, Option<Resume>)>>,
    replies: Mutex<VecDeque<(Duration, Response<Script>)>>,
}

impl Fake {
    fn new(replies: impl IntoIterator<Item = (Duration, Response<Script>)>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            ..Self::default()
        }
    }
}

struct Script(VecDeque<Step>);

enum Step {
    Chunk(&'static [u8]),
    Delay(u64, &'static [u8]),
    Stall,
    Disconnect,
}

impl Body for Script {
    async fn next(&mut self) -> Result<Option<Bytes>, Failure> {
        match self.0.pop_front() {
            Some(Step::Chunk(bytes)) => Ok(Some(Bytes::from_static(bytes))),
            Some(Step::Delay(seconds, bytes)) => {
                sleep(Duration::from_secs(seconds)).await;
                Ok(Some(Bytes::from_static(bytes)))
            }
            Some(Step::Stall) => pending().await,
            Some(Step::Disconnect) => Err(Failure::Network),
            None => Ok(None),
        }
    }
}

impl Source for Fake {
    type Body = Script;

    async fn get(&self, resume: Option<&Resume>) -> Result<Response<Self::Body>, Failure> {
        self.calls
            .lock()
            .unwrap()
            .push((Instant::now(), resume.cloned()));
        let (delay, response) = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        if !delay.is_zero() {
            sleep(delay).await;
        }
        Ok(response)
    }
}

fn response(
    status: StatusCode,
    headers: &[(h::HeaderName, &str)],
    steps: Vec<Step>,
) -> Response<Script> {
    let mut map = h::HeaderMap::new();
    for (name, value) in headers {
        map.append(name.clone(), h::HeaderValue::from_str(value).unwrap());
    }
    Response {
        status,
        url: Url::parse(URL).unwrap(),
        headers: map,
        body: Script(steps.into()),
    }
}

fn ok(tag: &str, steps: Vec<Step>) -> Response<Script> {
    response(
        StatusCode::OK,
        &[(h::ETAG, tag), (h::CONTENT_LENGTH, "5")],
        steps,
    )
}

fn partial(range: &str, tag: &str, steps: Vec<Step>) -> Response<Script> {
    response(
        StatusCode::PARTIAL_CONTENT,
        &[(h::ETAG, tag), (h::CONTENT_RANGE, range)],
        steps,
    )
}

fn instant(response: Response<Script>) -> (Duration, Response<Script>) {
    (Duration::ZERO, response)
}

#[tokio::test(start_paused = true)]
async fn sending_and_waiting_for_the_first_nonempty_chunk_share_one_deadline() {
    use Step::*;
    let fake = Fake::new([
        (Duration::from_secs(100), ok(TAG, vec![Chunk(b"late!")])),
        (
            Duration::from_secs(7),
            ok(TAG, vec![Delay(2, b""), Delay(2, b"late!")]),
        ),
        instant(ok(TAG, vec![Chunk(b"fresh")])),
    ]);
    let mut events = Vec::new();
    assert_eq!(
        collect(&fake, 8, IDLE, |event| events.push(event))
            .await
            .unwrap(),
        b"fresh".to_vec()
    );
    let calls = fake.calls.lock().unwrap();
    assert_eq!((calls[1].0 - calls[0].0).as_secs(), IDLE.as_secs() + 2);
    assert_eq!((calls[2].0 - calls[1].0).as_secs(), IDLE.as_secs() + 4);
    assert!(calls.iter().all(|(_, resume)| resume.is_none()));
    let stalls = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                Event::Failed {
                    failure: Failure::Stalled,
                    ..
                }
            )
        })
        .count();
    assert_eq!(stalls, 2);
}

#[tokio::test(start_paused = true)]
async fn nonempty_chunks_reset_the_deadline_and_resume_cumulatively_after_a_stall() {
    use Step::*;
    let fake = Fake::new([
        (
            Duration::from_secs(4),
            ok(
                TAG,
                vec![Delay(4, b"a"), Delay(8, b"b"), Delay(7, b""), Stall],
            ),
        ),
        instant(partial(
            "bytes 2-4/5",
            TAG,
            vec![Chunk(b"c"), Delay(8, b"de")],
        )),
    ]);
    let start = Instant::now();
    let mut events = Vec::new();
    assert_eq!(
        collect(&fake, 5, IDLE, |event| events.push(event))
            .await
            .unwrap(),
        b"abcde".to_vec()
    );
    let calls = fake.calls.lock().unwrap();
    assert_eq!((calls[1].0 - start).as_secs(), 28);
    assert_eq!(
        calls[1].1,
        Some(Resume {
            offset: 2,
            etag: h::HeaderValue::from_static(TAG),
            url: Url::parse(URL).unwrap(),
        })
    );
    let progress = events
        .iter()
        .filter_map(|event| match event {
            Event::Progress(p) => Some((p.downloaded, p.content_length)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        progress,
        [(1, Some(5)), (2, Some(5)), (3, Some(5)), (5, Some(5))]
    );
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Retrying {
            retain_partial: true,
            delay,
            ..
        } if *delay == Duration::from_secs(2)
    )));
}

#[tokio::test(start_paused = true)]
async fn range_ignored_with_200_restarts_from_zero_without_appending_old_bytes() {
    use Step::*;
    let fake = Fake::new([
        instant(ok(TAG, vec![Chunk(b"ab"), Disconnect])),
        instant(ok("\"changed\"", vec![Chunk(b"fresh")])),
    ]);
    let mut events = Vec::new();
    assert_eq!(
        collect(&fake, 8, IDLE, |event| events.push(event))
            .await
            .unwrap(),
        b"fresh".to_vec()
    );
    assert_eq!(fake.calls.lock().unwrap()[1].1.as_ref().unwrap().offset, 2);
    assert!(events.contains(&Event::Response {
        attempt: 2,
        mode: Mode::Restarted,
        progress: Progress {
            downloaded: 0,
            content_length: Some(5),
        },
    }));
}

#[tokio::test(start_paused = true)]
async fn weak_missing_or_ambiguous_etags_never_supply_if_range() {
    use Step::*;
    for tags in [
        vec![],
        vec!["W/\"weak\""],
        vec!["bare"],
        vec!["\"a\", \"b\""],
        vec![TAG, TAG],
    ] {
        let headers = tags
            .into_iter()
            .map(|tag| (h::ETAG, tag))
            .collect::<Vec<_>>();
        let fake = Fake::new([
            instant(response(
                StatusCode::OK,
                &headers,
                vec![Chunk(b"ab"), Disconnect],
            )),
            instant(ok(TAG, vec![Chunk(b"fresh")])),
        ]);
        assert_eq!(
            collect(&fake, 8, IDLE, |_| {}).await.unwrap(),
            b"fresh".to_vec()
        );
        assert!(fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|(_, resume)| resume.is_none()));
    }
}

#[tokio::test(start_paused = true)]
async fn inconsistent_206_discards_partial_before_retrying_full() {
    use Step::*;
    for case in 0..13 {
        let mut bad = match case {
            0 => partial("bytes 1-4/5", TAG, vec![Chunk(b"bad")]),
            1 => partial("bytes 2-5/6", TAG, vec![Chunk(b"bad")]),
            2 => partial("bytes 2-4/5", "\"different\"", vec![Chunk(b"bad")]),
            3 => partial("bytes 2-4/5", "W/\"stable\"", vec![Chunk(b"bad")]),
            4 => partial("bytes 2-4/*", TAG, vec![Chunk(b"bad")]),
            5 => partial("bytes 2-5/5", TAG, vec![Chunk(b"bad")]),
            6 => partial("bytes 2-4/5", TAG, vec![Chunk(b"bad!")]),
            _ => partial("bytes 2-4/5", TAG, vec![Chunk(b"bad")]),
        };
        match case {
            7 => bad.url = Url::parse("https://example.test/other").unwrap(),
            8 => {
                bad.headers
                    .insert(h::CONTENT_LENGTH, h::HeaderValue::from_static("2"));
            }
            9 => {
                bad.headers
                    .append(h::CONTENT_RANGE, h::HeaderValue::from_static("bytes 2-4/5"));
            }
            10 => {
                bad.headers.insert(
                    h::CONTENT_TYPE,
                    h::HeaderValue::from_static("multipart/byteranges; boundary=example"),
                );
            }
            11 => {
                bad.headers
                    .insert(h::CONTENT_ENCODING, h::HeaderValue::from_static("gzip"));
            }
            12 => {
                bad.headers
                    .insert(h::CONTENT_LENGTH, h::HeaderValue::from_static("+3"));
            }
            _ => (),
        }
        let fake = Fake::new([
            instant(ok(TAG, vec![Chunk(b"ab"), Disconnect])),
            instant(bad),
            instant(ok(TAG, vec![Chunk(b"fresh")])),
        ]);
        let mut events = Vec::new();
        assert_eq!(
            collect(&fake, 8, IDLE, |event| events.push(event))
                .await
                .unwrap(),
            b"fresh".to_vec()
        );
        let calls = fake.calls.lock().unwrap();
        assert!(calls[1].1.is_some() && calls[2].1.is_none(), "case {case}");
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Failed {
                    attempt: 2,
                    failure: Failure::Range,
                    progress,
                } if progress.downloaded == 2
            )),
            "case {case}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn stale_signed_url_and_416_both_recover_with_a_fresh_request() {
    use Step::*;
    for status in [
        StatusCode::FORBIDDEN,
        StatusCode::RANGE_NOT_SATISFIABLE,
        StatusCode::FOUND,
    ] {
        let fake = Fake::new([
            instant(ok(TAG, vec![Chunk(b"ab"), Disconnect])),
            instant(response(status, &[], vec![])),
            instant(ok(TAG, vec![Chunk(b"fresh")])),
        ]);
        assert_eq!(
            collect(&fake, 8, IDLE, |_| {}).await.unwrap(),
            b"fresh".to_vec()
        );
        let calls = fake.calls.lock().unwrap();
        assert!(calls[1].1.is_some() && calls[2].1.is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn truncated_full_and_short_valid_ranges_can_continue_with_a_validator() {
    use Step::*;
    let fake = Fake::new([
        instant(ok(TAG, vec![Chunk(b"a")])),
        instant(partial("bytes 1-2/5", TAG, vec![Chunk(b"bc")])),
        instant(partial("bytes 3-4/5", TAG, vec![Chunk(b"de")])),
    ]);
    assert_eq!(
        collect(&fake, 5, IDLE, |_| {}).await.unwrap(),
        b"abcde".to_vec()
    );
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls[1].1.as_ref().unwrap().offset, 1);
    assert_eq!(calls[2].1.as_ref().unwrap().offset, 3);
}

#[tokio::test(start_paused = true)]
async fn rejects_oversize_headers_bodies_and_range_totals_without_retrying() {
    use Step::*;
    let fake = Fake::new([instant(ok(TAG, vec![Stall]))]);
    assert_eq!(
        collect(&fake, 4, IDLE, |_| {}).await,
        Err(Failure::TooLarge)
    );
    let fake = Fake::new([instant(response(
        StatusCode::OK,
        &[],
        vec![Chunk(b"ab"), Chunk(b"cde")],
    ))]);
    assert_eq!(
        collect(&fake, 4, IDLE, |_| {}).await,
        Err(Failure::TooLarge)
    );
    let fake = Fake::new([
        instant(response(
            StatusCode::OK,
            &[(h::ETAG, TAG)],
            vec![Chunk(b"ab"), Disconnect],
        )),
        instant(partial("bytes 2-3/500", TAG, vec![Stall])),
    ]);
    assert_eq!(
        collect(&fake, 4, IDLE, |_| {}).await,
        Err(Failure::TooLarge)
    );
    let mut partial = Partial::default();
    partial.append(b"abc", 5).unwrap();
    partial.append(b"de", 5).unwrap();
    assert_eq!(partial.bytes.capacity(), 5);
    assert_eq!(partial.append(b"f", 5), Err(Failure::TooLarge));
    assert_eq!(partial.bytes, b"abcde".to_vec());
}

#[tokio::test(start_paused = true)]
async fn retries_transient_errors_exactly_three_times_with_backoff() {
    let fake =
        Fake::new((0..4).map(|_| instant(response(StatusCode::SERVICE_UNAVAILABLE, &[], vec![]))));
    let start = Instant::now();
    let mut retries = Vec::new();
    let result = collect(&fake, 5, IDLE, |event| {
        if let Event::Retrying {
            attempt,
            max_attempts,
            delay,
            ..
        } = event
        {
            retries.push((attempt, max_attempts, delay.as_secs()));
        }
    })
    .await;
    assert_eq!(result, Err(Failure::Http(StatusCode::SERVICE_UNAVAILABLE)));
    assert_eq!(retries, [(1, 4, 2), (2, 4, 4), (3, 4, 8)]);
    let calls = fake.calls.lock().unwrap();
    let times = calls
        .iter()
        .map(|(at, _)| (*at - start).as_secs())
        .collect::<Vec<_>>();
    assert_eq!(times, [0, 2, 6, 14]);
}

#[tokio::test(start_paused = true)]
async fn rejects_unsolicited_ranges_and_does_not_retry_permanent_errors() {
    use Step::*;
    let fake = Fake::new([
        instant(partial("bytes 0-4/5", TAG, vec![Chunk(b"wrong")])),
        instant(ok(TAG, vec![Chunk(b"fresh")])),
    ]);
    assert_eq!(
        collect(&fake, 5, IDLE, |_| {}).await.unwrap(),
        b"fresh".to_vec()
    );
    for (response, failure) in [
        (
            response(StatusCode::NOT_FOUND, &[], vec![]),
            Failure::Http(StatusCode::NOT_FOUND),
        ),
        (
            response(
                StatusCode::OK,
                &[(h::CONTENT_ENCODING, "gzip")],
                vec![Chunk(b"zip")],
            ),
            Failure::Encoding,
        ),
        (
            response(
                StatusCode::OK,
                &[(h::CONTENT_LENGTH, "18446744073709551616")],
                vec![],
            ),
            Failure::Length,
        ),
        (response(StatusCode::OK, &[], vec![]), Failure::Empty),
    ] {
        let fake = Fake::new([instant(response)]);
        assert_eq!(collect(&fake, 5, IDLE, |_| {}).await, Err(failure));
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
    }
}

#[test]
fn actual_reqwest_request_uses_identity_and_scopes_range_to_the_validated_url() {
    let manifest = Url::parse(URL).unwrap();
    let target = Url::parse("https://cdn.example.test/file?opaque=1").unwrap();
    let client = client_builder().build().unwrap();
    let http = Http {
        fresh: client.clone(),
        ranged: client,
        url: &manifest,
    };
    let fresh = http.request(None).build().unwrap();
    assert_eq!(fresh.url(), &manifest);
    assert!(!fresh.headers().contains_key(h::RANGE));
    assert!(!fresh.headers().contains_key(h::IF_RANGE));
    let resume = Resume {
        offset: 42,
        etag: h::HeaderValue::from_static(TAG),
        url: target.clone(),
    };
    let request = http.request(Some(&resume)).build().unwrap();
    assert_eq!(request.url(), &target);
    assert_eq!(request.headers()[h::ACCEPT_ENCODING], "identity");
    assert_eq!(request.headers()[h::RANGE], "bytes=42-");
    assert_eq!(request.headers()[h::IF_RANGE], TAG);
}

#[tokio::test]
async fn offline_flipped_before_redirect_follow_returns_offline_without_following() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let offline = Arc::new(AtomicBool::new(false));
    let server_offline = offline.clone();
    let server = thread::spawn(move || {
        let deadline = StdInstant::now() + Duration::from_secs(10);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        StdInstant::now() < deadline,
                        "timed out waiting for archive request"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        assert!(line.starts_with("GET /archive "));
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        server_offline.store(true, Ordering::SeqCst);
        let redirect = b"HTTP/1.1 302 Found\r\nLocation: /redirected\r\n\
                         Content-Length: 0\r\nConnection: close\r\n\r\n";
        stream.write_all(redirect).unwrap();
        listener
    });
    let url = Url::parse(&format!("http://{address}/archive")).unwrap();
    let blocked = move || offline.load(Ordering::SeqCst).then_some(Failure::Offline);
    let result = tokio::time::timeout(Duration::from_secs(15), download(&url, true, blocked, |_| {}))
        .await;
    // Keep the listening socket alive until reqwest has returned. An erroneous
    // follow either times out waiting for a response or leaves a queued connection.
    let listener = server.join().unwrap();
    assert_eq!(result.unwrap(), Err(Failure::Offline));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "redirected request must not be sent"
    );
}

#[test]
fn only_https_or_explicit_loopback_smoke_urls_are_allowed() {
    for (url, normal, smoke) in [
        ("https://example.test/asset", true, true),
        ("http://127.0.0.1/asset", false, true),
        ("http://[::1]/asset", false, true),
        ("http://example.test/asset", false, false),
        ("https://user:token@example.test/asset", false, false),
        ("file:///asset", false, false),
    ] {
        let url = Url::parse(url).unwrap();
        assert_eq!(allowed_url(&url, false), normal);
        assert_eq!(allowed_url(&url, true), smoke);
    }
}

#[tokio::test(start_paused = true)]
async fn offline_mode_during_retry_backoff_prevents_the_next_request() {
    let fake = Fake::new([instant(ok(TAG, vec![Step::Disconnect]))]);
    let offline = std::cell::Cell::new(false);
    let started = Instant::now();
    let result = collect_guarded(
        &fake,
        8,
        IDLE,
        || offline.get().then_some(Failure::Offline),
        |event| {
            if matches!(event, Event::Retrying { .. }) {
                offline.set(true);
            }
        },
    )
    .await;
    assert_eq!(result, Err(Failure::Offline));
    assert_eq!(started.elapsed(), Duration::from_secs(2));
    assert_eq!(fake.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn request_boundary_rechecks_after_attempt_observers() {
    for failure in [Failure::Offline, Failure::Cancelled] {
        let fake = Fake::default();
        let blocked = std::cell::Cell::new(None);
        let result = collect_guarded(
            &fake,
            8,
            IDLE,
            || blocked.get(),
            |event| {
                if matches!(event, Event::Attempt { .. }) {
                    blocked.set(Some(failure));
                }
            },
        )
        .await;
        assert_eq!(result, Err(failure));
        assert!(fake.calls.lock().unwrap().is_empty());
    }
}
