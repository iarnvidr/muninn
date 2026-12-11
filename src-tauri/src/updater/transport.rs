//! Bounded transport for the *unverified* updater archive. Only the caller can verify it.
use bytes::Bytes;
use reqwest::{header as h, StatusCode};
use std::{error::Error, fmt, future::Future, pin::Pin, time::Duration};
use tokio::time::{sleep, timeout_at, Instant};
use url::Url;

const MAX_BYTES: usize = 256 * 1024 * 1024;
const MAX_ATTEMPTS: u8 = 4; // initial request plus three retries
const NO_BYTES_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Url,
    Request,
    Network,
    Http(StatusCode),
    Stalled,
    Encoding,
    Length,
    Range,
    ResumeRejected(StatusCode),
    Truncated,
    TooLarge,
    Allocation,
    Empty,
    Offline,
    Cancelled,
}

impl Failure {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Url => "invalid_download_url",
            Self::Request => "download_request_failed",
            Self::Network => "network_error",
            Self::Http(_) => "http_status",
            Self::Stalled => "no_bytes_timeout",
            Self::Encoding => "unexpected_content_encoding",
            Self::Length => "invalid_content_length",
            Self::Range => "invalid_content_range",
            Self::ResumeRejected(_) => "resume_rejected",
            Self::Truncated => "incomplete_body",
            Self::TooLarge => "payload_too_large",
            Self::Allocation => "allocation_failed",
            Self::Empty => "empty_payload",
            Self::Offline => "offline",
            Self::Cancelled => "cancelled",
        }
    }

    pub(super) fn message(self, progress: Progress) -> String {
        if self != Self::Stalled {
            return self.to_string();
        }
        let downloaded = progress.downloaded as f64 / 1_000_000.0;
        match progress.content_length {
            Some(total) => format!(
                "Download stalled at {downloaded:.1} of {:.1} MB: check your connection",
                total as f64 / 1_000_000.0
            ),
            None => format!("Download stalled at {downloaded:.1} MB: check your connection"),
        }
    }

    pub(super) fn http_status(self) -> Option<u16> {
        match self {
            Self::Http(status) | Self::ResumeRejected(status) => Some(status.as_u16()),
            _ => None,
        }
    }

    fn retryable(self) -> bool {
        match self {
            Self::Http(status) => {
                status.is_server_error()
                    || matches!(
                        status,
                        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                    )
            }
            Self::Network
            | Self::Stalled
            | Self::Range
            | Self::ResumeRejected(_)
            | Self::Truncated => true,
            _ => false,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Url => "The update download URL is not allowed.",
            Self::Request => "Could not start the update download.",
            Self::Network => "The update download connection was interrupted.",
            Self::Http(status) => {
                return write!(f, "Update download failed (HTTP {}).", status.as_u16())
            }
            Self::Stalled => "The update download stalled. Check your connection.",
            Self::Encoding => "The server used an unexpected update download encoding.",
            Self::Length => "The server sent an invalid update download length.",
            Self::Range => "The server sent an invalid update download range.",
            Self::ResumeRejected(_) => "The server would not resume the update download.",
            Self::Truncated => "The update download ended before all bytes arrived.",
            Self::TooLarge => "The update exceeds the download size limit.",
            Self::Allocation => "There is not enough memory to download the update.",
            Self::Empty => "The server returned an empty update download.",
            Self::Offline => "The update download was stopped because offline mode is enabled.",
            Self::Cancelled => "The update download was cancelled.",
        };
        f.write_str(message)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Progress {
    pub downloaded: u64,
    pub content_length: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Fresh,
    Resumed,
    Restarted,
}

impl Mode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Resumed => "resumed",
            Self::Restarted => "restarted",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event {
    Attempt {
        attempt: u8,
        range_requested: bool,
        progress: Progress,
    },
    Response {
        attempt: u8,
        mode: Mode,
        progress: Progress,
    },
    Progress(Progress),
    Failed {
        attempt: u8,
        failure: Failure,
        progress: Progress,
    },
    Retrying {
        attempt: u8,
        max_attempts: u8,
        delay: Duration,
        failure: Failure,
        progress: Progress,
        retain_partial: bool,
    },
}

pub(super) async fn download(
    url: &Url,
    allow_loopback_http: bool,
    blocked: impl Fn() -> Option<Failure> + Send + Sync + 'static,
    offline: impl Future<Output = ()>,
    observe: impl FnMut(Event) -> Result<(), Failure>,
) -> Result<Vec<u8>, Failure> {
    if !allowed_url(url, allow_loopback_http) {
        return Err(Failure::Url);
    }
    let blocked = std::sync::Arc::new(blocked);
    let before_redirect = blocked.clone();
    let builder = || {
        let client = client_builder();
        if allow_loopback_http {
            client.no_proxy()
        } else {
            client
        }
    };
    let fresh = builder()
        .redirect(reqwest::redirect::Policy::custom(move |redirect| {
            if let Some(failure) = before_redirect() {
                redirect.error(BlockedRedirect(failure))
            } else if redirect.previous().len() >= 10
                || !allowed_url(redirect.url(), allow_loopback_http)
            {
                redirect.error("update download redirect rejected")
            } else {
                redirect.follow()
            }
        }))
        .build()
        .map_err(|_| Failure::Request)?;
    // A range validator is scoped to the URL that issued it. Do not follow a
    // redirect with If-Range; fall back to a fresh request from the manifest URL.
    let ranged = builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| Failure::Request)?;
    collect_guarded(
        &Http { fresh, ranged, url },
        MAX_BYTES,
        NO_BYTES_TIMEOUT,
        || blocked(),
        offline,
        observe,
    )
    .await
}

