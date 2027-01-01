//! Playing a video that is not cached yet, while it is being cached.
//!
//! yt-dlp resolves the video and audio stream URLs. ffmpeg then reads them
//! (through the local range feeder below, which fetches 8 MB chunks the way
//! yt-dlp does, because YouTube throttles open-ended requests to ~130 KB/s) and
//! writes two outputs at once without re-encoding:
//!
//! * an HLS playlist of fragmented-MP4 segments, which the player starts on
//!   after the first two segments (a few seconds), and
//! * the final `.mp4` (faststart) that becomes the cache entry. When ffmpeg is
//!   done the same video plays from that file with no network.
//!
//! Nothing is held in RAM beyond the 64 KB copy buffers.
//!
//! Lifecycle rules: one video has at most one active job (starting is serialized
//! and a re-open joins it); an attempt that is being stopped is waited for, never
//! joined; transient failures before the first bytes are retried once with fresh
//! URLs; deliberate stops are logged as `stream.cancelled`, never as failures.

use crate::engine::{Core, RunningJob};
use crate::error::{Error, Result};
use crate::quality::Quality;
use crate::rules::retention_for_request;
use crate::stream_diag::{
    classify_text, reason_for_start_error, redact_error, FailureReason, StreamTuning,
};
use crate::util::valid_video_id;
use crate::videodb::{entry_id, EntryRow, STATUS_CANCELED, STATUS_DOWNLOADING, STATUS_FAILED};
use crate::ytdlp::search_path;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CHUNK: u64 = 8 * 1024 * 1024;
/// Play-while-caching pipelines that may run at once (each is a yt-dlp + an ffmpeg process).
const MAX_STREAMS: usize = 4;
const MAX_START_ERRORS: usize = 128;
static NEXT_STREAM_JOB: AtomicU64 = AtomicU64::new(1);
/// Bound growing HLS documents before any parsing, including status polling.
pub const MAX_HLS_MANIFEST: usize = 2 * 1024 * 1024;
/// Longest error text kept in logs, entries and the watch status.
const ERROR_TEXT_MAX: usize = 200;

/// One upstream stream the feeder can serve ranges of.
#[derive(Clone)]
pub struct Source {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub len: u64,
    pub cookies: Option<Arc<Vec<crate::youtube_session::YoutubeCookie>>>,
    /// Set when the first media byte has been handed to ffmpeg.
    pub first_byte: Option<Arc<AtomicBool>>,
    pub initial: Option<InitialRange>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct StreamState {
    /// Process-local identity; the desktop status document does not expose it.
    #[serde(skip)]
    pub job_id: u64,
    /// "resolving", "starting", "caching", "done", "failed" or "canceled".
    pub phase: String,
    /// Redacted, bounded text; safe to show and to log.
    pub error: Option<String>,
    /// Category of `error` (see `FailureReason`), set when the phase is failed or canceled.
    pub reason: Option<String>,
    pub retryable: bool,
    pub attempt: u32,
    pub progress: f64,
    pub started_ms: i64,
    pub first_segment_ms: Option<i64>,
    pub variant: String,
    pub height: Option<u32>,
    pub entry_id: String,
    pub duration_seconds: Option<f64>,
    pub audio_only: bool,
}

#[derive(Debug)]
pub struct StreamJob {
    pub video_id: String,
    pub state: Mutex<StreamState>,
    pub hls_dir: PathBuf,
}

/// Why starting failed before a job existed (no yt-dlp yet, too many running, ...).
#[derive(Debug, Clone)]
pub struct StartError {
    pub reason: FailureReason,
    pub message: String,
}

/// A web refusal can supersede only the job it was recorded against.
struct WebStartError {
    error: StartError,
    after_job: Option<u64>,
}

#[derive(Default)]
pub struct Streams {
    startup_changed: tokio::sync::Notify,
    pub(crate) resolver: crate::resolver::Resolver,
    /// Why starting a stream failed, per video, for the watch view.
    pub errors: Mutex<HashMap<String, StartError>>,
    web_errors: Mutex<HashMap<String, WebStartError>>,
    pub jobs: Mutex<HashMap<String, Arc<StreamJob>>>,
    pub sources: Mutex<HashMap<String, Source>>,
    /// Serializes admission so a double open cannot create two jobs for one video.
    pub start_lock: Mutex<()>,
    /// Why a running entry was asked to stop (`preempted`, `source_switch`, ...); absent means the user.
    pub cancel_causes: Mutex<HashMap<String, &'static str>>,
    pub tuning: Mutex<StreamTuning>,
    #[cfg(test)]
    before_web_claim: Mutex<Option<BeforeWebClaim>>,
}

#[cfg(test)]
type BeforeWebClaim = Box<dyn FnOnce() + Send>;

/// What went wrong in one attempt.
#[derive(Debug, Clone)]
pub struct Failure {
    pub reason: FailureReason,
    pub message: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    /// Media bytes had already reached ffmpeg: the player may have started, so no silent retry.
    pub after_first_bytes: bool,
}

impl Failure {
    pub fn new(reason: FailureReason, message: impl Into<String>) -> Failure {
        Failure {
            reason,
            message: message.into(),
            exit_code: None,
            signal: None,
            after_first_bytes: false,
        }
    }
    fn from_text(message: impl Into<String>, default: FailureReason) -> Failure {
        let message = message.into();
        let reason = match classify_text(&message) {
            FailureReason::Unknown => default,
            r => r,
        };
        Failure::new(reason, message)
    }
    fn with_status(mut self, status: &ExitStatus) -> Failure {
        self.exit_code = status.code();
        self.signal = signal_of(status);
        self
    }
    fn cancelled() -> Failure {
        Failure::new(FailureReason::Cancelled, "canceled")
    }
}

#[cfg(unix)]
fn signal_of(status: &ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(status)
}
#[cfg(not(unix))]
fn signal_of(_: &ExitStatus) -> Option<i32> {
    None
}

enum Outcome {
    Done,
    Canceled,
    Failed(Failure),
}

enum Admit {
    Join(Arc<StreamJob>),
    /// The previous attempt is being stopped; wait for it.
    Stopping,
    Fresh,
}

/// The variant a watch height is cached as.
pub fn variant_for_height(h: u32) -> Quality {
    match h {
        0..=360 => Quality::P360,
        361..=480 => Quality::P480,
        481..=720 => Quality::P720,
        _ => Quality::P1080,
    }
}

pub fn selector_for(height: u32, audio_only: bool) -> String {
    if audio_only {
        return "ba[ext=m4a][protocol=http]/ba[ext=m4a][protocol=https]/ba[protocol=http]/ba[protocol=https]".into();
    }
    format!(
        "bv*[height<={height}][vcodec^=avc1][protocol=http]+ba[ext=m4a][protocol=http]/bv*[height<={height}][vcodec^=avc1][protocol=https]+ba[ext=m4a][protocol=https]/b[height<={height}][vcodec^=avc1][acodec^=mp4a][protocol=http]/b[height<={height}][vcodec^=avc1][acodec^=mp4a][protocol=https]/bv*[height<={height}][protocol=http]+ba[protocol=http]/bv*[height<={height}][protocol=https]+ba[protocol=https]/b[height<={height}][protocol=http]/b[height<={height}][protocol=https]"
    )
}

pub fn hls_dir_for(cache_dir: &Path, video_id: &str, variant: &str) -> PathBuf {
    cache_dir.join("hls").join(format!("{video_id}.{variant}"))
}

/// These EVENT playlists are recordings being prepared, not live broadcasts.
/// Give native HLS the same explicit start used by hls.js. A saved resume point
/// remains a player seek; it must not change the shared playlist's default.
pub fn recorded_playlist_start(playlist: &str) -> String {
    let mut lines = playlist.lines();
    if lines.next() != Some("#EXTM3U") {
        return playlist.to_owned();
    }
    let mut out = String::from("#EXTM3U\n#EXT-X-START:TIME-OFFSET=0,PRECISE=YES\n");
    for line in lines.filter(|line| !line.starts_with("#EXT-X-START:")) {
        out.push_str(line);
        out.push('\n');
    }
    out
}

pub fn read_hls_manifest(dir: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    std::fs::File::open(dir.join("index.m3u8"))?
        .take(MAX_HLS_MANIFEST as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_HLS_MANIFEST {
        return Err(std::io::Error::other("HLS manifest exceeds the size limit"));
    }
    Ok(text)
}

/// How many media segments of the playlist exist, and whether it is finished.
pub fn playlist_progress(dir: &Path) -> (usize, bool) {
    let text = std::fs::read_to_string(dir.join("index.m3u8")).unwrap_or_default();
    count_playlist_progress(&text)
}

pub(crate) fn playlist_progress_for_web(dir: &Path) -> (usize, bool) {
    count_playlist_progress(&read_hls_manifest(dir).unwrap_or_default())
}

fn count_playlist_progress(text: &str) -> (usize, bool) {
    (
        text.lines().filter(|l| l.ends_with(".m4s")).count(),
        text.contains("#EXT-X-ENDLIST"),
    )
}

pub fn ffmpeg_args(
    inputs: &[String],
    hls_dir: &Path,
    out_mp4: &Path,
    audio_only: bool,
) -> Vec<String> {
    let mut a: Vec<String> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "warning",
        "-xerror",
        "-abort_on",
        "empty_output_stream",
        "-y",
        "-progress",
        "pipe:1",
        "-nostats",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for i in inputs {
        a.push("-i".into());
        a.push(i.clone());
    }
    let maps: Vec<String> = if audio_only {
        vec!["-map".into(), format!("{}:a:0", inputs.len() - 1)]
    } else if inputs.len() == 2 {
        vec!["-map".into(), "0:v:0".into(), "-map".into(), "1:a:0".into()]
    } else {
        vec![
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "0:a:0?".into(),
        ]
    };
    // Output 1: the HLS playlist the player follows while this runs.
    a.extend(maps.iter().cloned());
    for s in [
        "-c",
        "copy",
        "-f",
        "hls",
        "-hls_time",
        "3",
        "-hls_playlist_type",
        "event",
        "-hls_segment_type",
        "fmp4",
        "-hls_fmp4_init_filename",
        "init.mp4",
        "-hls_flags",
        "independent_segments",
    ] {
        a.push(s.into());
    }
    a.push("-hls_segment_filename".into());
    a.push(hls_dir.join("seg_%05d.m4s").display().to_string());
    a.push(hls_dir.join("index.m3u8").display().to_string());
    // Output 2: the file that stays in the cache.
    a.extend(maps);
    for s in ["-c", "copy", "-movflags", "+faststart", "-f", "mp4"] {
        a.push(s.into());
    }
    a.push(out_mp4.display().to_string());
    a
}

/// Resolved stream URLs from `yt-dlp -J`.
#[derive(Clone)]
pub struct Resolved {
    pub cookie_snapshot: Option<Arc<Vec<crate::youtube_session::YoutubeCookie>>>,
    pub is_live: bool,
    pub duration: Option<f64>,
    pub height: Option<u32>,
    pub streams: Vec<ResolvedStream>,
}

impl std::fmt::Debug for Resolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolved")
            .field(
                "cookie_count",
                &self.cookie_snapshot.as_ref().map_or(0, |c| c.len()),
            )
            .field("is_live", &self.is_live)
            .field("duration", &self.duration)
            .field("height", &self.height)
            .field("streams", &self.streams)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedStream {
    pub format_id: Option<String>,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub len: Option<u64>,
    pub protocol: Option<String>,
    pub has_video: bool,
    pub has_audio: bool,
    pub has_clen: bool,
}

pub fn parse_resolved(json: &Value) -> Result<Resolved> {
    let one = |f: &Value| -> Option<ResolvedStream> {
        let url = f["url"].as_str()?.to_string();
        let format_id = f["format_id"].as_str().map(str::to_owned);
        let headers = f["http_headers"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let has_clen = clen_from_url(&url).is_some();
        let len = f["filesize"].as_u64().or_else(|| clen_from_url(&url));
        let protocol = f["protocol"].as_str().map(str::to_owned);
        let has_video = f["vcodec"].as_str().is_some_and(|v| v != "none");
        let has_audio = f["acodec"].as_str().is_some_and(|v| v != "none");
        Some(ResolvedStream {
            format_id,
            url,
            headers,
            len,
            protocol,
            has_video,
            has_audio,
            has_clen,
        })
    };
    let formats: Vec<&Value> = match json["requested_formats"].as_array() {
        Some(a) if !a.is_empty() => a.iter().collect(),
        _ => vec![json],
    };
    let streams: Vec<ResolvedStream> = formats.into_iter().filter_map(one).collect();
    if streams.is_empty() {
        return Err(Error::other("yt-dlp returned no stream URLs"));
    }
    if streams
        .iter()
        .any(|s| !matches!(s.protocol.as_deref(), Some("http" | "https")))
    {
        return Err(Error::other("selected format is not a byte-range HTTP source; choose an HTTP(S) format instead of an HLS/DASH manifest"));
    }
    if streams
        .iter()
        .any(|s| !matches!(url_scheme(&s.url), Some("http" | "https")))
    {
        return Err(Error::other(
            "selected format protocol does not match its HTTP(S) source URL; choose another format",
        ));
    }
    if streams.iter().any(|s| manifest_path(&s.url)) {
        return Err(Error::other("selected format is a playlist/manifest, not a byte-range HTTP source; choose another format"));
    }
    Ok(Resolved {
        cookie_snapshot: None,
        is_live: json["is_live"].as_bool().unwrap_or(false),
        duration: json["duration"].as_f64(),
        height: json["height"].as_u64().map(|h| h as u32),
        streams,
    })
}

fn url_scheme(url: &str) -> Option<&str> {
    url.split_once("://").map(|(scheme, _)| scheme)
}

/// Match the URL path only: signed query tokens may contain arbitrary suffixes.
fn manifest_path(url: &str) -> bool {
    let authority_and_path = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let path = authority_and_path
        .find('/')
        .map(|i| &authority_and_path[i..])
        .unwrap_or("");
    let path = path.split(['?', '#']).next().unwrap_or("");
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".m3u8") || lower.ends_with(".mpd")
}

fn clen_from_url(url: &str) -> Option<u64> {
    let q = url.split_once('?')?.1;
    crate::extract::parse_query(q)
        .into_iter()
        .find(|(k, _)| k == "clen")
        .and_then(|(_, v)| v.parse().ok())
}

#[allow(dead_code)] // wired in a follow-up PR
fn upstream_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .build()
}

#[allow(dead_code)]
fn no_redirect_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .redirects(0)
        .build()
}

#[allow(dead_code)]
fn get_following_redirects(
    url: &str,
    headers: &[(String, String)],
    range: &str,
    max_hops: usize,
    cookie_for: Option<&dyn Fn(&str) -> Option<String>>,
) -> std::result::Result<(ureq::Response, String), ureq::Error> {
    fetch_range(
        url,
        headers,
        range,
        max_hops,
        cookie_for,
        false,
        Duration::from_secs(30),
    )
}

fn fetch_range(
    url: &str,
    headers: &[(String, String)],
    range: &str,
    max_hops: usize,
    cookie_for: Option<&dyn Fn(&str) -> Option<String>>,
    streaming: bool,
    budget: Duration,
) -> std::result::Result<(ureq::Response, String), ureq::Error> {
    let deadline = Instant::now() + budget;
    let mut cur = url.to_owned();
    let mut credentials_allowed = true;
    let mut visited = std::collections::HashSet::new();
    for hop in 0..=max_hops {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(redirect_error("redirect request deadline exhausted"));
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(remaining.min(Duration::from_secs(15)))
            .timeout_read(remaining.min(Duration::from_secs(30)))
            .timeout_write(remaining.min(Duration::from_secs(30)))
            .redirects(0)
            .build();
        let parsed =
            url::Url::parse(&cur).map_err(|_| redirect_error("unsupported redirect URL"))?;
        let normalized = parsed.to_string();
        if !visited.insert(normalized) {
            return Err(redirect_error("redirect loop"));
        }
        let filtered: Vec<(String, String)> = headers
            .iter()
            .filter(|(k, _)| {
                !((k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("content-length"))
                    || (!credentials_allowed
                        && (k.eq_ignore_ascii_case("authorization")
                            || k.eq_ignore_ascii_case("proxy-authorization")
                            || k.eq_ignore_ascii_case("cookie")
                            || k.eq_ignore_ascii_case("cookie2"))))
            })
            .cloned()
            .collect();
        let mut filtered = filtered;
        if let Some(cookie) = cookie_for.and_then(|provider| provider(&cur)) {
            filtered.retain(|(key, _)| !key.eq_ignore_ascii_case("cookie"));
            filtered.push(("Cookie".into(), cookie));
        }
        // ureq's request deadline includes the response body and time spent
        // blocked writing to FFmpeg. Use idle timeouts for streaming bodies.
        let request = agent.get(&cur);
        let request = if streaming {
            request
        } else {
            request.timeout(remaining)
        };
        let result = with_headers(request, &filtered).set("Range", range).call();
        let response = match result {
            Ok(response) => response,
            Err(ureq::Error::Status(code, response))
                if matches!(code, 301 | 302 | 303 | 307 | 308) =>
            {
                response
            }
            Err(error) => return Err(error),
        };
        let code = response.status();
        if !matches!(code, 301 | 302 | 303 | 307 | 308) {
            return Ok((response, cur));
        }
        let location = match response.header("Location") {
            Some(value) => value,
            None => return Err(redirect_error("redirect response missing Location")),
        };
        let next = resolve_redirect(&cur, location)
            .ok_or_else(|| redirect_error("unsupported redirect URL"))?;
        if visited.contains(
            &url::Url::parse(&next)
                .map_err(|_| redirect_error("unsupported redirect URL"))?
                .to_string(),
        ) {
            return Err(redirect_error("redirect loop"));
        }
        let next_parsed =
            url::Url::parse(&next).map_err(|_| redirect_error("unsupported redirect URL"))?;
        if parsed.scheme() != next_parsed.scheme()
            || parsed.host_str().map(str::to_ascii_lowercase)
                != next_parsed.host_str().map(str::to_ascii_lowercase)
            || parsed.port_or_known_default() != next_parsed.port_or_known_default()
        {
            credentials_allowed = false;
        }
        if hop == max_hops {
            break;
        }
        cur = next;
    }
    Err(redirect_error("maximum redirect hops exceeded"))
}

#[allow(dead_code)]
fn redirect_error(message: &str) -> ureq::Error {
    ureq::Error::from(std::io::Error::new(std::io::ErrorKind::Other, message))
}

#[allow(dead_code)]
fn resolve_redirect(base: &str, location: &str) -> Option<String> {
    let base = url::Url::parse(base).ok()?;
    let resolved = base.join(location).ok()?;
    if !matches!(resolved.scheme(), "http" | "https")
        || (base.scheme() == "https" && resolved.scheme() == "http")
    {
        return None;
    }
    Some(resolved.to_string())
}

fn with_headers(mut req: ureq::Request, headers: &[(String, String)]) -> ureq::Request {
    for (k, v) in headers {
        let lk = k.to_ascii_lowercase();
        if lk == "range" || lk == "host" || lk == "accept-encoding" {
            continue;
        }
        req = req.set(k, v);
    }
    req
}

// FFmpeg opens the inputs sequentially. Start the audio and video requests
// together and pass each live response to its first reader, without buffering
// a second copy of the media. A seek or a second reader uses the normal path.
#[derive(Clone)]
pub struct InitialRange(Arc<Mutex<Option<std::sync::mpsc::Receiver<ureq::Response>>>>);

