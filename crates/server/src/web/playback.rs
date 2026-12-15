//! Owner-only projection of Core's device-local playback contract. Never
//! forward a browser-supplied HLS path, directory, source index or token.
use super::{error, WebState};
use axum::{
    body::Body,
    extract::{Query, Request},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use muninn_core::{
    local_playback::{probe_cached_media, CachedMedia},
    model::PlaybackIngest,
    range,
    stream::{read_hls_manifest, MAX_HLS_MANIFEST},
    util::valid_video_id,
    videodb::split_entry_id,
    Core,
};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};
use tokio::io::AsyncReadExt;

const PLAYLIST: &str = "index.m3u8";
const RECORDED_START: &str = "#EXT-X-START:TIME-OFFSET=0,PRECISE=YES";
const PLAYLIST_TYPE: &str = "application/vnd.apple.mpegurl";

pub(super) enum Route<'a> {
    Status(&'a str),
    CommentsRetry(&'a str),
    Media(&'a str, &'a str),
}

pub(super) fn route<'a>(method: &Method, path: &'a str) -> Option<Route<'a>> {
    let path = path.strip_prefix("/api/watch/")?;
    let (id, tail) = path.split_once('/').unwrap_or((path, ""));
    if !valid_video_id(id) {
        return None;
    }
    let read = matches!(*method, Method::GET | Method::HEAD);
    match tail {
        "" if !path.ends_with('/') && (read || *method == Method::POST) => Some(Route::Status(id)),
        "comments/retry" if *method == Method::POST => Some(Route::CommentsRetry(id)),
        "playlist.m3u8" if read => Some(Route::Media(id, PLAYLIST)),
        _ if read => {
            let name = tail.strip_prefix("seg/")?;
            media_name(name).then_some(Route::Media(id, name))
        }
        _ => None,
    }
}

fn media_name(name: &str) -> bool {
    name == "init.mp4"
        || name
            .strip_prefix("seg_")
            .and_then(|n| n.strip_suffix(".m4s"))
            .is_some_and(|n| (1..=10).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

fn entry_for<'a>(id: &str, entry: &'a str) -> Option<&'a str> {
    let (video, Some(_)) = split_entry_id(entry)? else {
        return None;
    };
    (video == id).then_some(entry)
}

/// Nonsecret identity. Include the attempt because an automatic retry also
/// rebuilds the stream's directory. Local windows already have unique paths.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MediaJob {
    Stream(u64, u32),
    Local(u64),
}

impl MediaJob {
    fn parse(query: Option<&str>) -> Option<Self> {
        let job = query?.strip_prefix("job=")?;
        let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        if let Some(job) = job.strip_prefix('l') {
            return if number(job) {
                job.parse().ok().map(Self::Local)
            } else {
                None
            };
        }
        let (job, attempt) = job.strip_prefix('s')?.split_once('.')?;
        if !number(job) || !number(attempt) {
            return None;
        }
        Some(Self::Stream(job.parse().ok()?, attempt.parse().ok()?))
    }

    fn query(self) -> String {
        match self {
            Self::Stream(job, attempt) => format!("job=s{job}.{attempt}"),
            Self::Local(job) => format!("job=l{job}"),
        }
    }

    fn directory(self, core: &Core, id: &str) -> Option<PathBuf> {
        match self {
            Self::Local(job) => {
                let dir = core.local_playback_directory(id, job)?;
                Some(core.paths.cache_dir.join("hls").join(dir))
            }
            Self::Stream(job_id, attempt) => {
                let job = core.stream_job(id)?;
                let state = job.state.lock().unwrap_or_else(|e| e.into_inner());
                entry_for(id, &state.entry_id)?;
                (job.video_id == id
                    && state.job_id == job_id
                    && state.attempt == attempt
                    && matches!(state.phase.as_str(), "caching" | "done"))
                .then(|| job.hls_dir.clone())
            }
        }
    }
}

fn status_job(core: &Core, id: &str, playback: &Value, entry: &str) -> Option<MediaJob> {
    if playback["kind"] != "hls" || playback["state"] == "error" {
        return None;
    }
    if playback["local"] == true {
        let job = MediaJob::Local(playback["job_id"].as_u64()?);
        return job.directory(core, id).map(|_| job);
    }
    let job = core.stream_job(id)?;
    let state = job.state.lock().unwrap_or_else(|e| e.into_inner());
    (job.video_id == id
        && state.entry_id == entry
        && playback["attempt"].as_u64() == Some(u64::from(state.attempt))
        && playback["started_ms"].as_i64() == Some(state.started_ms))
    .then_some(MediaJob::Stream(state.job_id, state.attempt))
}