pub(super) fn install_crypto_provider() {
    // The updater's reqwest TLS features do not select a crypto provider.
    // Install Ring if one has not already been set by the application.
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

pub(super) fn client_builder() -> reqwest::ClientBuilder {
    install_crypto_provider();
    reqwest::Client::builder()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .referer(false)
        .retry(reqwest::retry::never())
}

fn allowed_url(url: &Url, allow_loopback_http: bool) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match (url.scheme(), url.host()) {
        ("https", Some(_)) => true,
        ("http", Some(url::Host::Ipv4(addr))) => allow_loopback_http && addr.is_loopback(),
        ("http", Some(url::Host::Ipv6(addr))) => allow_loopback_http && addr.is_loopback(),
        _ => false,
    }
}

struct Http<'a> {
    fresh: reqwest::Client,
    ranged: reqwest::Client,
    url: &'a Url,
}

#[derive(Debug)]
struct BlockedRedirect(Failure);

impl fmt::Display for BlockedRedirect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("update download redirect rejected")
    }
}

impl Error for BlockedRedirect {}

fn redirect_block(error: &reqwest::Error) -> Option<Failure> {
    let mut cause: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(error) = cause {
        if let Some(blocked) = error.downcast_ref::<BlockedRedirect>() {
            return Some(blocked.0);
        }
        cause = error.source();
    }
    None
}

impl Http<'_> {
    fn request(&self, resume: Option<&Resume>) -> reqwest::RequestBuilder {
        // Scope the validator to the resource which supplied it, not to the
        // manifest's redirector (GitHub can mint a different signed URL each time).
        let (client, url) = resume.map_or((&self.fresh, self.url), |r| (&self.ranged, &r.url));
        let request = client
            .get(url.clone())
            .header(h::ACCEPT, "application/octet-stream")
            .header(h::ACCEPT_ENCODING, "identity")
            .header(h::USER_AGENT, concat!("Muninn/", env!("CARGO_PKG_VERSION")));
        match resume {
            Some(r) => request
                .header(h::RANGE, format!("bytes={}-", r.offset))
                .header(h::IF_RANGE, r.etag.clone()),
            None => request,
        }
    }
}

struct Response<B> {
    status: StatusCode,
    url: Url,
    headers: h::HeaderMap,
    body: B,
}

trait Source {
    type Body: Body;
    fn get(
        &self,
        resume: Option<&Resume>,
    ) -> impl Future<Output = Result<Response<Self::Body>, Failure>> + Send;
}