impl InitialRange {
    fn open(source: &ResolvedStream, len: u64) -> Option<Self> {
        let (send, receive) = std::sync::mpsc::channel();
        let url = source.url.clone();
        let headers = source.headers.clone();
        let end = len.min(CHUNK).checked_sub(1)?;
        std::thread::Builder::new()
            .name("muninn-media-open".into())
            .spawn(move || {
                if let Ok((resp, _)) = fetch_range(
                    &url,
                    &headers,
                    &format!("bytes=0-{end}"),
                    5,
                    None,
                    true,
                    Duration::from_secs(30),
                ) {
                    let _ = send.send(resp);
                }
            })
            .ok()?;
        Some(Self(Arc::new(Mutex::new(Some(receive)))))
    }

    fn from_response(resp: ureq::Response) -> Self {
        let (send, receive) = std::sync::mpsc::channel();
        let _ = send.send(resp);
        Self(Arc::new(Mutex::new(Some(receive))))
    }

    fn take(&self) -> Option<ureq::Response> {
        let receiver = self.0.lock().ok()?.take()?;
        receiver.recv().ok()
    }
}

/// A length-probe failure and whether trying the same URL again can help.
#[derive(Debug, Clone)]
pub struct ProbeError {
    pub message: String,
    pub transient: bool,
    pub status: Option<u16>,
    pub sent_jar_cookie: bool,
}

/// Learns the exact length with a one-byte range request.
pub fn probe_len_detail(
    url: &str,
    headers: &[(String, String)],
) -> std::result::Result<u64, ProbeError> {
    probe_len_detail_with_cookies(url, headers, None, system_now_seconds())
}

pub fn probe_len_detail_with_cookies(
    url: &str,
    headers: &[(String, String)],
    cookies: Option<&[crate::youtube_session::YoutubeCookie]>,
    now_seconds: i64,
) -> std::result::Result<u64, ProbeError> {
    probe_range(url, headers, cookies, now_seconds, false).map(|(len, _)| len)
}

fn probe_range(
    url: &str,
    headers: &[(String, String)],
    cookies: Option<&[crate::youtube_session::YoutubeCookie]>,
    now_seconds: i64,
    keep_body: bool,
) -> std::result::Result<(u64, Option<InitialRange>), ProbeError> {
    let sent_jar_cookie = std::cell::Cell::new(false);
    let provider = |hop: &str| {
        let header = cookies.and_then(|cookies| {
            crate::youtube_session::cookie_header_for(cookies, hop, now_seconds)
        });
        if header.is_some() {
            sent_jar_cookie.set(true);
        }
        header
    };
    let resp = if keep_body {
        fetch_range(
            url,
            headers,
            &format!("bytes=0-{}", CHUNK - 1),
            5,
            Some(&provider),
            true,
            Duration::from_secs(30),
        )
    } else {
        get_following_redirects(url, headers, "bytes=0-0", 5, Some(&provider))
    }
    .map(|(response, _)| response)
    .map_err(|e| {
        let transient = match &e {
            ureq::Error::Status(code, _) => *code >= 500 || matches!(*code, 408 | 425 | 429),
            ureq::Error::Transport(t) => !matches!(
                t.kind(),
                ureq::ErrorKind::InvalidUrl | ureq::ErrorKind::UnknownScheme
            ),
        };
        let status = match &e {
            ureq::Error::Status(code, _) => Some(*code),
            ureq::Error::Transport(_) => None,
        };
        let redirect_note = match &e {
            ureq::Error::Status(_, response) if response.get_url() != url => {
                format!(" (redirected from {})", url)
            }
            _ => String::new(),
        };
        ProbeError {
            message: format!("probing stream length: {e}{redirect_note}"),
            transient,
            status,
            sent_jar_cookie: sent_jar_cookie.get(),
        }
    })?;
    let len = resp
        .header("content-range")
        .and_then(|v| v.rsplit('/').next())
        .and_then(|t| t.trim().parse().ok())
        .ok_or_else(|| ProbeError {
            message: "the stream did not report its length".into(),
            transient: false,
            status: None,
            sent_jar_cookie: sent_jar_cookie.get(),
        })?;
    Ok((len, keep_body.then(|| InitialRange::from_response(resp))))
}

fn system_now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn is_stale_probe_url(error: &ProbeError) -> bool {
    error.status == Some(403)
}

pub fn probe_len(url: &str, headers: &[(String, String)]) -> Result<u64> {
    probe_len_detail(url, headers).map_err(|e| Error::other(e.message))
}