fn copy_fields(from: &Value, to: &mut Map<String, Value>, scalars: &[&str], labels: &[&str]) {
    for &key in scalars {
        if let Some(value) = from
            .get(key)
            .filter(|v| v.is_number() || v.is_boolean() || v.is_null())
        {
            to.insert(key.into(), value.clone());
        }
    }
    for &key in labels {
        // Core's short status identifiers, never free-form diagnostic text.
        if let Some(value) = from.get(key).filter(|v| {
            v.is_null()
                || v.as_str().is_some_and(|s| {
                    !s.is_empty()
                        && s.len() <= 32
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                })
        }) {
            to.insert(key.into(), value.clone());
        }
    }
}

fn project_status(core: &Core, id: &str, status: &Value) -> Value {
    let mut out = Map::new();
    copy_fields(
        status,
        &mut out,
        &[
            "comments_loading",
            "comments_failed",
            "comments_cached",
            "comments_server_offline",
            "comments_count",
            "has_more_comments",
            "meta_retryable",
        ],
        &["meta_state"],
    );
    out.insert("video_id".into(), json!(id));
    out.insert(
        "meta_error".into(),
        if status["meta_state"] == "error" {
            json!("Could not load video details")
        } else {
            Value::Null
        },
    );
    let mut policy = Map::new();
    copy_fields(
        &status["completion_policy"],
        &mut policy,
        &["completion_percent", "cleanup_delay_seconds"],
        &["action"],
    );
    out.insert("completion_policy".into(), Value::Object(policy));

    let playback = &status["playback"];
    let mut public = Map::new();
    copy_fields(
        playback,
        &mut public,
        &[
            "height",
            "ready",
            "progress",
            "retryable",
            "attempt",
            "segments",
            "duration_seconds",
            "audio_only",
            "started_ms",
            "start_budget_ms",
            "first_segment_ms",
            "time_to_first_segment_ms",
            "local",
            "prepared_seconds",
            "job_id",
            "generation",
            "offset_seconds",
            "prepared_until",
            "window_complete",
            "target_seconds",
        ],
        &["state", "kind", "phase", "variant", "reason", "mode"],
    );
    let entry = playback["entry_id"]
        .as_str()
        .and_then(|entry| entry_for(id, entry));
    if let Some(entry) = entry {
        public.insert("entry_id".into(), json!(entry));
    }
    let url = entry.and_then(|entry| {
        if playback["kind"] == "file" {
            Some(format!("/media/{entry}"))
        } else {
            let job = status_job(core, id, playback, entry)?;
            Some(format!("/api/watch/{id}/playlist.m3u8?{}", job.query()))
        }
    });
    let failed = playback["state"] == "error" || (playback["ready"] == true && url.is_none());
    if failed {
        public.insert("state".into(), json!("error"));
        public.insert("ready".into(), json!(false));
    }
    public.insert(
        "error".into(),
        if failed {
            json!("Playback unavailable")
        } else {
            Value::Null
        },
    );
    if let Some(url) = url {
        public.insert("url_path".into(), json!(url));
    }
    out.insert("playback".into(), Value::Object(public));
    Value::Object(out)
}