trait Body {
    fn next(&mut self) -> impl Future<Output = Result<Option<Bytes>, Failure>> + Send;
}

impl Source for Http<'_> {
    type Body = reqwest::Response;

    async fn get(&self, resume: Option<&Resume>) -> Result<Response<Self::Body>, Failure> {
        let body = self.request(resume).send().await.map_err(|error| {
            // Inspect the private marker before generic redirect classification. Do not
            // surface reqwest errors (they may contain signed redirect URLs).
            if let Some(failure) = redirect_block(&error) {
                failure
            } else if error.is_builder() || error.is_redirect() {
                Failure::Request
            } else {
                Failure::Network
            }
        })?;
        Ok(Response {
            status: body.status(),
            url: body.url().clone(),
            headers: body.headers().clone(),
            body,
        })
    }
}

impl Body for reqwest::Response {
    async fn next(&mut self) -> Result<Option<Bytes>, Failure> {
        self.chunk().await.map_err(|_| Failure::Network)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Resume {
    offset: u64,
    etag: h::HeaderValue,
    url: Url,
}

#[derive(Default)]
struct Partial {
    bytes: Vec<u8>,
    total: Option<u64>,
    validator: Option<(h::HeaderValue, Url)>,
}

impl Partial {
    fn progress(&self) -> Progress {
        Progress {
            downloaded: self.bytes.len() as u64,
            content_length: self.total,
        }
    }

    fn resume(&self) -> Option<Resume> {
        let offset = self.bytes.len() as u64;
        let (etag, url) = self.validator.as_ref()?;
        (offset > 0 && self.total.is_none_or(|total| offset < total)).then(|| Resume {
            offset,
            etag: etag.clone(),
            url: url.clone(),
        })
    }

    fn reset(&mut self) {
        self.bytes.clear();
        self.total = None;
        self.validator = None;
    }

    fn append(&mut self, chunk: &[u8], cap: usize) -> Result<(), Failure> {
        let len = self.bytes.len();
        let needed = len
            .checked_add(chunk.len())
            .filter(|&n| n <= cap)
            .ok_or(Failure::TooLarge)?;
        if needed > self.bytes.capacity() {
            // Bounded geometric growth; do not preallocate based on untrusted headers.
            let target = self.bytes.capacity().saturating_mul(2).max(needed).min(cap);
            self.bytes
                .try_reserve_exact(target - len)
                .map_err(|_| Failure::Allocation)?;
        }
        self.bytes.extend_from_slice(chunk);
        Ok(())
    }
}

#[cfg(test)]
async fn collect(
    source: &impl Source,
    cap: usize,
    idle: Duration,
    mut observe: impl FnMut(Event),
) -> Result<Vec<u8>, Failure> {
    collect_guarded(
        source,
        cap,
        idle,
        || None,
        std::future::pending(),
        |event| {
            observe(event);
            Ok(())
        },
    )
    .await
}

async fn collect_guarded(
    source: &impl Source,
    cap: usize,
    idle: Duration,
    blocked: impl Fn() -> Option<Failure>,
    offline: impl Future<Output = ()>,
    mut observe: impl FnMut(Event) -> Result<(), Failure>,
) -> Result<Vec<u8>, Failure> {
    tokio::pin!(offline);
    let mut partial = Partial::default();
    for attempt in 1..=MAX_ATTEMPTS {
        if let Some(failure) = blocked() {
            return Err(failure);
        }
        let resume = partial.resume();
        observe(Event::Attempt {
            attempt,
            range_requested: resume.is_some(),
            progress: partial.progress(),
        })?;
        // A state/audit observer can take time, so recheck at the actual send
        // boundary, not just before publishing the attempt.
        if let Some(failure) = blocked() {
            return Err(failure);
        }
        let failure = match transfer(
            source,
            &mut partial,
            resume.as_ref(),
            cap,
            idle,
            attempt,
            offline.as_mut(),
            &mut observe,
        )
        .await
        {
            Ok(()) => {
                // EOF can race a mode change after the last watch poll. The
                // caller still gates completion and verification separately.
                if let Some(failure) = blocked() {
                    return Err(failure);
                }
                return Ok(partial.bytes);
            }
            Err(failure @ (Failure::Offline | Failure::Cancelled)) => return Err(failure),
            Err(failure) => failure,
        };
        let progress = partial.progress();
        observe(Event::Failed {
            attempt,
            failure,
            progress,
        })?;
        if attempt == MAX_ATTEMPTS || !failure.retryable() {
            return Err(failure);
        }
        // A bad range cannot repair itself by reusing the same partial. Network and
        // inactivity errors can keep it, but only with a usable strong validator.
        let retain_partial = !matches!(failure, Failure::Range | Failure::ResumeRejected(_))
            && partial.resume().is_some();
        if !retain_partial {
            partial.reset();
        }
        let delay = Duration::from_secs(1 << attempt);
        observe(Event::Retrying {
            attempt,
            max_attempts: MAX_ATTEMPTS,
            delay,
            failure,
            progress,
            retain_partial,
        })?;
        tokio::select! {
            biased;
            _ = &mut offline => return Err(Failure::Offline),
            _ = sleep(delay) => {},
        }
    }
    unreachable!("at least one attempt and the last attempt always returns")
}

// Check the revision at each I/O boundary, not just once per poll of the
// overall transfer: multiple body chunks can be ready in the same poll.
async fn until_offline<T>(
    offline: Pin<&mut impl Future<Output = ()>>,
    work: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    tokio::select! {
        biased;
        _ = offline => Err(Failure::Offline),
        result = work => result,
    }
}

// A single absolute deadline spans send/redirects/headers and the first body byte.
// Subsequent deadlines begin only when a nonempty chunk is received.
async fn before<T>(
    deadline: Instant,
    work: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    if Instant::now() >= deadline {
        return Err(Failure::Stalled);
    }
    let result = timeout_at(deadline, work)
        .await
        .map_err(|_| Failure::Stalled)?;
    // timeout_at can poll a ready inner future first, even at the deadline.
    if Instant::now() >= deadline {
        return Err(Failure::Stalled);
    }
    result
}

async fn transfer(
    source: &impl Source,
    partial: &mut Partial,
    resume: Option<&Resume>,
    cap: usize,
    idle: Duration,
    attempt: u8,
    mut offline: Pin<&mut impl Future<Output = ()>>,
    observe: &mut impl FnMut(Event) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let mut deadline = Instant::now() + idle;
    let Response {
        status,
        url,
        headers,
        mut body,
    } = until_offline(offline.as_mut(), before(deadline, source.get(resume))).await?;
    if resume.is_some()
        && (status.is_redirection()
            || matches!(
                status,
                StatusCode::BAD_REQUEST
                    | StatusCode::UNAUTHORIZED
                    | StatusCode::FORBIDDEN
                    | StatusCode::NOT_FOUND
                    | StatusCode::GONE
                    | StatusCode::PRECONDITION_FAILED
                    | StatusCode::RANGE_NOT_SATISFIABLE
            ))
    {
        // Refresh a stale (possibly expired signed) URL with a new full request.
        return Err(Failure::ResumeRejected(status));
    }
    if !matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT) {
        return Err(Failure::Http(status));
    }
    if status == StatusCode::OK {
        partial.reset();
    }
    // A malformed partial response invalidates the resume, not the entire
    // transfer. Retry from zero rather than carrying any of its bytes forward.
    let (encoding_error, length_error) = if status == StatusCode::PARTIAL_CONTENT {
        (Failure::Range, Failure::Range)
    } else {
        (Failure::Encoding, Failure::Length)
    };
    if singleton(&headers, h::CONTENT_ENCODING, encoding_error)?
        .is_some_and(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(encoding_error);
    }
    let length = singleton(&headers, h::CONTENT_LENGTH, length_error)?
        .map(|value| decimal(value.as_bytes()).ok_or(length_error))
        .transpose()?;

    // response_end is the exclusive offset at which this response must end.
    let (mode, response_end) = if status == StatusCode::OK {
        if headers.contains_key(h::CONTENT_RANGE) {
            return Err(Failure::Range);
        }
        check_cap(length, cap)?;
        partial.total = length;
        partial.validator = strong_etag(&headers).map(|etag| (etag, url));
        let mode = if resume.is_some() {
            Mode::Restarted
        } else {
            Mode::Fresh
        };
        (mode, length)
    } else {
        let resume = resume.ok_or(Failure::Range)?;
        let multipart = headers.get_all(h::CONTENT_TYPE).iter().any(|value| {
            value
                .as_bytes()
                .split(|&b| b == b';')
                .next()
                .is_some_and(|media_type| {
                    media_type
                        .trim_ascii()
                        .eq_ignore_ascii_case(b"multipart/byteranges")
                })
        });
        if resume.url != url || strong_etag(&headers).as_ref() != Some(&resume.etag) || multipart {
            return Err(Failure::Range);
        }
        let header =
            singleton(&headers, h::CONTENT_RANGE, Failure::Range)?.ok_or(Failure::Range)?;
        let (start, end, total) = content_range(header).ok_or(Failure::Range)?;
        if start != resume.offset
            || partial.total.is_some_and(|known| known != total)
            || length.is_some_and(|len| len != end - start + 1)
        {
            return Err(Failure::Range);
        }
        check_cap(Some(total), cap)?;
        partial.total = Some(total);
        (Mode::Resumed, Some(end + 1))
    };
    observe(Event::Response {
        attempt,
        mode,
        progress: partial.progress(),
    })?;

    while let Some(chunk) = until_offline(offline.as_mut(), before(deadline, body.next())).await? {
        if !chunk.is_empty() {
            deadline = Instant::now() + idle;
            if response_end.is_some_and(|end| chunk.len() as u64 > end - partial.bytes.len() as u64)
            {
                // This response does not match its framing. Discard its partial, too.
                return Err(if mode == Mode::Resumed {
                    Failure::Range
                } else {
                    Failure::Length
                });
            }
            partial.append(&chunk, cap)?;
            observe(Event::Progress(partial.progress()))?;
        }
        // Keep cancellation/other tasks responsive even if a body is always ready.
        tokio::task::consume_budget().await;
    }
    let downloaded = partial.bytes.len() as u64;
    if response_end.is_some_and(|end| downloaded != end)
        || partial.total.is_some_and(|total| downloaded != total)
    {
        return Err(Failure::Truncated);
    }
    if downloaded == 0 {
        return Err(Failure::Empty);
    }
    Ok(())
}

fn check_cap(length: Option<u64>, cap: usize) -> Result<(), Failure> {
    if length.is_some_and(|len| len > cap as u64) {
        Err(Failure::TooLarge)
    } else {
        Ok(())
    }
}

fn singleton(
    headers: &h::HeaderMap,
    name: h::HeaderName,
    malformed: Failure,
) -> Result<Option<&h::HeaderValue>, Failure> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    let value = values.next();
    if values.next().is_some() {
        Err(malformed)
    } else {
        Ok(value)
    }
}

fn strong_etag(headers: &h::HeaderMap) -> Option<h::HeaderValue> {
    let etag = singleton(headers, h::ETAG, Failure::Range).ok()??;
    let quoted = etag.as_bytes().strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    // RFC 9110 etagc: %x21 / %x23-7E / obs-text. No weak, bare, multiple or malformed tags.
    quoted
        .iter()
        .all(|&b| b == 0x21 || (0x23..=0x7e).contains(&b) || b >= 0x80)
        .then(|| etag.clone())
}

fn decimal(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    bytes.iter().try_fold(0_u64, |n, &b| {
        b.is_ascii_digit().then_some(())?;
        n.checked_mul(10)?.checked_add(u64::from(b - b'0'))
    })
}

fn content_range(value: &h::HeaderValue) -> Option<(u64, u64, u64)> {
    let (unit, rest) = value.to_str().ok()?.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let (start, end, total) = (
        decimal(start.as_bytes())?,
        decimal(end.as_bytes())?,
        decimal(total.as_bytes())?,
    );
    (start <= end && end < total).then_some((start, end, total))
}

#[cfg(test)]
mod tests;