/// Streams `[start, end]` of `source` into `send`, one chunk-sized request at a time.
/// Returns Err when the consumer went away or the upstream kept failing.
pub fn pump_range(
    source: &Source,
    start: u64,
    end: u64,
    send: &mut dyn FnMut(Vec<u8>) -> bool,
) -> std::result::Result<(), String> {
    let mut pos = start;
    let mut failures = 0;
    let now_seconds = system_now_seconds();
    let cookie_provider = |hop: &str| {
        source.cookies.as_deref().and_then(|cookies| {
            crate::youtube_session::cookie_header_for(cookies, hop, now_seconds)
        })
    };
    while pos <= end {
        let chunk_end = pos.saturating_add(CHUNK - 1).min(end);
        let range = format!("bytes={pos}-{chunk_end}");
        let initial = if pos == 0 && chunk_end + 1 == source.len.min(CHUNK) {
            source.initial.as_ref().and_then(InitialRange::take)
        } else {
            None
        };
        let resp = match initial.map(Ok).unwrap_or_else(|| {
            fetch_range(
                &source.url,
                &source.headers,
                &range,
                5,
                Some(&cookie_provider),
                true,
                Duration::from_secs(30),
            )
            .map(|(response, _)| response)
        }) {
            Ok(r) => r,
            Err(e) => {
                failures += 1;
                if failures > 3 {
                    return Err(format!("upstream: {e}"));
                }
                std::thread::sleep(Duration::from_millis(400 * failures));
                continue;
            }
        };
        // Never splice a restarted resource into the middle of a track.
        let valid_range = resp.header("Content-Range").is_some_and(|value| {
            let Some((span, total)) = value.strip_prefix("bytes ").and_then(|v| v.split_once('/'))
            else {
                return false;
            };
            let Some((first, last)) = span.split_once('-') else {
                return false;
            };
            first.parse::<u64>() == Ok(pos)
                && last
                    .parse::<u64>()
                    .is_ok_and(|n| n >= pos && n <= chunk_end)
                && total.parse::<u64>() == Ok(source.len)
        });
        if !matches!((resp.status(), pos), (200, 0)) && !(resp.status() == 206 && valid_range) {
            return Err("upstream returned a mismatched media range".into());
        }
        let mut reader = resp.into_reader().take(chunk_end - pos + 1);
        let mut buf = vec![0u8; 64 * 1024];
        let before = pos;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    // Retry consecutive stalls, not every hiccup since playback began.
                    failures = 0;
                    if let Some(flag) = &source.first_byte {
                        flag.store(true, Ordering::SeqCst);
                    }
                    pos += n as u64;
                    if !send(buf[..n].to_vec()) {
                        return Err("consumer closed".into());
                    }
                    if pos > chunk_end {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if pos == before {
            failures += 1;
            if failures > 3 {
                return Err("upstream returned no data".into());
            }
            std::thread::sleep(Duration::from_millis(400 * failures));
        }
    }
    Ok(())
}

impl Core {
    pub fn source(&self, key: &str) -> Option<Source> {
        self.streams
            .sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    pub fn stream_job(&self, video_id: &str) -> Option<Arc<StreamJob>> {
        self.streams
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(video_id)
            .cloned()
    }

    /// Wake all viewers on first playable media or a terminal transition.
    /// Create the listener before checking state so publication cannot race us.
    pub async fn wait_for_stream_start(&self, video_id: &str) {
        let until = tokio::time::Instant::now() + Duration::from_millis(1250);
        loop {
            let changed = self.streams.startup_changed.notified();
            let Some(job) = self.stream_job(video_id) else {
                return;
            };
            {
                let state = job.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.first_segment_ms.is_some()
                    || !matches!(state.phase.as_str(), "resolving" | "starting" | "caching")
                {
                    return;
                }
            }
            if tokio::time::timeout_at(until, changed).await.is_err() {
                return;
            }
        }
    }

    fn publish_first_segment(&self, job: &StreamJob) {
        let mut state = job.state.lock().unwrap_or_else(|e| e.into_inner());
        state.first_segment_ms.get_or_insert_with(|| self.now());
        drop(state);
        self.streams.startup_changed.notify_waiters();
    }

    fn tuning(&self) -> StreamTuning {
        *self
            .streams
            .tuning
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Helper output made safe for logs, entries and the player: no URLs, hosts, IDs, paths or tokens.
    pub(crate) fn redact_stream_text(&self, text: &str, video_id: &str) -> String {
        redact_error(
            text,
            video_id,
            &[self.token()],
            &std::env::var("HOME").unwrap_or_default(),
            ERROR_TEXT_MAX,
        )
    }

    /// A lifecycle event carrying the job's identity, attempt and elapsed time.
    fn stream_event(&self, level: &str, event: &str, job: &StreamJob, extra: Value) {
        let (entry, attempt, started, phase) = {
            let s = job.state.lock().unwrap_or_else(|e| e.into_inner());
            (s.entry_id.clone(), s.attempt, s.started_ms, s.phase.clone())
        };
        let mut data = json!({"video_id":job.video_id,"entry_id":entry,"attempt":attempt,"elapsed_ms":(self.now() - started).max(0),"phase":phase});
        if let (Some(map), Value::Object(more)) = (data.as_object_mut(), extra) {
            map.extend(more);
        }
        self.log_event(level, event, data);
    }

    fn is_current_job(&self, job: &StreamJob) -> bool {
        self.streams
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&job.video_id)
            .is_some_and(|j| std::ptr::eq(&**j, job))
    }

    /// Asks a running entry to stop and records why, so the log can tell a deliberate stop from a failure.
    pub(crate) fn cancel_with_cause(&self, entry: &str, cause: &'static str) {
        // Only a running entry can be stopped; a cause for anything else would never be cleared.
        if let Some(job) = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(entry)
        {
            self.streams
                .cancel_causes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(entry.to_string(), cause);
            job.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Decides what a (re-)open of a video does with the job it already has.
    fn admit_existing(&self, video_id: &str, audio_only: bool) -> Admit {
        let Some(job) = self.stream_job(video_id) else {
            return Admit::Fresh;
        };
        let (phase, entry, job_audio) = {
            let s = job.state.lock().unwrap_or_else(|e| e.into_inner());
            (s.phase.clone(), s.entry_id.clone(), s.audio_only)
        };
        let running = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&entry)
            .cloned();
        match phase.as_str() {
            // A finished job's thread may still be unwinding: its entry and HLS directory are not free yet.
            "failed" | "canceled" => {
                if running.is_some() {
                    Admit::Stopping
                } else {
                    Admit::Fresh
                }
            }
            "done" => Admit::Join(job),
            _ => {
                if running
                    .as_ref()
                    .is_some_and(|r| r.cancel.load(Ordering::SeqCst))
                {
                    Admit::Stopping
                } else if job_audio != audio_only {
                    self.cancel_with_cause(&entry, "source_switch");
                    Admit::Stopping
                } else {
                    Admit::Join(job)
                }
            }
        }
    }

    /// Starts (or joins) the play-while-caching pipeline for a video. At most one job per video exists:
    /// a re-open joins the active one and waits for one that is being stopped.
    pub fn start_stream(
        self: &Arc<Self>,
        video_id: &str,
        audio_only: bool,
    ) -> Result<Arc<StreamJob>> {
        self.start_stream_inner(video_id, audio_only, false)
            .map_err(|(err, _)| err)
    }

    /// Records web refusal while still holding the admission gate. A later
    /// start cannot race ahead and then inherit the earlier refusal.
    pub(crate) fn start_stream_for_web(
        self: &Arc<Self>,
        video_id: &str,
        audio_only: bool,
    ) -> Option<FailureReason> {
        self.start_stream_inner(video_id, audio_only, true)
            .err()
            .and_then(|(_, reason)| reason)
    }

    fn start_stream_inner(
        self: &Arc<Self>,
        video_id: &str,
        audio_only: bool,
        web: bool,
    ) -> std::result::Result<Arc<StreamJob>, (Error, Option<FailureReason>)> {
        if !web {
            self.require_online().map_err(|err| (err, None))?;
        }
        if !valid_video_id(video_id) {
            return Err((Error::bad("invalid video_id"), None));
        }
        let deadline = Instant::now() + self.tuning().stop_wait;
        let result = loop {
            let guard = self
                .streams
                .start_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if web {
                if let Err(err) = self.require_online() {
                    break (Err(err), guard);
                }
            }
            match self.admit_existing(video_id, audio_only) {
                Admit::Join(job) => {
                    if web {
                        self.clear_web_start_error(video_id);
                    }
                    self.stream_event("info", "stream.joined", &job, json!({"explicit":true}));
                    break (Ok(job), guard);
                }
                Admit::Fresh => break (self.start_fresh(video_id, audio_only, true, web), guard),
                Admit::Stopping => {
                    if Instant::now() >= deadline {
                        break (
                            Err(Error::other(
                                "the previous attempt is still stopping; try again in a moment",
                            )),
                            guard,
                        );
                    }
                    drop(guard);
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        };
        let (result, _guard) = result;
        if !web {
            return result.map_err(|err| (err, None));
        }
        result.map_err(|err| {
            let error = self.log_start_error(video_id, &err);
            let reason = error.reason;
            // A stopping job may not have published its terminal phase yet.
            // Bind the refusal now; polling only uses it after that transition.
            let after_job = self
                .stream_job(video_id)
                .map(|job| job.state.lock().unwrap_or_else(|e| e.into_inner()).job_id);
            let mut errors = self
                .streams
                .web_errors
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if errors.len() >= MAX_START_ERRORS && !errors.contains_key(video_id) {
                if let Some(evict) = errors.keys().next().cloned() {
                    errors.remove(&evict);
                }
            }
            errors.insert(video_id.to_owned(), WebStartError { error, after_job });
            (err, Some(reason))
        })
    }

    /// Admit a durable background intent without borrowing foreground priority.
    /// Capacity is checked under the same lock used by foreground admission.
    /// Busy/offline/missing-tool work stays queued for a later scheduler pass.
    pub(crate) fn start_background_stream(self: &Arc<Self>, queued: &EntryRow) -> Result<()> {
        let _guard = self
            .streams
            .start_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.is_offline() {
            return Ok(());
        }
        let Some(entry) = self.video.get_entry(&queued.id)? else {
            return Ok(());
        };
        if entry.status != crate::videodb::STATUS_QUEUED || entry.origin != "background-tab" {
            return Ok(());
        }
        if self.best_complete_entry(&entry.video_id).is_some() {
            // A foreground acquisition satisfied this intent; do not download
            // a second copy. Keep the row visible as canceled, not deleted.
            self.video
                .set_status(&entry.id, STATUS_CANCELED, None, self.now())?;
            return Ok(());
        }
        if self.stream_job(&entry.video_id).is_some_and(|job| {
            let state = job.state.lock().unwrap_or_else(|e| e.into_inner());
            !matches!(state.phase.as_str(), "failed" | "canceled")
                || self.is_running(&state.entry_id)
        }) || self
            .video
            .entries_for_video(&entry.video_id)?
            .iter()
            .any(|e| self.is_running(&e.id))
        {
            return Ok(());
        }
        let active = self
            .streams
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|job| {
                matches!(
                    job.state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .phase
                        .as_str(),
                    "resolving" | "starting" | "caching"
                )
            })
            .count();
        let tools = self.tools();
        if self.running_count() >= self.video.settings().download_concurrency as usize
            || active >= MAX_STREAMS
            || !tools.ytdlp.installed
            || tools.ffmpeg.path.is_none()
        {
            return Ok(());
        }
        self.start_fresh(&entry.video_id, entry.variant == "audio", false, false)?;
        Ok(())
    }

    /// Explicit playback outranks speculative background downloads: when the concurrency budget is
    /// spent, stop the newest speculative ones (they are queued again and resume later).
    fn preempt_speculative(&self, unregistered: usize) -> usize {
        let concurrency = self.video.settings().download_concurrency as usize;
        let running: Vec<(String, Arc<RunningJob>)> = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let over = (running.len() + unregistered).saturating_sub(concurrency);
        if over == 0 {
            return 0;
        }
        let stream_entries: Vec<String> = self
            .streams
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|j| {
                j.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry_id
                    .clone()
            })
            .collect();
        let mut candidates: Vec<(i64, String)> = running
            .into_iter()
            .filter(|(id, r)| {
                !stream_entries.contains(id)
                    && !r.cancel.load(Ordering::SeqCst)
                    && self.video.get_entry(id).ok().flatten().is_some_and(|e| {
                        matches!(
                            e.origin.as_str(),
                            "rule" | "prefetch" | "subscription" | "capture"
                        )
                    })
            })
            .map(|(id, r)| (r.started_at, id))
            .collect();
        candidates.sort_by_key(|(started, _)| std::cmp::Reverse(*started));
        let mut stopped = 0;
        for (_, id) in candidates.into_iter().take(over) {
            self.cancel_with_cause(&id, "preempted");
            self.log_event(
                "info",
                "download.preempted",
                json!({"entry_id":id,"reason":"explicit_playback"}),
            );
            stopped += 1;
        }
        stopped
    }

    fn start_fresh(
        self: &Arc<Self>,
        video_id: &str,
        audio_only: bool,
        allow_preemption: bool,
        web: bool,
    ) -> Result<Arc<StreamJob>> {
        let active = self
            .streams
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|j| {
                matches!(
                    j.state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .phase
                        .as_str(),
                    "resolving" | "starting" | "caching"
                )
            })
            .count();
        if active >= MAX_STREAMS {
            return Err(Error::other(format!("Muninn is already caching {active} videos for playback; wait for one to finish (or cancel one in the Library)")));
        }
        let tools = self.tools();
        if !tools.ytdlp.installed {
            return Err(Error::other(
                "yt-dlp is not ready yet; Muninn is setting it up, try again in a moment",
            ));
        }
        let Some(ffmpeg) = tools.ffmpeg.path.clone() else {
            return Err(Error::other("ffmpeg is missing from this build, so Muninn cannot play and cache at the same time"));
        };
        let settings = self.video.settings();
        // A queued background tab already owns a quality choice. Foreground
        // selection adopts that same intent rather than leaving a second row
        // behind when the global preference changed while it was queued.
        let queued = self
            .video
            .entries_for_video(video_id)?
            .into_iter()
            .find(|entry| {
                entry.origin == "background-tab"
                    && entry.status == crate::videodb::STATUS_QUEUED
                    && (entry.variant == "audio") == audio_only
            });
        let quality = queued
            .as_ref()
            .and_then(|entry| Quality::parse(&entry.variant))
            .unwrap_or_else(|| {
                if audio_only {
                    Quality::Audio
                } else {
                    variant_for_height(settings.watch_height)
                }
            });
        let watch_height = if queued.is_some() {
            quality.height()
        } else {
            settings.watch_height
        };
        let variant = quality.as_str().to_string();
        let id = entry_id(video_id, &variant);
        let old = self.video.get_entry(&id)?;
        if old.as_ref().is_some_and(|o| {
            o.is_complete()
                && o.file_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).exists())
        }) {
            // A finished copy exists: never replace it with a new download.
            return Err(Error::Conflict("this video is already cached".into()));
        }
        let facts = self.facts_for(video_id);
        let hls_dir = hls_dir_for(&self.paths.cache_dir, video_id, &variant);
        let job = Arc::new(StreamJob {
            video_id: video_id.to_string(),
            hls_dir: hls_dir.clone(),
            state: Mutex::new(StreamState {
                job_id: NEXT_STREAM_JOB.fetch_add(1, Ordering::Relaxed),
                phase: "resolving".into(),
                started_ms: self.now(),
                variant: variant.clone(),
                entry_id: id.clone(),
                audio_only,
                attempt: 1,
                ..StreamState::default()
            }),
        });
        // A web refusal must not register a failed pipeline, touch the previous
        // entry, or preempt downloads. Native callers retain the legacy job
        // shape and lifecycle, including the registered failed disk job.
        let estimate = crate::jobs::estimate_bytes(&variant, facts.duration_seconds, None);
        if let Ok(short) = self.enforce_caps(estimate) {
            if short > 0 {
                let message = self.disk_short_message(short);
                if web {
                    return Err(Error::other(message));
                }
                self.streams
                    .jobs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(video_id.to_string(), job.clone());
                self.clear_web_start_error(video_id);
                self.stream_event("info", "stream.start", &job, json!({"origin":"explicit","variant":variant,"audio_only":audio_only,"active_streams":active,"queue_position":active,"running_jobs":self.running_count(),"concurrency":settings.download_concurrency,"preempted_background":0}));
                self.fail_stream(&job, &Failure::new(FailureReason::DiskSpace, message));
                return Ok(job);
            }
        }
        let preempted = if allow_preemption && !web {
            self.preempt_speculative(1)
        } else {
            0
        };
        let _ = std::fs::remove_dir_all(&hls_dir);
        std::fs::create_dir_all(&hls_dir)?;
        let publish = |running_jobs: usize, preempted: usize| {
            self.streams
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(video_id.to_string(), job.clone());
            self.clear_web_start_error(video_id);
            self.stream_event("info", "stream.start", &job, json!({"origin":"explicit","variant":variant,"audio_only":audio_only,"active_streams":active,"queue_position":active,"running_jobs":running_jobs,"concurrency":settings.download_concurrency,"preempted_background":preempted}));
        };
        if !web {
            publish(self.running_count(), preempted);
        }
        // Make the entry visible right away (status downloading) so the UI, the disk caps and the rules see it.
        let decision = retention_for_request(&self.video.rules(), &facts);
        let origin = if old
            .as_ref()
            .is_some_and(|entry| entry.origin == "background-tab")
        {
            "background-tab"
        } else {
            "play"
        };
        let mut row = EntryRow::new(video_id, &variant, &variant, origin, self.now());
        row.title = facts.title.clone();
        row.channel = facts.channel.clone();
        row.duration_seconds = facts.duration_seconds;
        row.retention_days = Some(decision.retention_days);
        row.rule = decision.rule.clone();
        row.expires_at = self.retention_expiry(self.now(), decision.retention_days);
        row.status = STATUS_DOWNLOADING.into();
        let claim = if web {
            #[cfg(test)]
            if let Some(before_claim) = self.streams.before_web_claim.lock().unwrap().take() {
                before_claim();
            }
            // Hold the scheduler's ownership lock from the check through commit and registration.
            let claim = self.running.lock().unwrap_or_else(|e| e.into_inner());
            if claim.contains_key(&id) {
                return Err(Error::Conflict(
                    "Muninn is already caching this download; try again in a moment".into(),
                ));
            }
            self.video.insert_or_replace_entry(&row, old.as_ref())?;
            Some(claim)
        } else {
            if let Some(old) = old {
                // A failed or canceled earlier try (or an index row whose file is gone): start over on the
                // same row, keeping what the user decided about it.
                row.protected = old.protected;
                self.video.delete_entry(&old.id)?;
            }
            self.video.insert_entry(&row)?;
            None
        };
        let running = Arc::new(RunningJob {
            cancel: false.into(),
            started_at: self.now(),
        });
        let mut claim =
            claim.unwrap_or_else(|| self.running.lock().unwrap_or_else(|e| e.into_inner()));
        let running_jobs = claim.len();
        claim.insert(id.clone(), running.clone());
        drop(claim);
        if web {
            // The directory is ready and the row is committed. This job is already counted.
            let preempted = if allow_preemption {
                self.preempt_speculative(0)
            } else {
                0
            };
            publish(running_jobs, preempted);
        }
        self.stream_event(
            "info",
            "stream.admitted",
            &job,
            json!({"origin":"explicit","queue_position":0}),
        );
        if self.is_offline() {
            self.offline_paused
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone());
            running.cancel.store(true, Ordering::SeqCst);
        }
        let core = self.clone();
        let job2 = job.clone();
        let running2 = running.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("muninn-stream-{video_id}"))
            .spawn(move || {
                core.run_stream(&job2, &running2, &ffmpeg, watch_height, audio_only);
                let entry = job2
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry_id
                    .clone();
                {
                    // A newer job may already own this entry id; only remove our own registration.
                    let mut map = core.running.lock().unwrap_or_else(|e| e.into_inner());
                    if map.get(&entry).is_some_and(|r| Arc::ptr_eq(r, &running2)) {
                        map.remove(&entry);
                        // Cleared after the registration is gone, so a late cancel cannot leave a stale cause.
                        core.streams
                            .cancel_causes
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&entry);
                    }
                }
                core.wake_scheduler();
            });
        if spawned.is_err() {
            self.running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            self.fail_stream(
                &job,
                &Failure::new(
                    FailureReason::HelperExit,
                    "could not start the stream thread",
                ),
            );
        }
        Ok(job)
    }

    fn set_phase(&self, job: &StreamJob, phase: &str) {
        job.state.lock().unwrap_or_else(|e| e.into_inner()).phase = phase.into();
    }

    /// Records a failed start: one `stream.failed` event with a reason category, the entry marked
    /// failed (only if this job still owns it) and the state the player shows. Only this entry's
    /// partial output is touched, never another copy of the video.
    fn fail_stream(&self, job: &StreamJob, failure: &Failure) {
        let message = self.redact_stream_text(&failure.message, &job.video_id);
        let reason = failure.reason;
        let entry = job
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry_id
            .clone();
        self.stream_event(
            if reason.expected() { "warn" } else { "error" },
            "stream.failed",
            job,
            json!({"origin":"explicit","reason":reason.as_str(),"retryable":reason.retryable(),"exit_code":failure.exit_code,"exit_signal":failure.signal,"after_first_bytes":failure.after_first_bytes,"error":message}),
        );
        if self.is_current_job(job) {
            let _ = self
                .video
                .set_status(&entry, STATUS_FAILED, Some(&message), self.now());
            let _ = self.video.set_progress(&entry, 0, None, 0.0, None);
        }
        let mut s = job.state.lock().unwrap_or_else(|e| e.into_inner());
        s.error = Some(message);
        s.reason = Some(reason.as_str().into());
        s.retryable = reason.retryable();
        s.phase = "failed".into();
        drop(s);
        self.streams.startup_changed.notify_waiters();
    }

    /// A deliberate stop (another source, preemption, shutdown, the user): not a failure.
    fn finish_canceled(&self, job: &StreamJob) {
        let entry = job
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry_id
            .clone();
        let cause = if self.shutdown.load(Ordering::SeqCst) {
            "shutdown"
        } else if let Some(c) = self
            .streams
            .cancel_causes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&entry)
            .copied()
        {
            c
        } else if self
            .offline_paused
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&entry)
        {
            "offline"
        } else {
            "user"
        };
        self.stream_event(
            "info",
            "stream.cancelled",
            job,
            json!({"origin":"explicit","cause":cause}),
        );
        if self.is_current_job(job) {
            let _ = self
                .video
                .set_status(&entry, STATUS_CANCELED, None, self.now());
            let _ = self.video.set_progress(&entry, 0, None, 0.0, None);
        }
        let mut s = job.state.lock().unwrap_or_else(|e| e.into_inner());
        s.reason = Some(FailureReason::Cancelled.as_str().into());
        s.retryable = true;
        s.phase = "canceled".into();
        drop(s);
        self.streams.startup_changed.notify_waiters();
    }

    fn resolve_streams(
        &self,
        login: Option<&crate::ytdlp::MediaSession>,
        job: &StreamJob,
        selector: &str,
        cancel: &AtomicBool,
        tuning: &StreamTuning,
    ) -> std::result::Result<Resolved, Failure> {
        let video_id = job.video_id.as_str();
        if self.is_offline() {
            return Err(Failure::new(FailureReason::Offline, "Offline mode is on"));
        }
        let tools = self.tools();
        let bin =
            tools.ytdlp.path.clone().ok_or_else(|| {
                Failure::new(FailureReason::ToolsPending, "yt-dlp is not installed")
            })?;
        let mut args: Vec<String> = [
            "--ignore-config",
            "--no-playlist",
            "--no-warnings",
            "-f",
            selector,
            "-J",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let cookies = if video_id.starts_with("tt_") {
            self.tiktok_cookie_file().map_err(|_| {
                Failure::new(
                    FailureReason::HelperExit,
                    "Could not prepare the provider session",
                )
            })?
        } else {
            None
        };
        let request_context = self.video.settings().ytdlp_request_context
            || std::env::var("MUNINN_YTDLP_REQUEST_CONTEXT").as_deref() == Ok("1");
        args.extend(crate::ytdlp::request_context_args_if(
            request_context,
            crate::ytdlp::REQUEST_CONTEXT_USER_AGENT,
            "web",
        ));
        // parse_resolved only accepts byte-range HTTP media. Avoid fetching
        // unused playlist variants on the normal anonymous YouTube path.
        if !request_context && login.is_none() && !video_id.starts_with("tt_") {
            args.extend(["--extractor-args".into(), "youtube:skip=hls,dash".into()]);
        }
        if let Some(jar) = &cookies {
            args.extend(jar.args());
        } else if let Some(session) = login {
            args.extend(session.args());
        }
        if let Some(dir) = tools.ffmpeg_dir() {
            args.push("--ffmpeg-location".into());
            args.push(dir.display().to_string());
        }
        if let (Some(name), Some(path)) =
            (tools.js_runtime.name.clone(), tools.js_runtime.path.clone())
        {
            args.push("--js-runtimes".into());
            args.push(format!("{name}:{path}"));
        }
        args.push("--".into());
        args.push(crate::util::source_video_url(video_id).expect("validated stream ID"));
        let mut child = Command::new(&bin)
            .args(&args)
            .env("PATH", search_path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                Failure::new(
                    FailureReason::HelperExit,
                    format!("could not start yt-dlp: {e}"),
                )
            })?;
        self.stream_event("info", "helper.launched", job, json!({"helper":"yt-dlp"}));
        let mut out = child
            .stdout
            .take()
            .ok_or_else(|| Failure::new(FailureReason::HelperExit, "no stdout"))?;
        let mut err = child
            .stderr
            .take()
            .ok_or_else(|| Failure::new(FailureReason::HelperExit, "no stderr"))?;
        let t_out = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = out.by_ref().take(32 * 1024 * 1024).read_to_end(&mut s);
            s
        });
        let t_err = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.by_ref().take(1024 * 1024).read_to_string(&mut s);
            s
        });
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Failure::new(FailureReason::HelperExit, e.to_string()));
                }
            }
            if cancel.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::cancelled());
            }
            if started.elapsed() > tuning.resolve_timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::new(
                    FailureReason::ResolveTimeout,
                    "yt-dlp took too long to resolve the video",
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let stdout = t_out.join().unwrap_or_default();
        let stderr = t_err.join().unwrap_or_default();
        if !status.success() {
            let line = stderr
                .lines()
                .rev()
                .find(|l| l.contains("ERROR"))
                .or_else(|| stderr.lines().last())
                .unwrap_or("yt-dlp failed")
                .trim()
                .to_string();
            return Err(Failure::from_text(line, FailureReason::HelperExit).with_status(&status));
        }
        let json: Value = serde_json::from_slice(&stdout).map_err(|_| {
            Failure::new(
                FailureReason::HelperExit,
                "yt-dlp returned unreadable output",
            )
        })?;
        let resolved = parse_resolved(&json).map_err(|e| {
            let message = e.to_string();
            if message.contains("selected format") {
                Failure::new(FailureReason::FormatUnavailable, message)
            } else {
                Failure::from_text(message, FailureReason::Unknown)
            }
        })?;
        Ok(resolved)
    }

    /// Resolves with one re-resolve for failures that can be transient (network trouble or an
    /// unrecognised error; the first call also warms the JS runtime). Unavailable, restricted,
    /// live and format errors are final and are not repeated.
    fn resolve_with_retry(
        &self,
        job: &StreamJob,
        selector: &str,
        cancel: &AtomicBool,
        tuning: &StreamTuning,
    ) -> std::result::Result<Resolved, Failure> {
        let (attempt, audio_only) = {
            let state = job.state.lock().unwrap_or_else(|e| e.into_inner());
            (state.attempt, state.audio_only)
        };
        let anonymous = attempt == 1
            && !job.video_id.starts_with("tt_")
            && !self.is_offline()
            && !self.video.settings().ytdlp_request_context
            && std::env::var("MUNINN_YTDLP_REQUEST_CONTEXT").as_deref() != Ok("1");
        let started = Instant::now();
        let reply = anonymous
            .then(|| {
                self.streams.resolver.resolve(
                    &self.tools(),
                    selector,
                    &job.video_id,
                    cancel,
                    tuning.resolve_timeout,
                )
            })
            .flatten();
        if cancel.load(Ordering::SeqCst) {
            return Err(Failure::cancelled());
        }
        let first = if let Some(json) = reply {
            self.stream_event(
                "info",
                "source.resolver",
                job,
                json!({"elapsed_ms":started.elapsed().as_millis() as u64}),
            );
            // One client's limited format set or login prompt need not apply to
            // the video. Confirm failures anonymously before any account retry.
            match parse_resolved(&json) {
                Ok(resolved)
                    if !resolved.is_live
                        && resolved.streams.iter().any(|s| s.has_audio)
                        && (audio_only || resolved.streams.iter().any(|s| s.has_video)) =>
                {
                    Ok(resolved)
                }
                _ => {
                    self.stream_event("info", "source.resolver_fallback", job, json!({}));
                    self.resolve_streams(None, job, selector, cancel, tuning)
                }
            }
        } else if started.elapsed() >= tuning.resolve_timeout {
            return Err(Failure::new(
                FailureReason::ResolveTimeout,
                "yt-dlp took too long to resolve the video",
            ));
        } else {
            self.resolve_streams(None, job, selector, cancel, tuning)
        };
        match first {
            Err(f)
                if matches!(
                    f.reason,
                    FailureReason::TransportRetryable
                        | FailureReason::HelperExit
                        | FailureReason::Unknown
                ) && !cancel.load(Ordering::SeqCst) =>
            {
                self.stream_event("warn", "source.resolve_retry", job, json!({"reason":f.reason.as_str(),"backoff_ms":tuning.resolve_backoff.as_millis() as u64}));
                if sleep_unless(cancel, tuning.resolve_backoff) {
                    return Err(Failure::cancelled());
                }
                self.resolve_streams(None, job, selector, cancel, tuning)
            }
            other => other,
        }
    }

    /// Learns a stream's length, retrying only errors that can pass (network trouble, 5xx, 429).
    fn probe_with_retry(
        &self,
        job: &StreamJob,
        st: &ResolvedStream,
        selector: &str,
        cancel: &AtomicBool,
        tuning: &StreamTuning,
        refreshed: &mut Option<(
            Vec<ResolvedStream>,
            Option<Arc<Vec<crate::youtube_session::YoutubeCookie>>>,
        )>,
        cookie_snapshot: Option<&Arc<Vec<crate::youtube_session::YoutubeCookie>>>,
    ) -> std::result::Result<(u64, Option<InitialRange>), Failure> {
        let mut current = st.clone();
        let mut last = None;
        for n in 1..=tuning.probe_attempts.max(1) {
            match probe_range(
                &current.url,
                &current.headers,
                cookie_snapshot.map(|v| v.as_slice()),
                self.now().div_euclid(1000),
                cookie_snapshot.is_none()
                    && !job.video_id.starts_with("tt_")
                    && current.url.starts_with("https://"),
            ) {
                Ok(result) => return Ok(result),
                Err(e) if is_stale_probe_url(&e) => {
                    self.record_probe_403(
                        job,
                        n,
                        false,
                        e.sent_jar_cookie,
                        &current,
                        cookie_snapshot.map(|v| v.as_slice()),
                    );
                    if refreshed.is_none() {
                        let fresh = self
                            .resolve_streams(None, job, selector, cancel, tuning)
                            .map_err(|failure| {
                                if failure.reason == FailureReason::Cancelled
                                    || cancel.load(Ordering::SeqCst)
                                {
                                    Failure::cancelled()
                                } else {
                                    failure
                                }
                            })?;
                        *refreshed = Some((fresh.streams, fresh.cookie_snapshot));
                    }
                    current = refreshed
                        .as_ref()
                        .and_then(|(streams, _)| {
                            streams.iter().find(|candidate| {
                                candidate.format_id.is_some() && candidate.format_id == st.format_id
                            })
                        })
                        .cloned()
                        .ok_or_else(|| {
                            Failure::new(
                                FailureReason::LengthProbeFailed,
                                "stream URL refresh returned no matching stream after HTTP 403",
                            )
                        })?;
                    match probe_len_detail_with_cookies(
                        &current.url,
                        &current.headers,
                        refreshed
                            .as_ref()
                            .and_then(|(_, cookies)| cookies.as_deref())
                            .or_else(|| cookie_snapshot.map(|v| v.as_ref()))
                            .map(|cookies| cookies.as_slice()),
                        self.now().div_euclid(1000),
                    ) {
                        Ok(len) => return Ok((len, None)),
                        Err(e) => {
                            if is_stale_probe_url(&e) {
                                self.record_probe_403(
                                    job,
                                    n,
                                    true,
                                    e.sent_jar_cookie,
                                    &current,
                                    refreshed
                                        .as_ref()
                                        .and_then(|(_, cookies)| cookies.as_deref())
                                        .or_else(|| cookie_snapshot.map(|v| v.as_ref()))
                                        .map(|cookies| cookies.as_slice()),
                                );
                            }
                            return Err(Failure::new(
                                FailureReason::LengthProbeFailed,
                                format!("refreshed stream length probe failed: {}", e.message),
                            ));
                        }
                    }
                }
                Err(e) => {
                    let again = e.transient && n < tuning.probe_attempts;
                    if again {
                        let backoff = tuning.probe_backoff * n;
                        self.stream_event("warn", "source.probe_retry", job, json!({"probe_attempt":n,"backoff_ms":backoff.as_millis() as u64,"error":self.redact_stream_text(&e.message, &job.video_id)}));
                        if sleep_unless(cancel, backoff) {
                            return Err(Failure::cancelled());
                        }
                    }
                    last = Some(e);
                    if !again {
                        break;
                    }
                }
            }
        }
        let e = last.unwrap_or(ProbeError {
            message: "the stream did not report its length".into(),
            transient: false,
            status: None,
            sent_jar_cookie: false,
        });
        Err(Failure::new(FailureReason::LengthProbeFailed, e.message))
    }

    fn record_probe_403(
        &self,
        job: &StreamJob,
        probe_index: u32,
        refreshed: bool,
        sent_jar_cookie: bool,
        stream: &ResolvedStream,
        cookies: Option<&[crate::youtube_session::YoutubeCookie]>,
    ) {
        let host = stream
            .url
            .split_once("://")
            .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
            .unwrap_or("");
        let host = host.rsplit_once('@').map(|(_, host)| host).unwrap_or(host);
        let host = host.split(':').next().unwrap_or(host);
        let headers: Vec<String> = stream
            .headers
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        self.stream_event("warn", "source.probe_403", job, json!({
            "probe_index":probe_index, "refreshed":refreshed, "header_names":headers,
            "range_present":true, "sent_jar_header":sent_jar_cookie || stream.headers.iter().any(|(k,_)| k.eq_ignore_ascii_case("cookie")),
            "request_host":host, "protocol":stream.protocol, "ext":null,
            "format_id":stream.format_id, "has_clen":stream.has_clen
        }));
    }

    /// Runs the pipeline; transient failures before any media arrived get one more attempt with
    /// fresh URLs, everything else is reported once.
    fn run_stream(
        self: &Arc<Self>,
        job: &Arc<StreamJob>,
        running: &Arc<RunningJob>,
        ffmpeg: &str,
        watch_height: u32,
        audio_only: bool,
    ) {
        let tuning = self.tuning();
        let mut attempt = 0;
        let mut retry: Option<crate::youtube_session::MediaRetry> = None;
        loop {
            attempt += 1;
            {
                let mut s = job.state.lock().unwrap_or_else(|e| e.into_inner());
                s.attempt = attempt;
                s.phase = "resolving".into();
            }
            if attempt > 1 {
                let _ = std::fs::remove_dir_all(&job.hls_dir);
                let _ = std::fs::create_dir_all(&job.hls_dir);
            }
            match self.stream_attempt(
                job,
                running,
                ffmpeg,
                watch_height,
                audio_only,
                &tuning,
                retry.as_ref(),
            ) {
                Outcome::Done => return,
                Outcome::Canceled => {
                    self.finish_canceled(job);
                    return;
                }
                Outcome::Failed(f) => {
                    let stopping = running.cancel.load(Ordering::SeqCst)
                        || self.shutdown.load(Ordering::SeqCst);
                    if stopping {
                        self.finish_canceled(job);
                        return;
                    }
                    if retry.is_some() {
                        self.fail_stream(job, &f);
                        return;
                    }
                    if !f.after_first_bytes
                        && matches!(
                            f.reason,
                            FailureReason::AuthRestricted | FailureReason::GeoAge
                        )
                    {
                        retry = self.youtube_retry(&job.video_id, &f.message);
                        if retry.is_some() {
                            self.stream_event(
                                "info",
                                "source.account_retry",
                                job,
                                json!({"reason":f.reason.as_str()}),
                            );
                            continue;
                        }
                    }
                    if !(f.reason.auto_retry()
                        && !f.after_first_bytes
                        && attempt < tuning.max_attempts)
                    {
                        self.fail_stream(job, &f);
                        return;
                    }
                    self.stream_event("warn", "stream.retrying", job, json!({"reason":f.reason.as_str(),"retryable":true,"backoff_ms":tuning.retry_backoff.as_millis() as u64,"error":self.redact_stream_text(&f.message, &job.video_id)}));
                    if sleep_unless(&running.cancel, tuning.retry_backoff) {
                        self.finish_canceled(job);
                        return;
                    }
                }
            }
        }
    }

    fn stream_attempt(
        self: &Arc<Self>,
        job: &Arc<StreamJob>,
        running: &Arc<RunningJob>,
        ffmpeg: &str,
        watch_height: u32,
        audio_only: bool,
        tuning: &StreamTuning,
        retry: Option<&crate::youtube_session::MediaRetry>,
    ) -> Outcome {
        let (entry, variant) = {
            let s = job.state.lock().unwrap_or_else(|e| e.into_inner());
            (s.entry_id.clone(), s.variant.clone())
        };
        if running.cancel.load(Ordering::SeqCst) {
            return Outcome::Canceled;
        }
        let selector = if job.video_id.starts_with("tt_") {
            "b[ext=mp4][protocol=https]/b[ext=mp4][protocol=http]/b".to_string()
        } else {
            selector_for(watch_height, audio_only)
        };
        let resolve_started = Instant::now();
        let result = match retry {
            Some(auth) => {
                self.resolve_streams(Some(&auth.session), job, &selector, &running.cancel, tuning)
            }
            None => self.resolve_with_retry(job, &selector, &running.cancel, tuning),
        };
        let resolved = match result {
            Ok(r) => r,
            Err(f) if f.reason == FailureReason::Cancelled => return Outcome::Canceled,
            Err(f) => return Outcome::Failed(f),
        };
        self.stream_event(
            "info",
            "source.resolved",
            job,
            json!({"streams":resolved.streams.len(),"length_known":resolved.streams.iter().filter(|s|s.len.is_some()).count(),"is_live":resolved.is_live,"height":resolved.height,"resolve_ms":resolve_started.elapsed().as_millis() as u64}),
        );
        if resolved.is_live {
            return Outcome::Failed(Failure::new(FailureReason::LiveStream, "This is a live stream; Muninn's player plays recorded videos (open it on youtube.com instead)"));
        }
        {
            let mut s = job.state.lock().unwrap_or_else(|e| e.into_inner());
            s.phase = "starting".into();
            s.duration_seconds = resolved.duration;
            s.height = resolved.height;
        }
        // Register the feeder sources.
        let seen_bytes = Arc::new(AtomicBool::new(false));
        let mut keys = Vec::new();
        let mut inputs = Vec::new();
        let mut refreshed_streams = None;
        for (i, st) in resolved.streams.iter().enumerate() {
            let (len, initial) = match st.len {
                Some(l) => (l, None),
                None => match self.probe_with_retry(
                    job,
                    st,
                    &selector,
                    &running.cancel,
                    tuning,
                    &mut refreshed_streams,
                    resolved.cookie_snapshot.as_ref(),
                ) {
                    Ok(l) => l,
                    Err(f) => {
                        self.drop_sources(&keys);
                        return if f.reason == FailureReason::Cancelled {
                            Outcome::Canceled
                        } else {
                            Outcome::Failed(f)
                        };
                    }
                },
            };
            let source = refreshed_streams
                .as_ref()
                .and_then(|(streams, _)| {
                    streams.iter().find(|candidate| {
                        candidate.format_id.is_some() && candidate.format_id == st.format_id
                    })
                })
                .unwrap_or(st);
            let initial = if retry.is_none()
                && resolved.cookie_snapshot.is_none()
                && refreshed_streams.is_none()
                && !job.video_id.starts_with("tt_")
                && source.url.starts_with("https://")
                && source.len.is_some()
            {
                InitialRange::open(source, len)
            } else {
                initial
            };
            let key = format!("{}-{}/{}", job.video_id, variant, i);
            self.streams
                .sources
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    key.clone(),
                    Source {
                        url: source.url.clone(),
                        headers: source.headers.clone(),
                        len,
                        cookies: refreshed_streams
                            .as_ref()
                            .and_then(|(_, cookies)| cookies.clone())
                            .or_else(|| resolved.cookie_snapshot.clone()),
                        first_byte: Some(seen_bytes.clone()),
                        initial,
                    },
                );
            inputs.push(format!(
                "http://127.0.0.1:{}/s/{}/{}",
                self.port(),
                self.token(),
                key
            ));
            keys.push(key);
        }
        let audio_only = audio_only || resolved.streams.iter().all(|s| !s.has_video);
        let out_dir = self.paths.video_dir.clone();
        let _ = std::fs::create_dir_all(&out_dir);
        let partial = out_dir.join(format!("{entry}.partial.mp4"));
        let final_path = out_dir.join(format!("{entry}.mp4"));
        let args = ffmpeg_args(&inputs, &job.hls_dir, &partial, audio_only);
        let mut child = match Command::new(ffmpeg)
            .args(&args)
            .env("PATH", search_path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                self.drop_sources(&keys);
                return Outcome::Failed(Failure::new(
                    FailureReason::HelperExit,
                    format!("could not start ffmpeg: {e}"),
                ));
            }
        };
        let launched = Instant::now();
        self.stream_event("info", "helper.launched", job, json!({"helper":"ffmpeg"}));
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let duration = resolved.duration;
        let video = self.clone();
        let job_p = job.clone();
        let entry_p = entry.clone();
        let seen_p = seen_bytes.clone();
        let progress_thread = std::thread::spawn(move || {
            let Some(stdout) = stdout else { return };
            let mut last = Instant::now() - Duration::from_secs(1);
            for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
                if let Some(us) = line
                    .strip_prefix("out_time_us=")
                    .and_then(|v| v.trim().parse::<i64>().ok())
                {
                    if us > 0 {
                        seen_p.store(true, Ordering::SeqCst);
                    }
                    if let (true, Some(d)) = (
                        last.elapsed() > Duration::from_millis(500),
                        duration.filter(|d| *d > 0.0),
                    ) {
                        last = Instant::now();
                        let frac = (us as f64 / 1e6 / d).clamp(0.0, 0.999);
                        job_p
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .progress = frac;
                        if video.is_current_job(&job_p) {
                            let _ = video.video.set_progress(&entry_p, 0, None, frac, None);
                        }
                    }
                }
            }
        });
        let err_thread = std::thread::spawn(move || {
            let mut tail: Vec<String> = Vec::new();
            if let Some(e) = stderr {
                for line in BufReader::new(e).lines().map_while(|l| l.ok()) {
                    tail.push(line);
                    if tail.len() > 8 {
                        tail.remove(0);
                    }
                }
            }
            tail
        });
        self.set_phase(job, "caching");
        let (mut canceled, mut timed_out, mut logged_first_bytes, mut logged_segment) =
            (false, false, false, false);
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
            // Only inspect the growing playlist until the player has its buffer.
            let segments = if logged_segment {
                0
            } else {
                playlist_progress(&job.hls_dir).0
            };
            if !logged_first_bytes && (seen_bytes.load(Ordering::SeqCst) || segments >= 1) {
                logged_first_bytes = true;
                self.stream_event(
                    "info",
                    "first_bytes",
                    job,
                    json!({"since_helper_ms":launched.elapsed().as_millis() as u64}),
                );
            }
            if segments >= 2 && !logged_segment {
                logged_segment = true;
                self.publish_first_segment(job);
                self.stream_event(
                    "info",
                    "first_segment",
                    job,
                    json!({"since_helper_ms":launched.elapsed().as_millis() as u64}),
                );
            }
            if running.cancel.load(Ordering::SeqCst) || self.shutdown.load(Ordering::SeqCst) {
                canceled = true;
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            if !logged_first_bytes && launched.elapsed() > tuning.no_first_bytes_timeout {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(if logged_segment { 50 } else { 15 }));
        };
        let _ = progress_thread.join();
        let tail = err_thread.join().unwrap_or_default();
        self.drop_sources(&keys);
        let segments = playlist_progress(&job.hls_dir).0;
        let got_bytes = seen_bytes.load(Ordering::SeqCst) || segments >= 1;
        // A fast helper can finish between two polls; the timeline still gets its milestones.
        if got_bytes && !logged_first_bytes && !canceled {
            self.stream_event(
                "info",
                "first_bytes",
                job,
                json!({"since_helper_ms":launched.elapsed().as_millis() as u64}),
            );
        }
        if segments >= 2 && !logged_segment && !canceled {
            self.publish_first_segment(job);
            self.stream_event(
                "info",
                "first_segment",
                job,
                json!({"since_helper_ms":launched.elapsed().as_millis() as u64}),
            );
        }
        if canceled {
            let _ = std::fs::remove_file(&partial);
            return Outcome::Canceled;
        }
        if timed_out {
            let _ = std::fs::remove_file(&partial);
            return Outcome::Failed(Failure::new(
                FailureReason::NoFirstBytesTimeout,
                format!(
                    "no media data arrived within {} s",
                    tuning.no_first_bytes_timeout.as_secs().max(1)
                ),
            ));
        }
        match status {
            Some(st) if st.success() && partial.exists() => {
                #[cfg(unix)]
                if !crate::local_playback::verify_stream_output(
                    ffmpeg,
                    &partial.to_string_lossy(),
                    resolved.duration,
                    !audio_only,
                    audio_only || resolved.streams.iter().any(|s| s.has_audio),
                ) {
                    let _ = std::fs::remove_file(&partial);
                    let mut f = Failure::new(
                        FailureReason::HelperExit,
                        "Incomplete media. The audio or video ended early. Retry the download.",
                    );
                    f.after_first_bytes = true;
                    return Outcome::Failed(f);
                }
                if running.cancel.load(Ordering::SeqCst) || self.shutdown.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_file(&partial);
                    return Outcome::Canceled;
                }
                let current = self.video.get_entry(&entry).ok().flatten();
                let protect = current.as_ref().is_some_and(|e| e.protected);
                let target = if protect {
                    self.paths
                        .library_dir
                        .join(final_path.file_name().unwrap_or_default())
                } else {
                    final_path
                };
                if let Some(parent) = target.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if std::fs::rename(&partial, &target).is_err() {
                    let mut f = Failure::new(
                        FailureReason::HelperExit,
                        "could not move the finished file into place",
                    );
                    f.after_first_bytes = true;
                    return Outcome::Failed(f);
                }
                let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                let height = resolved.height;
                let _ = self.video.set_file(
                    &entry,
                    &target.display().to_string(),
                    "mp4",
                    Some(size),
                    height,
                    true,
                );
                let _ = self.video.complete_entry(&entry, size, height);
                self.log_event(
                    "info",
                    "stream.cached",
                    json!({"video_id":job.video_id,"entry_id":entry,"bytes":size}),
                );
                let mut s = job.state.lock().unwrap_or_else(|e| e.into_inner());
                s.phase = "done".into();
                s.progress = 1.0;
                drop(s);
                self.streams.startup_changed.notify_waiters();
                Outcome::Done
            }
            other => {
                let _ = std::fs::remove_file(&partial);
                let mut f = failure_from_ffmpeg_tail(&tail);
                if let Some(st) = other.as_ref() {
                    f = f.with_status(st);
                }
                f.after_first_bytes = got_bytes;
                Outcome::Failed(f)
            }
        }
    }

    fn drop_sources(&self, keys: &[String]) {
        let mut s = self
            .streams
            .sources
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for k in keys {
            s.remove(k);
        }
    }

    /// Stale HLS directories from a previous run mean nothing now.
    pub fn clear_hls(&self) {
        let _ = std::fs::remove_dir_all(self.paths.cache_dir.join("hls"));
    }

    /// Why a start failed before any job existed, as the native watch reports it.
    pub(crate) fn record_start_error(&self, video_id: &str, error: &Error) {
        let error = self.log_start_error(video_id, error);
        self.streams
            .errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(video_id.to_owned(), error);
    }

    fn log_start_error(&self, video_id: &str, error: &Error) -> StartError {
        let message = self.redact_stream_text(&error.to_string(), video_id);
        let reason = reason_for_start_error(&error.to_string());
        self.log_event(
            if reason.expected() { "warn" } else { "error" },
            "stream.failed",
            json!({"video_id":video_id,"origin":"explicit","phase":"admission","reason":reason.as_str(),"retryable":reason.retryable(),"attempt":0,"elapsed_ms":0,"error":message}),
        );
        StartError { reason, message }
    }

    fn clear_web_start_error(&self, video_id: &str) {
        self.streams
            .web_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(video_id);
    }

    #[cfg(test)]
    pub(crate) fn web_start_error_count(&self) -> usize {
        self.streams
            .web_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub(crate) fn web_start_error(
        &self,
        video_id: &str,
        state: Option<&StreamState>,
    ) -> Option<StartError> {
        let errors = self
            .streams
            .web_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let refusal = errors.get(video_id)?;
        match state {
            None if refusal.after_job.is_none() => Some(refusal.error.clone()),
            Some(s)
                if matches!(s.phase.as_str(), "failed" | "canceled")
                    && refusal.after_job == Some(s.job_id) =>
            {
                Some(refusal.error.clone())
            }
            _ => None,
        }
    }
}