// Only accept single-variant fMP4 media playlists produced by our ffmpeg
// commands. Rebuild URI fields; unfamiliar directives (including alternate
// renditions/keys) or absolute/traversing names fail closed, not pass-through.
fn project_playlist(id: &str, job: MediaJob, input: &str) -> Option<String> {
    let mut lines = input.lines();
    if lines.next()? != "#EXTM3U" {
        return None;
    }
    let base = format!("/api/watch/{id}/seg/");
    let query = job.query();
    let mut out = format!("#EXTM3U\n{RECORDED_START}\n");
    for line in lines {
        match line {
            "#EXT-X-PLAYLIST-TYPE:EVENT"
            | "#EXT-X-INDEPENDENT-SEGMENTS"
            | "#EXT-X-DISCONTINUITY"
            | "#EXT-X-ENDLIST" => {
                out.push_str(line);
            }
            "#EXT-X-MAP:URI=\"init.mp4\"" => {
                out.push_str("#EXT-X-MAP:URI=\"");
                out.push_str(&base);
                out.push_str("init.mp4?");
                out.push_str(&query);
                out.push('"');
            }
            _ if line.is_empty() || line.starts_with("#EXT-X-START:") => continue,
            _ if media_name(line) && line != "init.mp4" => {
                out.push_str(&base);
                out.push_str(line);
                out.push('?');
                out.push_str(&query);
            }
            _ => {
                let (tag, value) = line.split_once(':')?;
                match tag {
                    "#EXT-X-VERSION"
                    | "#EXT-X-TARGETDURATION"
                    | "#EXT-X-MEDIA-SEQUENCE"
                    | "#EXT-X-DISCONTINUITY-SEQUENCE"
                        if value.parse::<u64>().is_ok() =>
                    {
                        ()
                    }
                    "#EXTINF"
                        if value.strip_suffix(',').is_some_and(|s| {
                            !s.is_empty()
                                && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                                && s.parse::<f64>().is_ok_and(|n| n.is_finite())
                        }) =>
                    {
                        ()
                    }
                    _ => return None,
                }
                out.push_str(line);
            }
        }
        out.push('\n');
    }
    Some(out)
}

fn playlist_response(text: String, headers: &HeaderMap) -> Response {
    // Byte offsets apply to the projected text, not the longer/shorter inner
    // representation. Use the same single-range parser/resolver as file serving.
    let total = text.len() as u64;
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, PLAYLIST_TYPE)
        .header(header::ACCEPT_RANGES, "bytes");
    let bytes = axum::body::Bytes::from(text);
    let bytes = match headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(range::parse_range)
    {
        None => bytes,
        Some(spec) => match range::resolve(spec, total) {
            Ok((start, end)) => {
                response = response.status(StatusCode::PARTIAL_CONTENT).header(
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total}"),
                );
                bytes.slice(start as usize..=end as usize)
            }
            Err(()) => {
                response = response
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{total}"));
                axum::body::Bytes::new()
            }
        },
    };
    response
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .unwrap()
}

fn retry_after(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::RETRY_AFTER,
        axum::http::HeaderValue::from_static("2"),
    );
    response
}

pub(super) async fn serve(state: &WebState, req: Request) -> Response {
    let Some(route) = route(req.method(), req.uri().path()) else {
        return error(
            StatusCode::NOT_FOUND,
            "operation not exposed by this server",
        );
    };
    let head = req.method() == Method::HEAD;
    let mut response = match route {
        Route::Status(id) => {
            let status = if req.method() == Method::POST {
                let Ok(Query(query)) = Query::<HashMap<String, String>>::try_from_uri(req.uri())
                else {
                    return error(StatusCode::BAD_REQUEST, "Invalid watch query");
                };
                let audio = query.get("audio").is_some_and(|v| v == "1");
                let core = state.core.clone();
                let video_id = id.to_owned();
                match tokio::task::spawn_blocking(move || core.watch_open_for_web(&video_id, audio))
                    .await
                {
                    Ok(Ok(status)) => status,
                    Ok(Err(muninn_core::Error::Conflict(_))) => {
                        return retry_after(error(
                            StatusCode::CONFLICT,
                            "Playback preparation is busy; try again shortly",
                        ))
                    }
                    Ok(Err(muninn_core::Error::BadRequest(_))) => {
                        return error(StatusCode::BAD_REQUEST, "Could not read playback status")
                    }
                    Ok(Err(muninn_core::Error::NotFound(_))) => {
                        return error(StatusCode::NOT_FOUND, "Could not read playback status")
                    }
                    _ => {
                        return error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Could not read playback status",
                        )
                    }
                }
            } else {
                state.core.watch_status_for_web(id)
            };
            let projected = Json(project_status(&state.core, id, &status)).into_response();
            if status["playback"]["reason"] == "busy" {
                retry_after(projected)
            } else {
                projected
            }
        }
        Route::CommentsRetry(_) if state.core.is_offline() => (
            StatusCode::CONFLICT,
            Json(json!({"error": "Comments are unavailable while the server is offline", "reason": "server_offline"})),
        )
            .into_response(),
        Route::CommentsRetry(id) => match state.core.retry_watch_comments_for_web(id) {
            Ok(status) => Json(project_status(&state.core, id, &status)).into_response(),
            Err(_) => retry_after(error(
                StatusCode::CONFLICT,
                "Comments are unavailable; try again shortly",
            )),
        },
        Route::Media(id, name) => {
            let job = MediaJob::parse(req.uri().query());
            serve_media(&state.core, id, job, name, req.method(), req.headers()).await
        }
    };
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}

// Reports are in source time (not relative to a compatibility window).
const MAX_SECONDS: f64 = 24.0 * 60.0 * 60.0;
const TIME_TOLERANCE: f64 = 2.0;
const MAX_HEIGHT: u32 = 4320;
const MIN_COMPLETION_FRACTION: f64 = 0.5;

// A header gives a nominal duration, not a playable extent. Cache only the
// header result by file identity; a completion report always gets a new decode.
#[derive(PartialEq, Eq)]
struct FileStamp {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    inode: (u64, u64),
}

impl FileStamp {
    fn new(file: &std::fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !file.is_file() || file.len() == 0 {
            return None;
        }
        Some(Self {
            modified: file.modified().ok()?,
            len: file.len(),
            #[cfg(unix)]
            inode: (file.dev(), file.ino()),
        })
    }

    fn still_matches(&self, path: &str) -> bool {
        std::fs::metadata(path)
            .ok()
            .and_then(|file| Self::new(&file))
            .as_ref()
            == Some(self)
    }
}

#[derive(Default)]
pub(super) struct CachedDurations(Mutex<VecDeque<(PathBuf, FileStamp, CachedMedia)>>);

impl CachedDurations {
    fn verify(
        &self,
        core: &Core,
        path: &str,
        file: &std::fs::Metadata,
        report: &PlaybackIngest,
    ) -> Option<(f64, Option<f64>)> {
        let stamp = FileStamp::new(file)?;
        // One slot covers both the opening probe and any positional decode.
        let mut cache = self.0.try_lock().ok()?;
        let cached = cache
            .iter()
            .find(|(p, k, _)| p.as_path() == Path::new(path) && k == &stamp)
            .map(|(_, _, media)| *media);
        let media = match cached {
            Some(media) => media,
            None => probe_cached_media(&core.tools().ffmpeg.path?, path)?,
        };
        let duration = media.duration;
        // Probe from the minimum configurable completion threshold so a
        // settings change cannot make an eligible report miss verification.
        // Let ingest reject grossly out-of-range positions as invalid input.
        let position = report.position_seconds.min(duration);
        let needs_extent = (report.ended || report.paused.is_some())
            && position / duration >= MIN_COMPLETION_FRACTION
            && report.position_seconds <= duration + TIME_TOLERANCE;
        let extent = if needs_extent {
            core.tools()
                .ffmpeg
                .path
                .and_then(|ffmpeg| media.probe_extent(&ffmpeg, path, position))
        } else {
            None
        };
        if !stamp.still_matches(path) {
            return None;
        }
        // A failed tail check doesn't invalidate a successful opening decode.
        if cached.is_none() {
            if cache.len() >= 128 {
                cache.pop_front();
            }
            cache.push_back((path.into(), stamp, media));
        }
        if needs_extent && extent.is_none() {
            return None;
        }
        Some((duration, extent))
    }
}

fn nonempty_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

/// Bound resume progress by the contiguous prefix of advertised, nonempty
/// segments. This is playlist timing, not evidence of decoded video.
fn published_prefix(dir: &Path) -> Option<f64> {
    let manifest = read_hls_manifest(dir).ok()?;
    let mut lines = manifest.lines();
    if lines.next()? != "#EXTM3U" || !nonempty_file(&dir.join("init.mp4")) {
        return None;
    }
    let (mut initialized, mut next, mut elapsed) = (false, 0u64, 0.0);
    while let Some(line) = lines.next() {
        match line {
            "#EXT-X-MAP:URI=\"init.mp4\"" => initialized = true,
            "#EXT-X-ENDLIST" => break,
            ""
            | "#EXT-X-PLAYLIST-TYPE:EVENT"
            | "#EXT-X-INDEPENDENT-SEGMENTS"
            | "#EXT-X-DISCONTINUITY"
            | "#EXT-X-MEDIA-SEQUENCE:0" => (),
            _ if line.starts_with("#EXT-X-VERSION:")
                || line.starts_with("#EXT-X-TARGETDURATION:") =>
            {
                ()
            }
            _ => {
                let duration = line
                    .strip_prefix("#EXTINF:")?
                    .strip_suffix(',')?
                    .parse::<f64>()
                    .ok()?;
                if !initialized || !duration.is_finite() || duration <= 0.0 {
                    return None;
                }
                let segment = lines.next()?;
                if segment != format!("seg_{next:05}.m4s") || !nonempty_file(&dir.join(segment)) {
                    break;
                }
                next += 1;
                elapsed += duration;
            }
        }
    }
    (elapsed.is_finite() && elapsed > 0.0).then_some(elapsed)
}