/// Classifies ffmpeg's failure from its whole stderr tail (the cause is often not the last line)
/// and reports the last non-empty line as the message.
fn failure_from_ffmpeg_tail(tail: &[String]) -> Failure {
    let lines: Vec<&str> = tail
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let message = lines
        .last()
        .map_or("ffmpeg failed".to_string(), |l| l.to_string());
    let reason = match classify_text(&lines.join(" ")) {
        FailureReason::Unknown => FailureReason::HelperExit,
        r => r,
    };
    Failure::new(reason, message)
}

/// Sleeps up to `total`, returning true early if `cancel` is raised.
fn sleep_unless(cancel: &AtomicBool, total: Duration) -> bool {
    let end = Instant::now() + total;
    while Instant::now() < end {
        if cancel.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20).min(total));
    }
    cancel.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn watch_heights_map_to_cache_variants() {
        assert_eq!(variant_for_height(240), Quality::P360);
        assert_eq!(variant_for_height(480), Quality::P480);
        assert_eq!(variant_for_height(720), Quality::P720);
        assert_eq!(variant_for_height(1080), Quality::P1080);
    }

    #[test]
    fn selectors_prefer_h264_and_aac_that_copy_into_mp4() {
        let s = selector_for(480, false);
        assert!(
            s.starts_with(
                "bv*[height<=480][vcodec^=avc1][protocol=http]+ba[ext=m4a][protocol=http]"
            ),
            "{s}"
        );
        assert!(
            s.contains(
                "/bv*[height<=480][vcodec^=avc1][protocol=https]+ba[ext=m4a][protocol=https]"
            ),
            "{s}"
        );
        assert_eq!(selector_for(0, true), "ba[ext=m4a][protocol=http]/ba[ext=m4a][protocol=https]/ba[protocol=http]/ba[protocol=https]");
    }

    #[test]
    fn resolved_formats_carry_urls_headers_and_exact_lengths() {
        let j = json!({"duration": 213.0, "height": 480, "requested_formats": [
            {"url": "https://rr1.googlevideo.com/videoplayback?clen=1000&itag=135", "http_headers": {"User-Agent": "UA", "Accept": "*/*"}, "protocol":"https", "vcodec": "avc1.4d401f", "acodec": "none"},
            {"url": "https://rr1.googlevideo.com/videoplayback?itag=140", "filesize": 55, "protocol":"https", "http_headers": {"User-Agent": "UA"}, "vcodec": "none", "acodec": "mp4a.40.2"}]});
        let r = parse_resolved(&j).unwrap();
        assert_eq!(r.streams.len(), 2);
        assert_eq!(
            (
                r.streams[0].len,
                r.streams[0].has_video,
                r.streams[0].has_audio
            ),
            (Some(1000), true, false)
        );
        assert_eq!((r.streams[1].len, r.streams[1].has_audio), (Some(55), true));
        assert!(r.streams[0]
            .headers
            .contains(&("User-Agent".to_string(), "UA".to_string())));
        assert_eq!(r.duration, Some(213.0));
        assert!(!r.is_live);
        assert!(
            parse_resolved(
                &json!({"is_live": true, "url": "https://x/y?clen=1", "protocol":"https"})
            )
            .unwrap()
            .is_live
        );
        assert!(parse_resolved(&json!({"title": "x"})).is_err());
        // yt-dlp's http_dash_segments/http_dash_manifest are not byte-addressable HTTP URLs.
        // Even if a resolver labels one as http(s), never hand a playlist/manifest to range feeder.
        for (protocol, url) in [
            ("http_dash_segments", "https://host/video.m4s"),
            ("http_dash_manifest", "https://host/manifest.m3u8"),
            ("https", "https://host/index.m3u8"),
            ("http", "http://host/master.m3u8?token=redacted"),
            ("https", "https://host/manifest.mpd"),
            ("https", "https://host/media.M3U8?token=opaque"),
        ] {
            let selected = json!({"url":url,"protocol":protocol,"vcodec":"avc1","acodec":"mp4a","http_headers":{"User-Agent":"fixture-agent"}});
            assert!(
                parse_resolved(&selected).is_err(),
                "must reject {protocol} {url}"
            );
        }
        for protocol in ["http", "https"] {
            let valid = json!({"url":format!("{protocol}://host/media.mp4?clen=9"),"protocol":protocol,"vcodec":"avc1","acodec":"mp4a"});
            assert_eq!(parse_resolved(&valid).unwrap().streams[0].len, Some(9));
        }
        // A single combined format (no requested_formats) is one stream.
        let single = parse_resolved(&json!({"url": "https://x/y?clen=9", "protocol":"https", "vcodec": "avc1", "acodec": "mp4a"})).unwrap();
        assert_eq!(single.streams.len(), 1);
    }

    #[test]
    fn ffmpeg_writes_the_hls_playlist_and_the_final_file_in_one_pass() {
        let args = ffmpeg_args(
            &["http://a/v".into(), "http://a/a".into()],
            Path::new("/h"),
            Path::new("/o/x.partial.mp4"),
            false,
        );
        let joined = args.join(" ");
        assert!(joined.contains("-i http://a/v -i http://a/a"));
        assert!(
            joined.contains("-map 0:v:0 -map 1:a:0 -c copy -f hls"),
            "{joined}"
        );
        assert!(joined.contains("-hls_segment_type fmp4"));
        assert!(
            joined.ends_with("-movflags +faststart -f mp4 /o/x.partial.mp4"),
            "{joined}"
        );
        assert_eq!(args.iter().filter(|a| *a == "-map").count(), 4);
        let audio = ffmpeg_args(
            &["http://a/a".into()],
            Path::new("/h"),
            Path::new("/o/x.mp4"),
            true,
        )
        .join(" ");
        assert!(audio.contains("-map 0:a:0"), "{audio}");
    }

    #[test]
    fn playlist_progress_counts_finished_segments() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(playlist_progress(dir.path()), (0, false));
        std::fs::write(
            dir.path().join("index.m3u8"),
            "#EXTM3U\n#EXTINF:3.0,\nseg_00000.m4s\n#EXTINF:3.0,\nseg_00001.m4s\n",
        )
        .unwrap();
        assert_eq!(playlist_progress(dir.path()), (2, false));
        std::fs::write(
            dir.path().join("index.m3u8"),
            "#EXTM3U\n#EXTINF:3.0,\nseg_00000.m4s\n#EXT-X-ENDLIST\n",
        )
        .unwrap();
        assert_eq!(playlist_progress(dir.path()), (1, true));
    }

    #[test]
    fn recorded_event_and_finished_playlists_start_at_zero_without_moving_segments() {
        let event="#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:3.0,\nseg_00000.m4s\n#EXTINF:3.0,\nseg_00001.m4s\n";
        for playlist in [event.to_owned(), format!("{event}#EXT-X-ENDLIST\n")] {
            let output = recorded_playlist_start(&playlist);
            assert!(output.starts_with("#EXTM3U\n#EXT-X-START:TIME-OFFSET=0,PRECISE=YES\n"));
            assert_eq!(
                output
                    .lines()
                    .filter(|line| !line.starts_with("#EXT-X-START:"))
                    .collect::<Vec<_>>(),
                playlist.lines().collect::<Vec<_>>()
            );
            assert_eq!(recorded_playlist_start(&output), output);
        }
        assert_eq!(recorded_playlist_start("not a playlist"), "not a playlist");
    }

    #[cfg(unix)]
    #[test]
    fn stream_cache_requires_both_tracks_to_reach_the_end() {
        use crate::local_playback::verify_stream_output;
        // Generate small local fixtures, without network or external media.
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.partial.mp4");
        let path = file.to_str().unwrap();
        for (video, audio, expected, valid) in [
            (5, 5, 5.0, true),
            (1, 5, 5.0, false),
            (5, 1, 5.0, false),
            (5, 5, 10.0, false),
        ] {
            let result = Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!("color=size=64x64:rate=10:duration={video}"))
                .args(["-f", "lavfi", "-i"])
                .arg(format!("anullsrc=r=44100:cl=mono:d={audio}"))
                .args(["-c:v", "mpeg4", "-c:a", "aac", path])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(
                verify_stream_output("ffmpeg", path, Some(expected), true, true),
                valid,
                "video {video}, audio {audio}, expected {expected}"
            );
        }
    }

    #[test]
    fn slow_media_body_outlives_request_budget_while_making_progress() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/video", server.local_addr().unwrap());
        let sender = std::thread::spawn(move || {
            let (mut socket, _) = server.accept().unwrap();
            let mut request = [0; 1024];
            let _ = socket.read(&mut request).unwrap();
            socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-5/6\r\nContent-Length: 6\r\nConnection: close\r\n\r\n").unwrap();
            for byte in b"abcdef" {
                socket.write_all(&[*byte]).unwrap();
                std::thread::sleep(Duration::from_millis(70));
            }
        });
        let (response, _) = fetch_range(
            &url,
            &[],
            "bytes=0-5",
            0,
            None,
            true,
            Duration::from_millis(200),
        )
        .unwrap();
        assert_eq!(response.into_string().unwrap(), "abcdef");
        sender.join().unwrap();
    }

    #[test]
    fn first_range_is_consumed_once_for_known_and_probed_lengths() {
        use std::io::Write;
        for known in [false, true] {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/video", server.local_addr().unwrap());
            let sender = std::thread::spawn(move || {
                let (mut socket, _) = server.accept().unwrap();
                let mut head = String::new();
                let mut reader = BufReader::new(&socket);
                while !head.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut head).unwrap() > 0);
                }
                let end = if known { 5 } else { CHUNK - 1 };
                assert!(head
                    .to_lowercase()
                    .contains(&format!("range: bytes=0-{end}")));
                socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-5/6\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef").unwrap();
            });
            let (len, initial) = if known {
                let resolved =
                    parse_resolved(&json!({"url":url,"filesize":6,"protocol":"http"})).unwrap();
                (6, InitialRange::open(&resolved.streams[0], 6))
            } else {
                probe_range(&url, &[], None, 0, true).unwrap()
            };
            let source = Source {
                url,
                headers: vec![],
                len,
                cookies: None,
                first_byte: None,
                initial,
            };
            sender.join().unwrap();
            let mut received = Vec::new();
            pump_range(&source.clone(), 0, len - 1, &mut |chunk| {
                received.extend(chunk);
                true
            })
            .unwrap();
            assert_eq!(received, b"abcdef");
            assert!(source.initial.as_ref().unwrap().take().is_none());
        }
    }

    #[test]
    fn resumes_after_separate_short_reads_and_rejects_replayed_ranges() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Source {
            url: format!("http://{}/video", server.local_addr().unwrap()),
            headers: vec![],
            len: 6,
            cookies: None,
            first_byte: None,
            initial: None,
        };
        let sender = std::thread::spawn(move || {
            for n in 0..=6 {
                let (mut socket, _) = server.accept().unwrap();
                let mut req = [0; 2048];
                let _ = socket.read(&mut req).unwrap();
                let start = if n == 6 { 0 } else { n };
                // Advertise the full remainder but disconnect after one byte.
                write!(socket,"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-5/6\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{start}",6-start).unwrap();
            }
        });
        let mut got = Vec::new();
        pump_range(&source, 0, 5, &mut |b| {
            got.extend(b);
            true
        })
        .unwrap();
        assert_eq!(got, b"012345");
        assert!(pump_range(&source, 4, 5, &mut |_| panic!("wrong bytes")).is_err());
        sender.join().unwrap();
    }

    #[test]
    fn pumping_a_range_chunks_upstream_requests_and_stops_when_the_consumer_leaves() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let data: Vec<u8> = (0..(CHUNK as usize * 2 + 5000))
            .map(|i| (i % 251) as u8)
            .collect();
        let served = Arc::new(Mutex::new(Vec::<String>::new()));
        let (d2, s2) = (data.clone(), served.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (d, s) = (d2.clone(), s2.clone());
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let range = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .unwrap_or("")
                        .to_string();
                    assert!(
                        req.lines().any(|l| l.eq_ignore_ascii_case("x-test: 1")),
                        "custom source header must be preserved: {req}"
                    );
                    s.lock().unwrap().push(range.clone());
                    let spec = range.split('=').nth(1).unwrap_or("0-0").trim().to_string();
                    let (a, b) = spec.split_once('-').unwrap();
                    let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
                    let body = &d[a..=b.min(d.len() - 1)];
                    let head = format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{b}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", d.len(), body.len());
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                });
            }
        });
        let source = Source {
            url: format!("http://{addr}/v"),
            headers: vec![("X-Test".into(), "1".into())],
            len: data.len() as u64,
            cookies: None,
            first_byte: None,
            initial: None,
        };
        let mut got = Vec::new();
        pump_range(&source, 10, data.len() as u64 - 1, &mut |b| {
            got.extend_from_slice(&b);
            true
        })
        .unwrap();
        assert_eq!(got, data[10..]);
        let ranges = served.lock().unwrap().clone();
        assert_eq!(ranges.len(), 3, "8 MB chunks: {ranges:?}");
        assert!(ranges[0].contains("bytes=10-"), "{ranges:?}");
        // The consumer hanging up ends the pump.
        let mut n = 0;
        let r = pump_range(&source, 0, data.len() as u64 - 1, &mut |_| {
            n += 1;
            n < 3
        });
        assert!(r.is_err());
    }

    // --- lifecycle tests: fake yt-dlp / ffmpeg scripts, no network ----------------------------

    use crate::engine::{Core, CoreConfig};
    use crate::videodb::{STATUS_COMPLETE, STATUS_QUEUED};
    use crate::ytdlp::{Event, JobSpec, Runner};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicUsize;

    const ID: &str = "aaaaaaaaaaa";

    struct Rig {
        _data: tempfile::TempDir,
        bin: tempfile::TempDir,
        core: Arc<Core>,
    }

    fn script(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn fast_tuning(core: &Core) {
        let mut t = core.streams.tuning.lock().unwrap();
        t.no_first_bytes_timeout = Duration::from_millis(400);
        t.resolve_backoff = Duration::from_millis(10);
        t.probe_backoff = Duration::from_millis(10);
        t.retry_backoff = Duration::from_millis(10);
        t.stop_wait = Duration::from_secs(5);
    }

    /// `ytdlp` is the body after the `--version` handshake; `ffmpeg` the body after `-version`.
    fn rig(ytdlp: &str, ffmpeg: &str, runner: Option<Arc<dyn Runner>>) -> Rig {
        // Writing an executable while another thread forks can make exec fail with ETXTBSY:
        // create the scripts and run their first (`--version`) probe one rig at a time.
        static SCRIPTS: Mutex<()> = Mutex::new(());
        let _serial = SCRIPTS.lock().unwrap_or_else(|e| e.into_inner());
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        script(bin.path(), "yt-dlp", &format!("if [ \"$1\" = --version ]; then echo 2025.01.01; exit 0; fi\necho x >> \"$0.calls\"\n{ytdlp}\n"));
        script(
            bin.path(),
            "ffmpeg",
            &format!(
                "if [ \"$1\" = -version ]; then echo 'ffmpeg test'; exit 0; fi\n\
                case \" $* \" in *' -f null '*)\n\
                echo 'Duration: 00:00:10.00, start: 0' >&2\n\
                echo 'Stream #0:0: Video: h264, yuv420p' >&2\n\
                echo 'Stream #0:1: Audio: aac' >&2\n\
                echo out_time_us=750000 >&2; exit 0;; esac\n{ffmpeg}\n"
            ),
        );
        let core = Core::open(CoreConfig {
            data_dir: data.path().to_path_buf(),
            tool_dirs: Some(vec![bin.path().to_path_buf()]),
            runner,
            ..CoreConfig::default()
        })
        .unwrap();
        fast_tuning(&core);
        Rig {
            _data: data,
            bin,
            core,
        }
    }

    impl Rig {
        fn ytdlp_calls(&self) -> usize {
            std::fs::read_to_string(self.bin.path().join("yt-dlp.calls"))
                .map(|s| s.lines().count())
                .unwrap_or(0)
        }
        fn events(&self, name: &str) -> Vec<Value> {
            self.core.logs(1000)["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["event"] == name)
                .map(|e| e["data"].clone())
                .collect()
        }
        fn log_text(&self) -> String {
            self.core.logs(1000).to_string()
        }
    }

    fn wait_for(what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn phase(job: &StreamJob) -> String {
        job.state.lock().unwrap().phase.clone()
    }

    fn wait_terminal(job: &Arc<StreamJob>) {
        wait_for("a terminal phase", || {
            matches!(phase(job).as_str(), "failed" | "canceled" | "done")
        });
    }

    /// ffmpeg stand-in that behaves: progress, a two-segment playlist, the output file.
    const FFMPEG_OK: &str = "for a; do last=\"$a\"; case \"$a\" in *index.m3u8) idx=\"$a\";; esac; done\necho out_time_us=1000000\nprintf '#EXTM3U\\n#EXTINF:3.0,\\nseg_00000.m4s\\n#EXTINF:3.0,\\nseg_00001.m4s\\n#EXT-X-ENDLIST\\n' > \"$idx\"\necho data > \"$last\"\nexit 0";
    const FFMPEG_HANG: &str = "exec sleep 30";

    #[test]
    fn background_queue_uses_bounded_hls_slots_and_foreground_joins_without_preemption() {
        let r = rig(&ytdlp_json("http://127.0.0.1:9/v", true), FFMPEG_HANG, None);
        r.core.streams.tuning.lock().unwrap().no_first_bytes_timeout = Duration::from_secs(60);
        let mut settings = r.core.video.settings();
        settings.download_concurrency = 2;
        settings.auto_prefetch = false;
        settings.min_free_bytes = 0;
        r.core.video.put_settings(&settings).unwrap();
        let ids = [
            ID,
            "bbbbbbbbbbb",
            "ccccccccccc",
            "ddddddddddd",
            "eeeeeeeeeee",
            "fffffffffff",
        ];
        for id in ids {
            r.core.prepare_background_watch(id, false).unwrap();
        }
        assert_eq!(
            r.core
                .video
                .entries_with_status(STATUS_QUEUED)
                .unwrap()
                .len(),
            6
        );
        r.core.start_queued();
        wait_for("two queued HLS jobs", || {
            r.core.running_count() == 2 && r.ytdlp_calls() == 2
        });
        let first = r.core.stream_job(ID).unwrap();
        wait_for("first background HLS caching", || {
            phase(&first) == "caching"
        });
        assert_eq!(
            r.core
                .video
                .entries_with_status(STATUS_QUEUED)
                .unwrap()
                .len(),
            4
        );
        assert!(r.events("download.preempted").is_empty());
        let now = r.core.now();
        r.core
            .content
            .put_json(
                crate::content::KIND_META,
                ID,
                &json!({"title":"Synthetic"}),
                Some(60_000),
                now,
            )
            .unwrap();
        r.core
            .content
            .put_json(
                crate::content::KIND_COMMENTS,
                ID,
                &json!({"comments":[]}),
                Some(60_000),
                now,
            )
            .unwrap();
        r.core.watch_open(ID, false).unwrap();
        assert!(Arc::ptr_eq(&first, &r.core.stream_job(ID).unwrap()));
        assert_eq!(
            r.ytdlp_calls(),
            2,
            "selecting the tab must reuse its acquisition"
        );
        assert!(r.core.content.get_progress(ID).unwrap().is_none());
        settings.download_concurrency = 8;
        r.core.video.put_settings(&settings).unwrap();
        r.core.start_queued();
        wait_for("four queued HLS jobs", || {
            r.core.running_count() == MAX_STREAMS && r.ytdlp_calls() == MAX_STREAMS
        });
        assert_eq!(
            r.core
                .video
                .entries_with_status(STATUS_QUEUED)
                .unwrap()
                .len(),
            2,
            "overflow remains durable, not a hidden Busy failure"
        );
        assert!(r
            .core
            .video
            .list_entries()
            .unwrap()
            .iter()
            .all(|entry| entry.origin == "background-tab"));
        assert!(r.events("download.preempted").is_empty());
        r.core.shutdown();
        wait_for("background workers stopped", || r.core.running_count() == 0);
    }

    #[test]
    fn foreground_adopts_queued_background_quality_instead_of_duplicating_the_intent() {
        let r = rig(&ytdlp_json("http://127.0.0.1:9/v", true), FFMPEG_HANG, None);
        r.core.streams.tuning.lock().unwrap().no_first_bytes_timeout = Duration::from_secs(60);
        r.core.prepare_background_watch(ID, false).unwrap();
        let mut settings = r.core.video.settings();
        settings.watch_height = 1080;
        settings.min_free_bytes = 0;
        r.core.video.put_settings(&settings).unwrap();
        let job = r.core.start_stream(ID, false).unwrap();
        assert_eq!(job.state.lock().unwrap().variant, "720");
        wait_for("adopted background HLS caching", || {
            phase(&job) == "caching"
        });
        let entries = r.core.video.entries_for_video(ID).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].origin, "background-tab");
        assert_eq!(r.ytdlp_calls(), 1);
        r.core.shutdown();
        wait_for("adopted worker stopped", || r.core.running_count() == 0);
    }

    fn ytdlp_json(url: &str, with_len: bool) -> String {
        let len = if with_len { ",\"filesize\":1000" } else { "" };
        format!("cat <<'EOF'\n{{\"duration\":10.0,\"height\":360,\"requested_formats\":[{{\"format_id\":\"135\",\"url\":\"{url}\",\"protocol\":\"http\"{len},\"vcodec\":\"avc1\",\"acodec\":\"none\"}},{{\"format_id\":\"140\",\"url\":\"{url}\",\"protocol\":\"http\"{len},\"vcodec\":\"none\",\"acodec\":\"mp4a\"}}]}}\nEOF")
    }

    #[test]
    fn playback_ignores_saved_youtube_session() {
        let body = format!(
            "for arg in \"$@\"; do case \"$arg\" in --cookies*) exit 9;; esac; done\n{}",
            ytdlp_json("http://127.0.0.1:9/v", true)
        );
        let r = rig(&body, FFMPEG_OK, None);
        *r.core.youtube_cookie_reader.write().unwrap() =
            Some(Arc::new(|| panic!("playback read the feed login")));
        let key = "a".repeat(64);
        let now = r.core.now();
        r.core
            .observe_youtube_account(true, Some(&key), now)
            .unwrap();
        r.core.observe_youtube_cookies(
            &key,
            now,
            vec![crate::youtube_session::YoutubeCookie {
                domain: ".youtube.com".into(),
                path: "/".into(),
                name: "SID".into(),
                value: "fixture-session".into(),
                secure: true,
                http_only: true,
                expires: None,
            }],
        );
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert_eq!(phase(&job), "done", "{}", r.log_text());
        assert!(!r.log_text().contains("fixture-session"));
    }

    #[tokio::test]
    async fn startup_notifies_every_waiter_without_waiting_for_completion() {
        let r = rig("exit 1", FFMPEG_OK, None);
        let job = Arc::new(StreamJob {
            video_id: ID.into(),
            state: Mutex::new(StreamState {
                phase: "caching".into(),
                ..Default::default()
            }),
            hls_dir: r.bin.path().to_path_buf(),
        });
        r.core
            .streams
            .jobs
            .lock()
            .unwrap()
            .insert(ID.into(), job.clone());
        let readers = async {
            tokio::join!(
                r.core.wait_for_stream_start(ID),
                r.core.wait_for_stream_start(ID)
            );
        };
        let publish = async {
            tokio::task::yield_now().await;
            r.core.publish_first_segment(&job);
        };
        tokio::time::timeout(Duration::from_millis(500), async {
            tokio::join!(readers, publish);
            r.core.wait_for_stream_start(ID).await;
        })
        .await
        .unwrap();
        assert_eq!(phase(&job), "caching");
    }

    #[test]
    fn single_client_failure_uses_full_anonymous_lookup_before_login() {
        let r = rig(&ytdlp_json("http://127.0.0.1:9/v", true), FFMPEG_OK, None);
        *r.core.youtube_cookie_reader.write().unwrap() =
            Some(crate::youtube_session::fixture_login());
        let runtime = r.bin.path().join("yt-dlp-runtime/bin");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::copy(r.bin.path().join("yt-dlp"), runtime.join("yt-dlp")).unwrap();
        script(
            &runtime,
            "python",
            r#"
case "$*" in *"player_client=visionos"*) ;; *) exit 1 ;; esac
echo '{"version":"2025.01.01"}'
while read id; do
    printf '{"id":"%s","error":"Sign in to confirm your age"}\n' "$id"
done
"#,
        );
        r.core.tools.write().unwrap().ytdlp.path =
            Some(runtime.join("yt-dlp").display().to_string());
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert_eq!(phase(&job), "done", "{}", r.log_text());
        assert_eq!(r.events("source.resolver_fallback").len(), 1);
        assert!(r.events("source.account_retry").is_empty());
        assert_eq!(
            std::fs::read_to_string(runtime.join("yt-dlp.calls"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    #[test]
    fn age_gate_plays_after_one_account_retry() {
        let body = format!(
            r#"
case " $* " in
  *" --cookies "*) ;;
  *) echo "ERROR: Sign in to confirm your age" >&2; exit 1;;
esac
{}"#,
            ytdlp_json("http://127.0.0.1:9/v", true)
        );
        let r = rig(&body, FFMPEG_OK, None);
        *r.core.youtube_cookie_reader.write().unwrap() =
            Some(crate::youtube_session::fixture_login());
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert_eq!(phase(&job), "done", "{}", r.log_text());
        assert_eq!(r.ytdlp_calls(), 2);
        assert_eq!(r.events("source.account_retry").len(), 1);
        assert!(!r.log_text().contains("fixture-only"));
    }

    #[test]
    fn persistent_restriction_stops_after_one_retry() {
        let r = rig(
            "echo 'ERROR: members-only video' >&2; exit 1",
            FFMPEG_OK,
            None,
        );
        *r.core.youtube_cookie_reader.write().unwrap() =
            Some(crate::youtube_session::fixture_login());
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert_eq!(phase(&job), "failed");
        assert_eq!(r.ytdlp_calls(), 2);
    }

    #[test]
    fn failed_resolution_is_categorised_not_retried_and_redacted() {
        let r = rig(&format!("echo 'ERROR: [youtube] {ID}: Video unavailable. This video has been removed' >&2\nexit 1"), FFMPEG_OK, None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        let s = job.state.lock().unwrap().clone();
        assert_eq!(
            (s.phase.as_str(), s.reason.as_deref(), s.retryable),
            ("failed", Some("unavailable"), false)
        );
        assert!(
            !s.error.unwrap().contains(ID),
            "the video id must not survive in the stored error"
        );
        assert_eq!(r.ytdlp_calls(), 1, "a final error is not retried");
        let failed = r.events("stream.failed");
        assert_eq!(failed.len(), 1, "{failed:?}");
        let f = &failed[0];
        assert_eq!(
            (
                f["reason"].as_str(),
                f["retryable"].as_bool(),
                f["exit_code"].as_i64(),
                f["attempt"].as_u64()
            ),
            (Some("unavailable"), Some(false), Some(1), Some(1))
        );
        assert!(
            f["elapsed_ms"].is_number() && f["video_id"] == ID && f["origin"] == "explicit",
            "{f}"
        );
        assert!(
            f["error"].as_str().unwrap().len() <= ERROR_TEXT_MAX
                && !f["error"].as_str().unwrap().contains(ID)
        );
        assert_eq!(
            r.core
                .video
                .get_entry(&format!("{ID}.{}", s.variant))
                .unwrap()
                .unwrap()
                .status,
            STATUS_FAILED
        );
        let status = r.core.watch_status(ID);
        assert_eq!(
            (
                status["playback"]["state"].as_str(),
                status["playback"]["reason"].as_str(),
                status["playback"]["retryable"].as_bool()
            ),
            (Some("error"), Some("unavailable"), Some(false))
        );
    }

    #[test]
    fn selected_manifest_is_format_unavailable_and_not_retried() {
        let r = rig("cat <<'EOF'\n{\"url\":\"https://example.invalid/master.m3u8\",\"protocol\":\"https\",\"vcodec\":\"avc1\",\"acodec\":\"mp4a\",\"http_headers\":{\"User-Agent\":\"fixture-agent\"}}\nEOF", FFMPEG_OK, None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert_eq!(
            job.state.lock().unwrap().reason.as_deref(),
            Some("format_unavailable")
        );
        assert_eq!(
            r.ytdlp_calls(),
            1,
            "format rejection must not trigger resolution retry"
        );
        assert_eq!(r.events("source.resolve_retry").len(), 0);
        assert_eq!(
            r.events("helper.launched").len(),
            1,
            "only yt-dlp version probe; ffmpeg must not launch"
        );
    }

    #[test]
    fn unrecognised_resolution_errors_are_retried_once_and_failure_text_is_redacted() {
        let r = rig(
            &format!("echo 'ERROR: unable to download {ID} from https://rr1---sn-abc.googlevideo.com/videoplayback?{p}=SECRETSIG&expire=1 (rr1.googlevideo.com) at /opt/scratch/cache/x.mp4' >&2\nexit 1", p = "si".to_string() + "g"),
            FFMPEG_OK,
            None,
        );
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert_eq!(
            r.ytdlp_calls(),
            2,
            "one re-resolve for a possibly transient unknown error"
        );
        assert_eq!(r.events("source.resolve_retry").len(), 1);
        let log = r.log_text();
        for leaked in ["googlevideo", "SECRETSIG", "/opt/scratch", "videoplayback"] {
            assert!(!log.contains(leaked), "{leaked} leaked into the log");
        }
        let status = r.core.watch_status(ID).to_string();
        assert!(
            !status.contains("googlevideo") && !status.contains("SECRETSIG"),
            "{status}"
        );
        assert_eq!(r.events("stream.failed")[0]["reason"], "helper_exit");
        assert_eq!(r.events("stream.failed")[0]["retryable"], true);
    }

    #[test]
    fn no_first_bytes_times_out_with_a_retryable_reason_and_removes_the_partial_file() {
        let r = rig(&ytdlp_json("http://127.0.0.1:9/v", true), FFMPEG_HANG, None);
        r.core.streams.tuning.lock().unwrap().max_attempts = 1;
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        let s = job.state.lock().unwrap().clone();
        assert_eq!(
            (s.phase.as_str(), s.reason.as_deref(), s.retryable),
            ("failed", Some("no_first_bytes_timeout"), true)
        );
        assert_eq!(
            r.events("helper.launched")
                .iter()
                .map(|e| e["helper"].as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            ["yt-dlp", "ffmpeg"]
        );
        assert_eq!(r.events("source.resolved").len(), 1);
        assert!(r.events("first_bytes").is_empty());
        assert!(!r
            .core
            .paths
            .video_dir
            .join(format!("{}.partial.mp4", s.entry_id))
            .exists());
    }

    #[test]
    fn a_helper_exiting_nonzero_reports_status_and_a_redacted_stderr_tail() {
        let r = rig(&ytdlp_json("http://127.0.0.1:9/v", true), "echo 'Error opening input file /opt/scratch/secret/clip.mp4: Permission denied' >&2\nexit 3", None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        let f = r.events("stream.failed").remove(0);
        assert_eq!(
            (
                f["reason"].as_str(),
                f["exit_code"].as_i64(),
                f["after_first_bytes"].as_bool()
            ),
            (Some("helper_exit"), Some(3), Some(false)),
            "{f}"
        );
        assert!(
            f["error"].as_str().unwrap().contains("Permission denied")
                && !f["error"].as_str().unwrap().contains("scratch"),
            "{f}"
        );
        assert!(!job
            .state
            .lock()
            .unwrap()
            .error
            .clone()
            .unwrap()
            .contains("scratch"));
    }

    #[test]
    fn a_helper_killed_by_a_signal_records_the_signal() {
        let r = rig(
            &ytdlp_json("http://127.0.0.1:9/v", true),
            "kill -9 $$",
            None,
        );
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        let f = r.events("stream.failed").remove(0);
        assert_eq!(
            (f["reason"].as_str(), f["exit_signal"].as_i64()),
            (Some("helper_exit"), Some(9)),
            "{f}"
        );
        assert!(f["exit_code"].is_null());
    }

    /// Serves probe requests: the first `fail` get `status`, the rest report a 1000-byte length.
    fn probe_server(fail: usize, status: u16) -> (String, Arc<AtomicUsize>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let n = h.fetch_add(1, Ordering::SeqCst);
                let reply = if n < fail {
                    format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                } else {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx".to_string()
                };
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (url, hits)
    }

    fn redirect_server(reply: String) -> String {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Some(Ok(mut stream)) = listener.incoming().next() {
                let mut buf = [0; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    fn redirect_server_recording(reply: String) -> (String, Arc<Mutex<Vec<String>>>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let saved = seen.clone();
        std::thread::spawn(move || {
            if let Some(Ok(mut stream)) = listener.incoming().next() {
                let mut buf = [0; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                *saved.lock().unwrap() = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .map(str::to_owned)
                    .collect();
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn target_server(
        expected_host: &str,
        expected_path: &str,
        expected_cookie: bool,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        use std::io::{Read as _, Write as _};
        let expected_host = expected_host.to_string();
        let expected_path = expected_path.to_string();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let saved = seen.clone();
        std::thread::spawn(move || {
            if let Some(Ok(mut stream)) = listener.incoming().next() {
                let mut buf = [0; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                *saved.lock().unwrap() = request.lines().map(str::to_owned).collect();
                let lower = request.to_ascii_lowercase();
                let ok = lower.contains("user-agent: fixture-agent")
                    && lower.contains("range: bytes=0-0")
                    && (!expected_cookie || lower.contains("cookie: sid=fixture"));
                let reply = if ok {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
                } else {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                let _ = stream.write_all(reply.as_bytes());
                let _ = (expected_host, expected_path);
            }
        });
        (format!("http://{addr}/target"), seen)
    }

    #[test]
    fn redirecting_probe_and_media_fetch_forward_headers() {
        let (target, _) = target_server("", "", false);
        let base = redirect_server(format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
        let headers = vec![("User-Agent".into(), "fixture-agent".into())];
        assert_eq!(
            probe_len_detail(&format!("{base}/start"), &headers).unwrap(),
            1000
        );

        let (target, _) = target_server("", "", false);
        let base = redirect_server(format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
        let source = Source {
            url: format!("{base}/start"),
            headers,
            len: 1000,
            cookies: None,
            first_byte: None,
            initial: None,
        };
        let mut bytes = Vec::new();
        pump_range(&source, 0, 0, &mut |chunk| {
            bytes.extend(chunk);
            true
        })
        .unwrap();
        assert_eq!(bytes, b"x");

        let (target, _) = target_server("", "", false);
        let base = redirect_server(format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
        let error = probe_len_detail(&format!("{base}/start"), &[]).unwrap_err();
        assert_eq!(error.status, Some(403));
        assert!(is_stale_probe_url(&error));
    }

    #[test]
    fn probe_with_jar_cookie_succeeds_through_a_redirect() {
        let (target, _) = target_server("", "", true);
        let base = redirect_server(format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        let headers = vec![("User-Agent".into(), "fixture-agent".into())];
        let cookies = [crate::youtube_session::YoutubeCookie {
            domain: "127.0.0.1".into(),
            path: "/".into(),
            name: "SID".into(),
            value: "fixture".into(),
            secure: false,
            http_only: false,
            expires: None,
        }];

        assert_eq!(
            probe_len_detail_with_cookies(
                &format!("{base}/start"),
                &headers,
                Some(&cookies),
                1_000
            )
            .unwrap(),
            1000
        );
    }

    #[test]
    fn probe_without_the_jar_cookie_is_a_stale_403() {
        let (target, _) = target_server("", "", true);
        let base = redirect_server(format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        let headers = vec![("User-Agent".into(), "fixture-agent".into())];
        let error = probe_len_detail_with_cookies(&format!("{base}/start"), &headers, None, 1_000)
            .unwrap_err();

        assert_eq!(error.status, Some(403));
        assert!(is_stale_probe_url(&error));
    }

    #[test]
    fn jar_cookie_for_another_domain_is_not_sent() {
        let (target, _) = target_server("", "", true);
        let base = redirect_server(format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        let headers = vec![("User-Agent".into(), "fixture-agent".into())];
        let cookies = [crate::youtube_session::YoutubeCookie {
            domain: "example.invalid".into(),
            path: "/".into(),
            name: "SID".into(),
            value: "fixture".into(),
            secure: false,
            http_only: false,
            expires: None,
        }];
        let error = probe_len_detail_with_cookies(
            &format!("{base}/start"),
            &headers,
            Some(&cookies),
            1_000,
        )
        .unwrap_err();

        assert_eq!(error.status, Some(403));
    }

    #[test]
    fn redirect_hop_resends_user_agent_and_range() {
        let (target, _) = target_server("", "", false);
        let base = redirect_server(format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
        let (response, final_url) = get_following_redirects(
            &format!("{base}/start"),
            &[("User-Agent".into(), "fixture-agent".into())],
            "bytes=0-0",
            5,
            None,
        )
        .unwrap();
        assert_eq!(response.status(), 206);
        assert_eq!(final_url, target);
    }

    #[test]
    fn redirect_cookie_provider_sets_cookie_only_on_target_hop() {
        let (target, seen) = target_server("", "", true);
        let (base, redirect_seen) = redirect_server_recording(format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
        let target_url = url::Url::parse(&target).unwrap();
        let target_host = target_url.host_str().unwrap().to_owned();
        let target_port = target_url.port_or_known_default().unwrap();
        let provider = |url: &str| {
            let url = url::Url::parse(url).ok()?;
            (url.host_str()? == target_host && url.port_or_known_default()? == target_port)
                .then(|| "SID=fixture".to_owned())
        };
        let (response, _) = get_following_redirects(
            &format!("{base}/start"),
            &[("User-Agent".into(), "fixture-agent".into())],
            "bytes=0-0",
            5,
            Some(&provider),
        )
        .unwrap();
        assert_eq!(response.status(), 206);
        let request = seen.lock().unwrap().join("\n").to_ascii_lowercase();
        assert!(request.contains("cookie: sid=fixture"), "{request}");
        let first_hop = redirect_seen
            .lock()
            .unwrap()
            .join("\n")
            .to_ascii_lowercase();
        assert!(!first_hop.contains("cookie:"), "{first_hop}");
    }

    #[test]
    fn redirect_errors_are_transport_errors() {
        assert!(matches!(
            redirect_error("maximum redirect hops exceeded"),
            ureq::Error::Transport(_)
        ));
    }

    #[test]
    fn relative_location_is_resolved() {
        assert_eq!(
            resolve_redirect("http://example.test/a/b", "../c"),
            Some("http://example.test/c".into())
        );
        assert!(resolve_redirect("https://example.test/a", "http://example.test/b").is_none());
    }

    #[test]
    fn redirect_resolution_preserves_url_components() {
        assert_eq!(
            resolve_redirect("https://example.test/a/b?old=1", "?new=2").as_deref(),
            Some("https://example.test/a/b?new=2")
        );
        assert_eq!(
            resolve_redirect("https://example.test/a/b?old=1", "#part").as_deref(),
            Some("https://example.test/a/b?old=1#part")
        );
        assert_eq!(
            resolve_redirect(
                "https://example.test/a/b",
                "https://example.test/a/../c?x=1"
            )
            .as_deref(),
            Some("https://example.test/c?x=1")
        );
        let origin = url::Url::parse("https://EXAMPLE.test").unwrap();
        let explicit_port = url::Url::parse("https://example.test:443").unwrap();
        assert_eq!(
            origin.host_str().map(str::to_ascii_lowercase),
            explicit_port.host_str().map(str::to_ascii_lowercase)
        );
    }

    #[test]
    fn redirect_without_location_is_an_error() {
        let base = redirect_server(
            "HTTP/1.1 302 Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        );
        assert!(
            get_following_redirects(&format!("{base}/start"), &[], "bytes=0-0", 5, None).is_err()
        );
    }
    #[test]
    fn hop_limit_is_enforced() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0; 4096];
                let _ = stream.read(&mut buf);
                let n = server_hits.fetch_add(1, Ordering::SeqCst) + 1;
                let reply = format!("HTTP/1.1 302 Found\r\nLocation: http://{addr}/hop/{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", n + 1);
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        let error =
            get_following_redirects(&format!("http://{addr}/hop/1"), &[], "bytes=0-0", 5, None)
                .unwrap_err();
        assert!(format!("{error}").contains("maximum redirect hops"));
        assert_eq!(hits.load(Ordering::SeqCst), 6);
    }
    #[test]
    fn non_http_scheme_location_is_refused() {
        assert!(resolve_redirect("http://example.test/", "ftp://example.test/a").is_none());
    }
    #[test]
    fn authorization_is_not_forwarded_to_a_different_host() {
        let (target, seen) = target_server("", "", false);
        let target_port = target.split(':').last().unwrap().split('/').next().unwrap();
        let base = redirect_server(format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{target_port}/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
        let headers = vec![
            ("User-Agent".into(), "fixture-agent".into()),
            ("Authorization".into(), "fixture-secret".into()),
            ("Proxy-Authorization".into(), "fixture-proxy-secret".into()),
            ("Cookie".into(), "fixture-cookie=value".into()),
            ("Cookie2".into(), "fixture-cookie2=value".into()),
        ];
        let (response, _) =
            get_following_redirects(&format!("{base}/start"), &headers, "bytes=0-0", 5, None)
                .unwrap();
        assert_eq!(response.status(), 206);
        let request = seen.lock().unwrap().join("\n").to_ascii_lowercase();
        assert!(request.contains("user-agent: fixture-agent"), "{request}");
        assert!(request.contains("range: bytes=0-0"), "{request}");
        assert!(!request.contains("authorization:"), "{request}");
        assert!(!request.contains("proxy-authorization:"), "{request}");
        assert!(!request.contains("cookie:"), "{request}");
        assert!(!request.contains("cookie2:"), "{request}");
    }
    #[test]
    fn redirect_same_host_different_port_drops_credentials() {
        let (target, seen) = target_server("", "", false);
        let host_port = target
            .strip_prefix("http://127.0.0.1:")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let base = redirect_server(format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{host_port}/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
        let headers = vec![
            ("Authorization".into(), "secret".into()),
            ("Proxy-Authorization".into(), "proxy-secret".into()),
            ("Cookie".into(), "a=b".into()),
            ("Cookie2".into(), "b=c".into()),
            ("User-Agent".into(), "fixture-agent".into()),
        ];
        let _ = get_following_redirects(&format!("{base}/start"), &headers, "bytes=0-0", 5, None)
            .unwrap();
        let request = seen.lock().unwrap().join("\n").to_ascii_lowercase();
        assert!(!request.contains("authorization:"), "{request}");
        assert!(!request.contains("proxy-authorization:"), "{request}");
        assert!(!request.contains("cookie:"), "{request}");
        assert!(!request.contains("cookie2:"), "{request}");
        assert!(request.contains("user-agent: fixture-agent"), "{request}");
        assert!(request.contains("range: bytes=0-0"), "{request}");
    }

    #[test]
    fn credentials_stay_stripped_after_redirecting_back_to_original_origin() {
        use std::io::{Read as _, Write as _};
        let a = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a_addr = a.local_addr().unwrap();
        let b = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let b_addr = b.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let saved = seen.clone();
        std::thread::spawn(move || {
            for (index, incoming) in a.incoming().take(2).enumerate() {
                let mut stream = incoming.unwrap();
                let mut buf = [0; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                if index == 0 {
                    let reply = format!("HTTP/1.1 302 Found\r\nLocation: http://{b_addr}/back\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    let _ = stream.write_all(reply.as_bytes());
                } else {
                    *saved.lock().unwrap() = request.lines().map(str::to_owned).collect();
                    let _ = stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx");
                }
            }
        });
        std::thread::spawn(move || {
            if let Some(Ok(mut stream)) = b.incoming().next() {
                let mut buf = [0; 4096];
                let _ = stream.read(&mut buf);
                let reply = format!("HTTP/1.1 302 Found\r\nLocation: http://{a_addr}/again\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        let headers = vec![
            ("Authorization".into(), "fixture-secret".into()),
            ("Proxy-Authorization".into(), "fixture-proxy-secret".into()),
            ("Cookie".into(), "fixture-cookie=value".into()),
            ("Cookie2".into(), "fixture-cookie2=value".into()),
        ];
        let (response, _) = get_following_redirects(
            &format!("http://{a_addr}/start"),
            &headers,
            "bytes=0-0",
            5,
            None,
        )
        .unwrap();
        assert_eq!(response.status(), 206);
        let request = seen.lock().unwrap().join("\n");
        assert!(!request.contains("authorization:"), "{request}");
        assert!(!request.contains("proxy-authorization:"), "{request}");
        assert!(!request.contains("cookie:"), "{request}");
        assert!(!request.contains("cookie2:"), "{request}");
    }

    #[test]
    fn redirect_to_self_is_detected_before_hop_limit() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0; 4096];
                let _ = stream.read(&mut buf);
                server_hits.fetch_add(1, Ordering::SeqCst);
                let text = String::from_utf8_lossy(&buf).to_string();
                let path = text
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let destination = "/self";
                let reply = format!("HTTP/1.1 302 Found\r\nLocation: http://{addr}{destination}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        let error =
            get_following_redirects(&format!("http://{addr}/start"), &[], "bytes=0-0", 5, None)
                .unwrap_err();
        assert!(format!("{error}").contains("redirect loop"));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn without_the_headers_the_target_answers_403() {
        let (target, _) = target_server("", "", false);
        match get_following_redirects(&target, &[], "bytes=0-0", 0, None) {
            Err(ureq::Error::Status(403, _)) => {}
            other => panic!("expected HTTP 403, got {other:?}"),
        }
    }

    #[test]
    fn http_403_probe_failure_is_classified_as_stale_url() {
        let (url, _) = probe_server(1, 403);
        let error = probe_len_detail(&url, &[]).unwrap_err();
        assert!(is_stale_probe_url(&error));
        let (url, _) = probe_server(1, 404);
        let error = probe_len_detail(&url, &[]).unwrap_err();
        assert!(!is_stale_probe_url(&error));
        let error = ProbeError {
            message: "transport failed with 403 in diagnostic".into(),
            transient: true,
            status: None,
            sent_jar_cookie: false,
        };
        assert!(!is_stale_probe_url(&error));
    }

    #[test]
    fn probe_403_event_records_request_shape_without_values() {
        let (url, _) = probe_server(2, 403);
        let (replacement, _) = probe_server(2, 403);
        let json = |url: &str| {
            format!(
                r#"cat <<'EOF'
{{"duration":10.0,"height":360,"requested_formats":[{{"format_id":"135","url":"{url}?secret-path=opaque","protocol":"http","vcodec":"avc1","acodec":"none","http_headers":{{"User-Agent":"fixture-agent-xyz","Cookie":"private-cookie-value"}}}},{{"format_id":"140","url":"{url}?secret-path=opaque","protocol":"http","vcodec":"none","acodec":"mp4a","http_headers":{{"User-Agent":"fixture-agent-xyz"}}}}]}}
EOF"#
            )
        };
        let body = format!(
            "if [ -f \"$0.resolve\" ]; then\n{}\nelse\n: > \"$0.resolve\"\n{}\nfi",
            json(&replacement),
            json(&url)
        );
        let r = rig(&body, FFMPEG_OK, None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        let events = r.events("source.probe_403");
        let original = events.iter().find(|e| e["refreshed"] == false).unwrap();
        let refreshed = events.iter().find(|e| e["refreshed"] == true).unwrap();
        for (event, is_refreshed) in [(original, false), (refreshed, true)] {
            assert_eq!(event["attempt"], 1);
            assert!(event["probe_index"].is_number());
            assert_eq!(event["refreshed"], is_refreshed);
            assert!(event["header_names"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == "User-Agent"));
            assert_eq!(event["range_present"], true);
            assert_eq!(event["sent_jar_header"], true);
            assert_eq!(event["request_host"], "127.0.0.1");
            assert!(event.get("redirect_host").is_none());
            assert!(event["format_id"].is_string());
            assert_eq!(event["protocol"], "http");
            assert_eq!(event["has_clen"], false);
        }
        let log = r.log_text();
        for forbidden in [
            "fixture-agent-xyz",
            "private-cookie-value",
            &url,
            "secret-path",
        ] {
            assert!(
                !log.contains(forbidden),
                "sensitive request detail leaked: {forbidden}"
            );
        }
    }

    #[test]
    fn probe_403_event_reports_no_cookie_header_when_format_has_none() {
        let (url, _) = probe_server(2, 403);
        let (replacement, _) = probe_server(2, 403);
        let json = |url: &str| {
            format!(
                r#"cat <<'EOF'
{{"duration":10.0,"height":360,"requested_formats":[{{"format_id":"135","url":"{url}?secret-path=opaque","protocol":"http","vcodec":"avc1","acodec":"none","http_headers":{{"User-Agent":"fixture-agent-xyz"}}}},{{"format_id":"140","url":"{url}?secret-path=opaque","protocol":"http","vcodec":"none","acodec":"mp4a","http_headers":{{"User-Agent":"fixture-agent-xyz"}}}}]}}
EOF"#
            )
        };
        let body = format!(
            "if [ -f \"$0.resolve\" ]; then\n{}\nelse\n: > \"$0.resolve\"\n{}\nfi",
            json(&replacement),
            json(&url)
        );
        let r = rig(&body, FFMPEG_OK, None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        let events = r.events("source.probe_403");
        assert!(events.len() >= 2);
        assert!(events.iter().any(|event| event["refreshed"] == false));
        assert!(events.iter().any(|event| event["refreshed"] == true));
        for event in events {
            assert_eq!(event["sent_jar_header"], false);
        }
    }

    #[test]
    fn probe_403_event_survives_log_scrub() {
        let (url, _) = probe_server(1, 403);
        let r = rig(&ytdlp_json(&url, false), FFMPEG_OK, None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        let event = r.events("source.probe_403").remove(0);
        assert_eq!(event["range_present"], true);
        assert_eq!(event["sent_jar_header"], false);
        let exported = r.core.logs(1000).to_string();
        assert!(exported.contains("range_present"));
        assert!(exported.contains("sent_jar_header"));
    }

    #[test]
    fn a_403_length_probe_refreshes_once_and_probes_the_new_url() {
        let (url, hits) = probe_server(2, 403);
        let (replacement, replacement_hits) = probe_server(0, 403);
        let body = format!(
            "if [ -f \"$0.resolve\" ]; then\n{json2}\nelse\n: > \"$0.resolve\"\n{json1}\nfi",
            json1 = ytdlp_json(&url, false),
            json2 = ytdlp_json(&replacement, false)
        );
        let ffmpeg = "printf '%s\\n' \"$@\" > \"$0.args\"\nfor a in \"$@\"; do case \"$a\" in http://127.0.0.1:*/s/*) :;; esac; done\necho out_time_us=1000000\nfor a in \"$@\"; do case \"$a\" in *index.m3u8) idx=\"$a\";; *.partial.mp4) out=\"$a\";; esac; done\nprintf '#EXTM3U\\n#EXTINF:3.0,\\nseg_00000.m4s\\n#EXTINF:3.0,\\nseg_00001.m4s\\n#EXT-X-ENDLIST\\n' > \"$idx\"\necho data > \"$out\"";
        let r = rig(&body, ffmpeg, None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert_eq!(phase(&job), "done", "{}", r.log_text());
        assert_eq!(
            r.ytdlp_calls(),
            2,
            "the refreshed format set is reused by both stream probes"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "original video and audio streams must both receive 403"
        );
        assert_eq!(replacement_hits.load(Ordering::SeqCst), 2, "replacement video and audio streams are each length-probed once; the fake ffmpeg does not fetch");
        let args = std::fs::read_to_string(r.bin.path().join("ffmpeg.args")).unwrap();
        assert_eq!(
            args.matches("http://127.0.0.1:").count(),
            2,
            "ffmpeg inputs: {args}"
        );
        assert!(
            !args.contains(&url) && !args.contains(&replacement),
            "source URLs must not appear directly in ffmpeg arguments: {args}"
        );
    }

    #[test]
    fn a_cancelled_403_refresh_stays_cancelled() {
        let (url, hits) = probe_server(1, 403);
        let body = format!("if [ -f \"$0.resolve\" ]; then\nwhile :; do sleep 1; done\nelse\n: > \"$0.resolve\"\n{json}\nfi", json=ytdlp_json(&url, false));
        let r = rig(&body, FFMPEG_OK, None);
        let job = r.core.start_stream(ID, false).unwrap();
        let started = Instant::now();
        while hits.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        r.core.cancel(&job.state.lock().unwrap().entry_id).unwrap();
        wait_terminal(&job);
        assert_eq!(phase(&job), "canceled");
        assert_eq!(r.events("stream.failed").len(), 0);
    }

    #[test]
    fn a_403_refresh_rejects_a_different_quality_stream() {
        let (url, hits) = probe_server(2, 403);
        let (replacement, replacement_hits) = probe_server(0, 403);
        let body = format!("if [ -f \"$0.resolve\" ]; then\n{json2}\nelse\n: > \"$0.resolve\"\n{json1}\nfi", json1=ytdlp_json(&url, false), json2=format!("cat <<'EOF'\n{{\"duration\":10.0,\"height\":720,\"requested_formats\":[{{\"format_id\":\"136\",\"url\":\"{replacement}\",\"protocol\":\"http\",\"filesize\":1000,\"vcodec\":\"avc1\",\"acodec\":\"none\"}},{{\"format_id\":\"141\",\"url\":\"{replacement}\",\"protocol\":\"http\",\"filesize\":1000,\"vcodec\":\"none\",\"acodec\":\"mp4a\"}}]}}\nEOF"));
        let r = rig(&body, FFMPEG_OK, None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        wait_for("length probe retry event", || {
            !r.events("stream.retrying").is_empty()
        });
        let retry = r.events("stream.retrying").remove(0);
        assert_eq!(retry["reason"], "length_probe_failed", "{}", r.log_text());
        assert_eq!(
            retry["error"],
            "stream URL refresh returned no matching stream after HTTP 403",
            "{}",
            r.log_text()
        );
        // Video is probed first; its 403 refresh fails to find format 135, before audio is probed.
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "only the original video stream is probed before refresh fails; log: {}",
            r.log_text()
        );
        assert_eq!(
            replacement_hits.load(Ordering::SeqCst),
            0,
            "must not probe a different-quality replacement in attempt 1; log: {}",
            r.log_text()
        );
        wait_terminal(&job);
        assert_eq!(
            phase(&job),
            "done",
            "the independent retry may resolve a usable stream; log: {}",
            r.log_text()
        );
    }

    #[test]
    fn a_transient_length_probe_failure_is_retried_with_backoff_then_the_stream_starts() {
        let (url, hits) = probe_server(2, 503);
        let r = rig(&ytdlp_json(&url, false), FFMPEG_OK, None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert_eq!(phase(&job), "done", "{:?}", job.state.lock().unwrap().error);
        assert_eq!(r.events("source.probe_retry").len(), 2);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            4,
            "two failed probes, then one per stream"
        );
        assert_eq!(r.ytdlp_calls(), 1, "no re-resolve was needed");
        assert!(r.events("stream.failed").is_empty());
        for e in [
            "stream.start",
            "stream.admitted",
            "source.resolved",
            "first_bytes",
            "first_segment",
            "stream.cached",
        ] {
            assert_eq!(r.events(e).len(), 1, "{e}");
        }
        assert_eq!(
            r.core
                .video
                .get_entry(&job.state.lock().unwrap().entry_id)
                .unwrap()
                .unwrap()
                .status,
            STATUS_COMPLETE
        );
    }

    #[test]
    fn a_persistent_probe_failure_re_resolves_once_then_fails_as_length_probe_failed() {
        let (url, hits) = probe_server(usize::MAX, 503);
        let r = rig(&ytdlp_json(&url, false), FFMPEG_OK, None);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        let s = job.state.lock().unwrap().clone();
        assert_eq!(
            (
                s.phase.as_str(),
                s.reason.as_deref(),
                s.retryable,
                s.attempt
            ),
            ("failed", Some("length_probe_failed"), true, 2)
        );
        assert_eq!(r.ytdlp_calls(), 2, "fresh URLs for the second attempt");
        assert_eq!(hits.load(Ordering::SeqCst), 6, "3 probes per attempt");
        assert_eq!(r.events("stream.retrying").len(), 1);
        let log = r.log_text();
        assert!(!log.contains("127.0.0.1"), "the host must not be logged");
        assert_eq!(
            r.events("stream.failed").len(),
            1,
            "retries are not failures"
        );
    }

    #[test]
    fn a_permanent_probe_error_is_not_retried_on_the_same_url() {
        let (url, hits) = probe_server(usize::MAX, 404);
        let r = rig(&ytdlp_json(&url, false), FFMPEG_OK, None);
        r.core.streams.tuning.lock().unwrap().max_attempts = 1;
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            job.state.lock().unwrap().reason.as_deref(),
            Some("length_probe_failed")
        );
    }

    #[test]
    fn deliberate_cancellation_is_logged_as_cancelled_never_as_failed() {
        let r = rig(&ytdlp_json("http://127.0.0.1:9/v", true), FFMPEG_HANG, None);
        r.core.streams.tuning.lock().unwrap().no_first_bytes_timeout = Duration::from_secs(60);
        let job = r.core.start_stream(ID, false).unwrap();
        wait_for("caching", || phase(&job) == "caching");
        let entry = job.state.lock().unwrap().entry_id.clone();
        r.core.cancel(&entry).unwrap();
        wait_terminal(&job);
        assert_eq!(phase(&job), "canceled");
        assert!(r.events("stream.failed").is_empty());
        let c = r.events("stream.cancelled");
        assert_eq!(
            (c.len(), c[0]["cause"].as_str()),
            (1, Some("user")),
            "{c:?}"
        );
        assert_eq!(
            r.core.video.get_entry(&entry).unwrap().unwrap().status,
            STATUS_CANCELED
        );
        assert_eq!(r.core.watch_status(ID)["playback"]["reason"], "cancelled");
        // Shutdown is a cancellation too.
        let r2 = rig(&ytdlp_json("http://127.0.0.1:9/v", true), FFMPEG_HANG, None);
        r2.core
            .streams
            .tuning
            .lock()
            .unwrap()
            .no_first_bytes_timeout = Duration::from_secs(60);
        let job2 = r2.core.start_stream(ID, false).unwrap();
        wait_for("caching", || phase(&job2) == "caching");
        r2.core.shutdown();
        wait_terminal(&job2);
        assert_eq!(r2.events("stream.cancelled")[0]["cause"], "shutdown");
        assert!(r2.events("stream.failed").is_empty());
    }

    #[test]
    fn switching_the_source_stops_the_old_job_as_a_cancellation_and_starts_one_new_job() {
        let r = rig(&ytdlp_json("http://127.0.0.1:9/v", true), FFMPEG_HANG, None);
        r.core.streams.tuning.lock().unwrap().no_first_bytes_timeout = Duration::from_secs(60);
        let video = r.core.start_stream(ID, false).unwrap();
        wait_for("caching", || phase(&video) == "caching");
        let audio = r.core.start_stream(ID, true).unwrap();
        assert!(!Arc::ptr_eq(&video, &audio));
        assert_eq!(
            phase(&video),
            "canceled",
            "the old attempt was fully stopped before the new one started"
        );
        assert!(matches!(
            phase(&audio).as_str(),
            "resolving" | "starting" | "caching"
        ));
        assert_eq!(r.events("stream.cancelled")[0]["cause"], "source_switch");
        assert!(r.events("stream.failed").is_empty());
        assert_eq!(r.core.running_count(), 1);
        r.core.shutdown();
    }

    #[test]
    fn reopening_while_an_attempt_is_stopping_waits_and_gets_a_fresh_live_job() {
        let r = rig(&ytdlp_json("http://127.0.0.1:9/v", true), FFMPEG_HANG, None);
        r.core.streams.tuning.lock().unwrap().no_first_bytes_timeout = Duration::from_secs(60);
        let first = r.core.start_stream(ID, false).unwrap();
        wait_for("caching", || phase(&first) == "caching");
        let entry = first.state.lock().unwrap().entry_id.clone();
        r.core.cancel(&entry).unwrap();
        let second = r.core.start_stream(ID, false).unwrap();
        assert!(
            !Arc::ptr_eq(&first, &second),
            "a job that is being stopped must not be handed out"
        );
        assert!(
            matches!(
                phase(&second).as_str(),
                "resolving" | "starting" | "caching"
            ),
            "{}",
            phase(&second)
        );
        assert_eq!(r.core.running_count(), 1);
        wait_for("second caching", || phase(&second) == "caching");
        assert_eq!(
            r.core.running_count(),
            1,
            "the old thread must not have removed the new registration"
        );
        assert!(r.core.is_running(&entry));
        r.core.shutdown();
    }

    #[test]
    fn web_busy_refusal_survives_the_stopping_job_becoming_canceled() {
        let r = rig("exit 1", FFMPEG_OK, None);
        r.core.streams.tuning.lock().unwrap().stop_wait = Duration::ZERO;
        let id = "tt_123456789012345";
        let entry = entry_id(id, "360");
        let job = Arc::new(StreamJob {
            video_id: id.into(),
            hls_dir: r.core.paths.cache_dir.join("stopping"),
            state: Mutex::new(StreamState {
                job_id: 1,
                phase: "caching".into(),
                entry_id: entry.clone(),
                ..StreamState::default()
            }),
        });
        r.core
            .streams
            .jobs
            .lock()
            .unwrap()
            .insert(id.into(), job.clone());
        // Control the transition explicitly instead of racing a real worker.
        r.core.running.lock().unwrap().insert(
            entry.clone(),
            Arc::new(RunningJob {
                cancel: true.into(),
                started_at: r.core.now(),
            }),
        );
        let opened = r.core.watch_open_for_web(id, false).unwrap();
        assert_eq!(
            opened["playback"]["phase"], "caching",
            "do not mask a live job"
        );
        {
            let mut state = job.state.lock().unwrap();
            state.phase = "canceled".into();
            state.reason = Some("canceled".into());
        }
        r.core.running.lock().unwrap().remove(&entry);
        let polled = r.core.watch_status_for_web(id);
        assert_eq!(polled["playback"]["reason"], "busy");
        assert_eq!(polled["playback"]["retryable"], true);
        assert_eq!(r.core.watch_status(id)["playback"]["reason"], "canceled");
    }

    #[test]
    fn concurrent_opens_and_retries_yield_exactly_one_active_job() {
        let r = rig(&ytdlp_json("http://127.0.0.1:9/v", true), FFMPEG_HANG, None);
        r.core.streams.tuning.lock().unwrap().no_first_bytes_timeout = Duration::from_secs(60);
        let jobs: Vec<Arc<StreamJob>> = (0..8)
            .map(|_| {
                let core = r.core.clone();
                std::thread::spawn(move || core.start_stream(ID, false).unwrap())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        assert!(
            jobs.iter().all(|j| Arc::ptr_eq(j, &jobs[0])),
            "every open joins the same job"
        );
        wait_for("caching", || phase(&jobs[0]) == "caching");
        assert_eq!(r.ytdlp_calls(), 1);
        assert_eq!(
            (r.core.running_count(), r.events("stream.start").len()),
            (1, 1)
        );
        r.core.shutdown();
    }

    #[test]
    fn retrying_a_failed_stream_from_many_threads_starts_one_new_job() {
        let r = rig(&format!("[ \"$(wc -l < \"$0.calls\")\" -le 1 ] && {{ echo 'ERROR: Video unavailable' >&2; exit 1; }}\n{}", ytdlp_json("http://127.0.0.1:9/v", true)), FFMPEG_HANG, None);
        r.core.streams.tuning.lock().unwrap().no_first_bytes_timeout = Duration::from_secs(60);
        let first = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&first);
        assert_eq!(phase(&first), "failed");
        let jobs: Vec<Arc<StreamJob>> = (0..6)
            .map(|_| {
                let core = r.core.clone();
                std::thread::spawn(move || core.start_stream(ID, false).unwrap())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        assert!(!Arc::ptr_eq(&jobs[0], &first));
        assert!(jobs.iter().all(|j| Arc::ptr_eq(j, &jobs[0])));
        wait_for("caching", || phase(&jobs[0]) == "caching");
        assert_eq!((r.ytdlp_calls(), r.core.running_count()), (2, 1));
        r.core.shutdown();
    }

    #[test]
    fn a_failed_attempt_keeps_other_copies_and_the_users_protection() {
        let r = rig(
            &format!("echo 'ERROR: Video unavailable' >&2\nexit 1"),
            FFMPEG_OK,
            None,
        );
        // A finished copy of the same video in another variant, and a protected failed row for this one.
        let other = r.core.paths.video_dir.join(format!("{ID}.audio.mp4"));
        std::fs::write(&other, vec![1u8; 64]).unwrap();
        let mut done = EntryRow::new(ID, "audio", "audio", "manual", 1);
        done.status = STATUS_COMPLETE.into();
        done.file_path = Some(other.display().to_string());
        done.size_bytes = 64;
        r.core.video.insert_entry(&done).unwrap();
        let variant = variant_for_height(r.core.video.settings().watch_height)
            .as_str()
            .to_string();
        assert_ne!(variant, "audio");
        let mut failed = EntryRow::new(ID, &variant, &variant, "manual", 1);
        failed.status = STATUS_FAILED.into();
        failed.protected = true;
        r.core.video.insert_entry(&failed).unwrap();
        let job = r.core.start_stream(ID, false).unwrap();
        wait_terminal(&job);
        assert!(
            other.exists()
                && r.core
                    .video
                    .get_entry(&format!("{ID}.audio"))
                    .unwrap()
                    .unwrap()
                    .is_complete()
        );
        let row = r
            .core
            .video
            .get_entry(&format!("{ID}.{variant}"))
            .unwrap()
            .unwrap();
        assert!(row.protected, "restarting must not drop the library flag");
        assert_eq!(row.status, STATUS_FAILED);
    }

    #[test]
    fn a_finished_copy_is_never_replaced_by_a_new_stream() {
        let r = rig("exit 1", FFMPEG_OK, None);
        let variant = variant_for_height(r.core.video.settings().watch_height)
            .as_str()
            .to_string();
        let path = r.core.paths.video_dir.join(format!("{ID}.{variant}.mp4"));
        std::fs::write(&path, b"whole").unwrap();
        let mut done = EntryRow::new(ID, &variant, &variant, "manual", 1);
        done.status = STATUS_COMPLETE.into();
        done.file_path = Some(path.display().to_string());
        r.core.video.insert_entry(&done).unwrap();
        assert!(r.core.start_stream(ID, false).is_err());
        assert!(
            path.exists()
                && r.core
                    .video
                    .get_entry(&done.id)
                    .unwrap()
                    .unwrap()
                    .is_complete()
        );
    }

    /// A background download that runs until it is canceled.
    struct Endless(AtomicUsize);
    impl Runner for Endless {
        fn run(
            &self,
            _: &JobSpec,
            _: &mut dyn FnMut(Event),
            cancel: &AtomicBool,
        ) -> std::result::Result<(), String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            while !cancel.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err("canceled".into())
        }
    }

    #[test]
    fn web_watch_does_not_replace_a_download_that_completes_during_admission() {
        use std::sync::mpsc;

        struct FinishingDownload(Mutex<mpsc::Receiver<()>>);
        impl Runner for FinishingDownload {
            fn run(
                &self,
                spec: &JobSpec,
                events: &mut dyn FnMut(Event),
                _: &AtomicBool,
            ) -> std::result::Result<(), String> {
                // Publish the final path before completion so eligibility hinges on status, not a path change.
                events(Event::Info {
                    format_id: "single".into(),
                    height: Some(360),
                    ext: "mp4".into(),
                    expected_bytes: Some(8),
                });
                self.0
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .map_err(|e| e.to_string())?;
                let path = spec.out_dir.join(format!("{}.mp4", spec.entry_id));
                std::fs::write(&path, b"complete").map_err(|e| e.to_string())?;
                events(Event::Done {
                    height: Some(360),
                    ext: "mp4".into(),
                    path: path.display().to_string(),
                });
                Ok(())
            }
        }

        // TikTok watch metadata is supplied by capture; do not launch a metadata worker.
        let id = "tt_123456789012345";
        let (finish, gate) = mpsc::channel();
        let r = rig(
            "exit 1",
            FFMPEG_OK,
            Some(Arc::new(FinishingDownload(Mutex::new(gate)))),
        );
        let core = &r.core;
        let mut settings = core.video.settings();
        settings.watch_height = 360;
        settings.min_free_bytes = 0;
        core.video.put_settings(&settings).unwrap();
        let mut row = EntryRow::new(id, "360", "360", "manual", core.now());
        row.protected = true;
        core.video.insert_entry(&row).unwrap();
        core.start_queued();
        let path = core.paths.library_dir.join(format!("{}.mp4", row.id));
        wait_for("regular worker to publish its output path", || {
            let incumbent = core.video.get_entry(&row.id).unwrap().unwrap();
            incumbent.status == STATUS_DOWNLOADING
                && incumbent.file_path.as_deref() == path.to_str()
        });

        // Let the regular worker complete and release its claim after Watch has
        // checked the incumbent but before Watch tries to replace the row.
        let weak = Arc::downgrade(core);
        let entry = row.id.clone();
        *core.streams.before_web_claim.lock().unwrap() = Some(Box::new(move || {
            let core = weak.upgrade().unwrap();
            assert!(core.is_running(&entry));
            finish.send(()).unwrap();
            wait_for("regular worker to release its claim", || {
                !core.is_running(&entry)
            });
            assert!(core.video.get_entry(&entry).unwrap().unwrap().is_complete());
        }));
        let opened = core.watch_open_for_web(id, false).unwrap();
        let playback = &opened["playback"];
        assert_eq!(playback["state"], "cached");
        assert_eq!(playback["kind"], "file");
        assert_eq!(playback["entry_id"].as_str(), Some(row.id.as_str()));
        assert_eq!(playback["ready"], true);
        let saved = core.video.get_entry(&row.id).unwrap().unwrap();
        assert!(saved.is_complete() && saved.protected);
        assert_eq!(saved.file_path.as_deref(), path.to_str());
        assert_eq!(std::fs::read(path).unwrap().as_slice(), b"complete");
        assert!(core.stream_job(id).is_none());
        assert_eq!(core.running_count(), 0);
        assert_eq!(r.ytdlp_calls(), 0);
    }

    #[test]
    fn web_watch_write_failure_does_not_preempt_a_speculative_download() {
        let runner = Arc::new(Endless(AtomicUsize::new(0)));
        let r = rig("exit 1", FFMPEG_OK, Some(runner.clone()));
        let core = &r.core;
        let mut settings = core.video.settings();
        settings.download_concurrency = 1;
        settings.auto_prefetch = true;
        settings.min_free_bytes = 0;
        core.video.put_settings(&settings).unwrap();
        let speculative = EntryRow::new("bbbbbbbbbbb", "360", "360", "prefetch", core.now());
        core.video.insert_entry(&speculative).unwrap();
        core.start_queued();
        wait_for("speculative download running", || {
            runner.0.load(Ordering::SeqCst) == 1
        });
        let worker = core
            .running
            .lock()
            .unwrap()
            .get(&speculative.id)
            .unwrap()
            .clone();
        let partial = core
            .paths
            .video_dir
            .join(format!("{}.mp4.part", speculative.id));
        std::fs::write(&partial, b"partial").unwrap();

        let id = "tt_123456789012345";
        let db = rusqlite::Connection::open(core.paths.db_dir.join("video.sqlite")).unwrap();
        db.execute_batch(&format!(
            "CREATE TRIGGER reject_watch_entry BEFORE INSERT ON entries WHEN NEW.video_id = '{id}'
             BEGIN SELECT RAISE(ABORT, 'entry write blocked'); END;"
        ))
        .unwrap();
        let opened = core.watch_open_for_web(id, true).unwrap();
        let canceled = worker.cancel.load(Ordering::SeqCst);
        let running = core.is_running(&speculative.id);
        let row = core.video.get_entry(&speculative.id).unwrap().unwrap();
        let partial_exists = partial.exists();
        core.shutdown();
        wait_for("speculative download shutdown", || {
            !core.is_running(&speculative.id)
        });

        assert_eq!(opened["playback"]["state"], "error");
        assert!(opened["playback"]["error"]
            .as_str()
            .is_some_and(|s| s.contains("entry write blocked")));
        assert!(core.stream_job(id).is_none());
        assert!(
            !canceled && running,
            "a refused Watch must leave the speculative worker running"
        );
        assert_eq!(
            row.status, STATUS_DOWNLOADING,
            "the speculative entry must not be requeued"
        );
        assert!(
            partial_exists,
            "the worker's partial output must survive the refused Watch"
        );
        assert!(r.events("download.preempted").is_empty());
    }

    #[test]
    fn explicit_playback_preempts_speculative_prefetch_when_slots_are_saturated() {
        let runner = Arc::new(Endless(AtomicUsize::new(0)));
        let r = rig(
            &ytdlp_json("http://127.0.0.1:9/v", true),
            FFMPEG_HANG,
            Some(runner.clone()),
        );
        r.core.streams.tuning.lock().unwrap().no_first_bytes_timeout = Duration::from_secs(60);
        let mut s = r.core.video.settings();
        s.download_concurrency = 2;
        s.auto_prefetch = true;
        r.core.video.put_settings(&s).unwrap();
        for (i, (video, origin)) in [("bbbbbbbbbbb", "prefetch"), ("ccccccccccc", "manual")]
            .into_iter()
            .enumerate()
        {
            let mut e = EntryRow::new(video, "360", "360", origin, 10 + i as i64);
            e.status = STATUS_QUEUED.into();
            r.core.video.insert_entry(&e).unwrap();
        }
        r.core.start_queued();
        wait_for("both downloads running", || {
            runner.0.load(Ordering::SeqCst) == 2
        });
        assert_eq!(r.core.running_count(), 2, "saturated");
        let job = r.core.start_stream(ID, false).unwrap();
        wait_for("caching", || phase(&job) == "caching");
        // The speculative download went back to the queue; the user's manual one kept running.
        wait_for("prefetch requeued", || {
            r.core
                .video
                .get_entry("bbbbbbbbbbb.360")
                .unwrap()
                .unwrap()
                .status
                == STATUS_QUEUED
        });
        assert_eq!(
            r.core
                .video
                .get_entry("ccccccccccc.360")
                .unwrap()
                .unwrap()
                .status,
            STATUS_DOWNLOADING
        );
        assert_eq!(r.events("stream.start")[0]["preempted_background"], 1);
        assert_eq!(r.events("download.preempted").len(), 1);
        assert!(r
            .core
            .is_running(&format!("{ID}.{}", job.state.lock().unwrap().variant)));
        // The preempted download must not sneak back in while the slots are still full.
        r.core.start_queued();
        assert_eq!(
            r.core
                .video
                .get_entry("bbbbbbbbbbb.360")
                .unwrap()
                .unwrap()
                .status,
            STATUS_QUEUED
        );
        r.core.shutdown();
    }

    #[test]
    fn failed_disk_admission_keeps_the_previous_entry_and_does_not_preempt_downloads() {
        check_disk_refusal(false);
        check_disk_refusal(true);
    }

    fn check_disk_refusal(web: bool) {
        let runner = Arc::new(Endless(AtomicUsize::new(0)));
        let r = rig(
            &ytdlp_json("http://127.0.0.1:9/v", true),
            FFMPEG_HANG,
            Some(runner.clone()),
        );
        let mut s = r.core.video.settings();
        s.download_concurrency = 1;
        s.auto_prefetch = true;
        r.core.video.put_settings(&s).unwrap();
        let mut e = EntryRow::new("bbbbbbbbbbb", "360", "360", "prefetch", 10);
        e.status = STATUS_QUEUED.into();
        r.core.video.insert_entry(&e).unwrap();
        r.core.start_queued();
        wait_for("download running", || runner.0.load(Ordering::SeqCst) == 1);
        let variant = variant_for_height(s.watch_height).as_str().to_string();
        let mut failed = EntryRow::new(ID, &variant, &variant, "manual", 1);
        failed.status = STATUS_FAILED.into();
        failed.protected = true;
        r.core.video.insert_entry(&failed).unwrap();
        s.min_free_bytes = 1 << 60;
        r.core.video.put_settings(&s).unwrap();
        let now = r.core.now();
        for kind in [crate::content::KIND_META, crate::content::KIND_COMMENTS] {
            r.core
                .content
                .put_json(kind, ID, &json!({}), Some(60_000), now)
                .unwrap();
        }
        let status = if web {
            r.core.watch_open_for_web(ID, false)
        } else {
            r.core.watch_open(ID, false)
        }
        .unwrap();
        assert_eq!(status["playback"]["reason"], "disk_space", "web={web}");
        assert_eq!(status["playback"]["retryable"], true, "web={web}");
        assert_eq!(
            r.core.stream_job(ID).is_none(),
            web,
            "only native registers the failed job"
        );
        assert!(
            r.events("download.preempted").is_empty(),
            "a refused start must not stop other downloads"
        );
        assert_eq!(
            r.core
                .video
                .get_entry("bbbbbbbbbbb.360")
                .unwrap()
                .unwrap()
                .status,
            STATUS_DOWNLOADING
        );
        let download = r
            .core
            .running
            .lock()
            .unwrap()
            .get("bbbbbbbbbbb.360")
            .cloned()
            .expect("the download keeps running");
        assert!(
            !download.cancel.load(Ordering::SeqCst),
            "the download was not asked to stop"
        );
        let row = r
            .core
            .video
            .get_entry(&format!("{ID}.{variant}"))
            .unwrap()
            .expect("the previous entry survives a refused start");
        assert!(row.protected, "and keeps the library flag");
        assert_eq!(
            row.origin, failed.origin,
            "the protected row was not replaced"
        );
        r.core.shutdown();
    }

    #[test]
    fn disk_admission_rejections_only_retain_bounded_start_errors() {
        let r = rig("exit 1", FFMPEG_OK, None);
        let mut settings = r.core.video.settings();
        settings.min_free_bytes = 1 << 60;
        settings.max_disk_bytes = 250_000_000;
        r.core.video.put_settings(&settings).unwrap();
        // TikTok watch metadata is supplied by capture; these opens use no network.
        for n in 0..MAX_START_ERRORS + 22 {
            let id = format!("tt_{n:015}");
            let status = r.core.watch_open_for_web(&id, false).unwrap();
            assert_eq!(status["playback"]["reason"], "disk_space");
            assert_eq!(
                r.core.watch_status_for_web(&id)["playback"]["reason"],
                "disk_space"
            );
        }
        assert_eq!(r.core.web_start_error_count(), MAX_START_ERRORS);
        assert!(r.core.streams.jobs.lock().unwrap().is_empty());
        assert!(r.core.video.list_entries().unwrap().is_empty());
        assert_eq!(r.ytdlp_calls(), 0);
    }

    #[test]
    fn native_watch_keeps_loading_and_failed_hls_shapes_on_disk_rejection() {
        let r = rig("exit 1", FFMPEG_OK, None);
        let core = &r.core;
        let mut settings = core.video.settings();
        settings.min_free_bytes = 1 << 60;
        core.video.put_settings(&settings).unwrap();
        // Metadata for TikTok comes only from capture, not a worker.
        let id = "tt_123456789012345";
        let idle = json!({
            "video_id": id, "meta_state": "loading", "meta_error": null,
            "comments_loading": false, "comments_failed": false, "comments_cached": false,
            "comments_count": 0, "comments_revision": null,
            "has_more_comments": false,
            "playback": {"state": "none", "ready": false},
            "completion_policy": core.completion_policy(id),
        });
        assert!(
            core.watch_status(id) == idle,
            "native Watch idle shape changed"
        );
        let opened = core.watch_open(id, true).unwrap();
        let playback = &opened["playback"];
        let expected_url = format!("/h/{}/{id}.audio/index.m3u8", core.token());
        // Do not include the native URL in assertion output.
        assert!(
            playback["url_path"].as_str() == Some(expected_url.as_str()),
            "wrong native HLS path"
        );
        assert!(playback["error"]
            .as_str()
            .is_some_and(|s| s.starts_with("not enough disk:")));
        assert!(playback["started_ms"].as_i64().is_some());
        let mut expected = idle;
        expected["playback"] = json!({
            "state": "error", "phase": "failed", "kind": "hls", "entry_id": format!("{id}.audio"),
            "variant": "audio", "height": null, "ready": false, "progress": 0.0,
            "error": playback["error"], "reason": "disk_space", "retryable": true, "attempt": 1,
            "segments": 0, "duration_seconds": null, "audio_only": true, "url_path": expected_url,
            "started_ms": playback["started_ms"], "start_budget_ms": core.tuning().worst_case_start().as_millis() as u64,
            "first_segment_ms": null, "time_to_first_segment_ms": null,
        });
        assert!(opened == expected, "native watch open shape changed");
        assert!(
            core.watch_status(id) == expected,
            "native watch poll shape changed"
        );
        assert!(
            core.stream_job(id).is_some(),
            "native refusal retains the failed job"
        );
        assert_eq!(core.running_count(), 0, "refusal never starts a pipeline");
        let web_opened = core.watch_open_for_web(id, true).unwrap();
        let web_message = &web_opened["playback"]["error"];
        assert!(web_message
            .as_str()
            .is_some_and(|s| s.contains("not enough disk")));
        let web_error = json!({
            "state": "error", "ready": false, "error": web_message, "reason": "disk_space", "retryable": true,
        });
        assert!(
            web_opened["playback"] == web_error,
            "web disk error shape changed"
        );
        assert!(
            core.watch_status_for_web(id)["playback"] == web_error,
            "web disk poll shape changed"
        );
        for n in 0..=MAX_START_ERRORS {
            core.watch_open_for_web(&format!("tt_{n:015}"), true)
                .unwrap();
        }
        assert!(
            core.watch_status(id) == expected,
            "web error eviction changed native poll shape"
        );
    }

    #[test]
    fn a_cancel_cause_is_only_recorded_for_a_running_entry() {
        let r = rig("exit 1", FFMPEG_OK, None);
        r.core.cancel_with_cause("nothing-running.360", "preempted");
        assert!(r.core.streams.cancel_causes.lock().unwrap().is_empty());
    }

    #[test]
    fn ffmpeg_failures_are_classified_from_the_whole_tail() {
        let tail: Vec<String> = [
            "HTTP error 503 Service Unavailable",
            "Error in the pull function.",
            "",
            "Conversion failed!",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let f = failure_from_ffmpeg_tail(&tail);
        assert_eq!(f.reason, FailureReason::TransportRetryable);
        assert_eq!(f.message, "Conversion failed!");
        assert_eq!(
            failure_from_ffmpeg_tail(&[]).reason,
            FailureReason::HelperExit
        );
    }

    #[test]
    fn opening_without_ready_tools_reports_a_retryable_reason_and_logs_it() {
        let (_d, core) = crate::engine::testutil::test_core(None, None);
        let status = core.watch_open(ID, false).unwrap();
        assert_eq!(
            (
                status["playback"]["state"].as_str(),
                status["playback"]["reason"].as_str(),
                status["playback"]["retryable"].as_bool()
            ),
            (Some("error"), Some("tools_pending"), Some(true))
        );
        let events = core.logs(100)["events"].as_array().unwrap().clone();
        let failed = events
            .iter()
            .find(|e| e["event"] == "stream.failed")
            .unwrap();
        assert_eq!(
            (
                failed["data"]["reason"].as_str(),
                failed["data"]["phase"].as_str()
            ),
            (Some("tools_pending"), Some("admission"))
        );
    }
}