pub(super) fn ingest(core: &Core, durations: &CachedDurations, bytes: &[u8]) -> Response {
    let bad_time = || {
        error(
            StatusCode::BAD_REQUEST,
            "Invalid playback position or duration",
        )
    };
    let Ok(mut report) = serde_json::from_slice::<PlaybackIngest>(bytes) else {
        return error(StatusCode::BAD_REQUEST, "Invalid playback report");
    };
    if !valid_video_id(&report.video_id) {
        return error(StatusCode::BAD_REQUEST, "Invalid video ID");
    }
    let position = report.position_seconds;
    if !(0.0..=MAX_SECONDS).contains(&position)
        || report
            .duration_seconds
            .is_some_and(|d| !(d > 0.0 && d <= MAX_SECONDS) || position > d + TIME_TOLERANCE)
    {
        return bad_time();
    }
    // Zero is the browser's videoHeight for audio-only playback.
    if report.watch_height.is_some_and(|h| h > MAX_HEIGHT) {
        return error(StatusCode::BAD_REQUEST, "Invalid playback height");
    }

    let unavailable = || {
        error(
            StatusCode::CONFLICT,
            "No playable media is available for this video",
        )
    };
    let unverified = || {
        retry_after(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not verify cached playback; try again shortly",
        ))
    };
    let cached = core
        .best_complete_entry(&report.video_id)
        .and_then(|entry| entry.file_path);
    let (duration, allow_completion) = if let Some(path) = cached {
        let Ok(file) = std::fs::metadata(&path) else {
            return unverified();
        };
        let Some((declared, verified_extent)) = durations.verify(core, &path, &file, &report)
        else {
            return unverified();
        };
        if let Some(extent) = verified_extent {
            // Use the rounding margin only to accept the report, never to
            // credit unverified playback toward Core's completion threshold.
            if extent + 0.125 < position.min(declared) {
                return unverified();
            }
            report.position_seconds = position.min(extent);
        }
        // An opening decode is sufficient for low progress that cannot reach
        // either threshold. Higher positions need a decode at the report time.
        (
            Some(declared),
            verified_extent.is_some() || position / declared < MIN_COMPLETION_FRACTION,
        )
    } else if let Some(job) = core.stream_job(&report.video_id) {
        let (attempt, duration) = {
            let state = job.state.lock().unwrap_or_else(|e| e.into_inner());
            if job.video_id != report.video_id
                || entry_for(&report.video_id, &state.entry_id).is_none()
                || !matches!(state.phase.as_str(), "caching" | "done")
            {
                return unavailable();
            }
            (
                MediaJob::Stream(state.job_id, state.attempt),
                state.duration_seconds,
            )
        };
        let Some(prefix) = published_prefix(&job.hls_dir) else {
            return unavailable();
        };
        if attempt.directory(core, &report.video_id).as_ref() != Some(&job.hls_dir) {
            return unavailable();
        }
        if position > prefix + TIME_TOLERANCE {
            return bad_time();
        }
        report.position_seconds = position.min(prefix);
        // Keep the known duration for resume; the playlist grants no completion or eviction credit.
        (duration, false)
    } else {
        return unavailable();
    };
    report.duration_seconds = duration.filter(|&d| d.is_finite() && d > 0.0);
    if let Some(d) = report.duration_seconds {
        if position > d + TIME_TOLERANCE {
            return bad_time();
        }
        report.position_seconds = report.position_seconds.min(d);
    }
    let result = if allow_completion {
        core.ingest_playback(report)
    } else {
        core.ingest_playback_progress(report)
    };
    match result {
        Ok(result) => Json(result).into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not record playback",
        ),
    }
}

async fn serve_media(
    core: &Core,
    id: &str,
    job: Option<MediaJob>,
    name: &str,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let missing = || error(StatusCode::NOT_FOUND, "No matching playback job");
    let Some(job) = job else {
        return missing();
    };
    let Some(dir) = job.directory(core, id) else {
        return missing();
    };
    let path = dir.join(name);

    let response = if name == PLAYLIST {
        let file = match tokio::fs::File::open(path).await {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return error(StatusCode::NOT_FOUND, "No playback playlist");
            }
            Err(_) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not read playback playlist",
                )
            }
        };
        // Bound the read itself (including a growing file), before UTF-8
        // validation or making any rewritten copy. Never enter the native route.
        let mut bytes = Vec::new();
        if file
            .take(MAX_HLS_MANIFEST as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .is_err()
        {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not read playback playlist",
            );
        }
        if bytes.len() > MAX_HLS_MANIFEST {
            return error(StatusCode::BAD_GATEWAY, "Playback playlist is too large");
        }
        match std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| project_playlist(id, job, text))
        {
            Some(text) => playlist_response(text, headers),
            None => error(StatusCode::BAD_GATEWAY, "Invalid playback playlist"),
        }
    } else {
        let content_type = if name == "init.mp4" {
            "video/mp4"
        } else {
            "video/iso.segment"
        };
        range::serve(
            method,
            headers,
            range::MediaFile::complete(path, content_type),
        )
        .await
    };
    // Stream attempts reuse paths. Recheck registration after opening the
    // file (Range serving holds the opened handle for the rest of the response).
    if job.directory(core, id).as_ref() != Some(&dir) {
        return missing();
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use muninn_core::{
        videodb::{EntryRow, STATUS_COMPLETE},
        CoreConfig,
    };

    #[test]
    fn contended_cached_probe_does_not_record_progress_or_first_play() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(CoreConfig {
            data_dir: dir.path().into(),
            spawn_workers: false,
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let id = "aaaaaaaaaaa";
        let path = core.paths.video_dir.join("cached.mp4");
        std::fs::write(&path, b"probe fixture").unwrap();
        let mut entry = EntryRow::new(id, "360", "360", "manual", 1);
        entry.status = STATUS_COMPLETE.into();
        entry.file_path = Some(path.display().to_string());
        core.video.insert_entry(&entry).unwrap();
        let file = std::fs::metadata(&path).unwrap();
        let durations = CachedDurations::default();
        let mut cache = durations.0.lock().unwrap();
        cache.push_back((
            path,
            FileStamp::new(&file).unwrap(),
            CachedMedia {
                duration: 120.0,
                has_video: true,
            },
        ));
        let report =
            br#"{"video_id":"aaaaaaaaaaa","position_seconds":5,"started":true,"paused":true}"#;
        let denied = ingest(&core, &durations, report);
        assert_eq!(denied.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(denied.headers()[header::RETRY_AFTER], "2");
        assert!(core.content.get_progress(id).unwrap().is_none());
        assert!(core
            .video
            .kv_get(&format!("started:{id}"))
            .unwrap()
            .is_none());
        assert!(!core.playback_active(id));
        assert_eq!(core.cleanup_preview().unwrap(), json!([]));
        drop(cache);
        assert_eq!(ingest(&core, &durations, report).status(), StatusCode::OK);
        assert_eq!(
            core.content
                .get_progress(id)
                .unwrap()
                .unwrap()
                .duration_seconds,
            Some(120.0)
        );

        // A report without pause/end state did not run the positional decode.
        let resume_only = br#"{"video_id":"aaaaaaaaaaa","position_seconds":119}"#;
        assert_eq!(
            ingest(&core, &durations, resume_only).status(),
            StatusCode::OK
        );
        assert_eq!(
            core.content
                .get_progress(id)
                .unwrap()
                .unwrap()
                .position_seconds,
            119.0
        );
        let candidate = core
            .eviction_candidates()
            .into_iter()
            .find(|c| c.id == entry.id)
            .unwrap();
        assert_eq!(candidate.watched, Some(5.0 / 120.0));
    }
}
