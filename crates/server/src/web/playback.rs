//! Owner-only projection of Core's device-local playback contract. Never
//! forward a browser-supplied HLS path, directory, source index or token.
use super::{error, forward, WebState};
use axum::{
    body::{to_bytes, Body},
    extract::Request,
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use muninn_core::{range, util::valid_video_id, videodb::split_entry_id};
use serde_json::{json, Map, Value};

const MAX_DOCUMENT: usize = 2 * 1024 * 1024;
const PLAYLIST: &str = "index.m3u8";
const PLAYLIST_TYPE: &str = "application/vnd.apple.mpegurl";

pub(super) enum Route<'a> {
    Status(&'a str),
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
        "playlist.m3u8" if read => Some(Route::Media(id, PLAYLIST)),
        _ if read => {
            let name = tail.strip_prefix("seg/")?;
            media_name(name).then_some(Route::Media(id, name))
        }
        _ => None,
    }
}

fn media_name(name: &str) -> bool {
    name == "init.mp4" || name.strip_prefix("seg_").and_then(|n| n.strip_suffix(".m4s"))
        .is_some_and(|n| (1..=10).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

fn entry_for<'a>(id: &str, entry: &'a str) -> Option<&'a str> {
    let (video, Some(_)) = split_entry_id(entry)? else { return None };
    (video == id).then_some(entry)
}

// The path is from Core, not the request. Match its exact device-local shape
// and bind both the ordinary directory and the compatibility window to this ID.
fn hls_directory<'a>(id: &str, playback: &'a Value, token: &str) -> Option<&'a str> {
    if playback["kind"] != "hls" || playback["state"] == "error" {
        return None;
    }
    let entry = entry_for(id, playback["entry_id"].as_str()?)?;
    let (path_token, rest) = playback["url_path"].as_str()?.strip_prefix("/h/")?.split_once('/')?;
    if path_token != token {
        return None;
    }
    let dir = rest.strip_suffix("/index.m3u8")?;
    if playback["local"] == true {
        let job = playback["job_id"].as_u64()?;
        (dir == format!("{entry}.local.{job}")).then_some(dir)
    } else {
        (dir == entry).then_some(dir)
    }
}

fn copy_fields(from: &Value, to: &mut Map<String, Value>, scalars: &[&str], labels: &[&str]) {
    for &key in scalars {
        if let Some(value) = from.get(key).filter(|v| v.is_number() || v.is_boolean() || v.is_null()) {
            to.insert(key.into(), value.clone());
        }
    }
    for &key in labels {
        // Core's short status identifiers, never free-form diagnostic text.
        if let Some(value) = from.get(key).filter(|v| v.is_null() || v.as_str().is_some_and(|s|
            !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))) {
            to.insert(key.into(), value.clone());
        }
    }
}

fn project_status(id: &str, status: &Value, token: &str) -> Value {
    let mut out = Map::new();
    copy_fields(status, &mut out, &["comments_loading", "comments_count", "has_more_comments"], &["meta_state"]);
    out.insert("video_id".into(), json!(id));
    out.insert("meta_error".into(), if status["meta_state"] == "error" { json!("Could not load video details") } else { Value::Null });
    let mut policy = Map::new();
    copy_fields(&status["completion_policy"], &mut policy, &["completion_percent", "cleanup_delay_seconds"], &["action"]);
    out.insert("completion_policy".into(), Value::Object(policy));

    let playback = &status["playback"];
    let mut public = Map::new();
    copy_fields(playback, &mut public,
        &["height", "ready", "progress", "retryable", "attempt", "segments", "duration_seconds", "audio_only",
            "started_ms", "start_budget_ms", "first_segment_ms", "time_to_first_segment_ms", "local",
            "prepared_seconds", "job_id", "generation", "offset_seconds", "prepared_until", "window_complete", "target_seconds"],
        &["state", "kind", "phase", "variant", "reason", "mode"]);
    let entry = playback["entry_id"].as_str().and_then(|entry| entry_for(id, entry));
    if let Some(entry) = entry {
        public.insert("entry_id".into(), json!(entry));
    }
    let url = if hls_directory(id, playback, token).is_some() {
        Some(format!("/api/watch/{id}/playlist.m3u8"))
    } else if playback["kind"] == "file" {
        entry.map(|entry| format!("/media/{entry}"))
    } else {
        None
    };
    let failed = playback["state"] == "error" || (playback["ready"] == true && url.is_none());
    if failed {
        public.insert("state".into(), json!("error"));
        public.insert("ready".into(), json!(false));
    }
    public.insert("error".into(), if failed { json!("Playback unavailable") } else { Value::Null });
    if let Some(url) = url {
        public.insert("url_path".into(), json!(url));
    }
    out.insert("playback".into(), Value::Object(public));
    Value::Object(out)
}

// Only accept single-variant fMP4 media playlists produced by our ffmpeg
// commands. Rebuild URI fields; unfamiliar directives (including alternate
// renditions/keys) or absolute/traversing names fail closed, not pass-through.
fn project_playlist(id: &str, input: &str) -> Option<String> {
    let mut lines = input.lines();
    if lines.next()? != "#EXTM3U" {
        return None;
    }
    let base = format!("/api/watch/{id}/seg/");
    let mut out = String::from("#EXTM3U\n");
    for line in lines {
        match line {
            "#EXT-X-START:TIME-OFFSET=0,PRECISE=YES" | "#EXT-X-PLAYLIST-TYPE:EVENT" |
            "#EXT-X-INDEPENDENT-SEGMENTS" | "#EXT-X-DISCONTINUITY" | "#EXT-X-ENDLIST" => {
                out.push_str(line);
            }
            "#EXT-X-MAP:URI=\"init.mp4\"" => {
                out.push_str("#EXT-X-MAP:URI=\"");
                out.push_str(&base);
                out.push_str("init.mp4\"");
            }
            "" => continue,
            _ if media_name(line) && line != "init.mp4" => {
                out.push_str(&base);
                out.push_str(line);
            }
            _ => {
                let (tag, value) = line.split_once(':')?;
                match tag {
                    "#EXT-X-VERSION" | "#EXT-X-TARGETDURATION" | "#EXT-X-MEDIA-SEQUENCE" |
                    "#EXT-X-DISCONTINUITY-SEQUENCE" if value.parse::<u64>().is_ok() => (),
                    "#EXTINF" if value.strip_suffix(',').is_some_and(|s| {
                        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                            && s.parse::<f64>().is_ok_and(|n| n.is_finite())
                    }) => (),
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
    let bytes = match headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(range::parse_range) {
        None => bytes,
        Some(spec) => match range::resolve(spec, total) {
            Ok((start, end)) => {
                response = response.status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"));
                bytes.slice(start as usize..=end as usize)
            }
            Err(()) => {
                response = response.status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{total}"));
                axum::body::Bytes::new()
            }
        },
    };
    response.header(header::CONTENT_LENGTH, bytes.len()).body(Body::from(bytes)).unwrap()
}

pub(super) async fn serve(state: &WebState, mut req: Request) -> Response {
    let Some(route) = route(req.method(), req.uri().path()) else {
        return error(StatusCode::NOT_FOUND, "operation not exposed by this server");
    };
    let head = req.method() == Method::HEAD;
    let mut response = match route {
        Route::Status(id) => {
            let id = id.to_owned();
            // HEAD must use the same validated representation as GET, even
            // though the inner router would strip its HEAD response body.
            if head { *req.method_mut() = Method::GET; }
            let response = forward(state, req).await;
            if !response.status().is_success() {
                error(response.status(), "Could not read playback status")
            } else {
                match to_bytes(response.into_body(), MAX_DOCUMENT).await.ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()) {
                    Some(status) => Json(project_status(&id, &status, &state.core.token())).into_response(),
                    None => error(StatusCode::BAD_GATEWAY, "Could not read playback status"),
                }
            }
        }
        Route::Media(id, name) => serve_media(state, id, name, req.method(), req.headers()).await,
    };
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}

async fn serve_media(state: &WebState, id: &str, name: &str, method: &Method, headers: &HeaderMap) -> Response {
    let token = state.core.token();
    // Match watch_status's preference for a compatible window of the best
    // completed copy. Otherwise look up the stream job directly: segments
    // do not need to reread the growing playlist or fetch watch metadata.
    let local = state.core.best_complete_entry(id)
        .and_then(|entry| state.core.local_playback_status(&entry.id));
    let dir = if let Some(local) = local {
        hls_directory(id, &local, &token).map(str::to_owned)
    } else {
        // Keep serving HLS to existing players when the job finishes and
        // watch_status switches to the completed MP4 for new players.
        state.core.stream_job(id).and_then(|job| {
            let job = job.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(job.phase.as_str(), "caching" | "done") { return None; }
            entry_for(id, &job.entry_id).map(str::to_owned)
        })
    };
    let Some(dir) = dir else { return error(StatusCode::NOT_FOUND, "No playback playlist"); };

    let playlist = name == PLAYLIST;
    let mut req = axum::http::Request::builder()
        .method(if playlist { Method::GET } else { method.clone() })
        .uri(format!("/h/{token}/{dir}/{name}"))
        .body(Body::empty()).expect("validated internal HLS path");
    if !playlist {
        // The native handler logs its Range header; send only normalized
        // numeric ranges, never arbitrary browser-supplied header text.
        if let Some(spec) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(range::parse_range) {
            let value = match spec {
                range::ByteRange::From { start, end: Some(end) } => format!("bytes={start}-{end}"),
                range::ByteRange::From { start, end: None } => format!("bytes={start}-"),
                range::ByteRange::Suffix(n) => format!("bytes=-{n}"),
            };
            req.headers_mut().insert(header::RANGE, value.parse().expect("ASCII byte range"));
        }
    }
    let response = forward(state, req).await;
    if !playlist {
        return response;
    }
    if !response.status().is_success() {
        return error(response.status(), "Could not read playback playlist");
    }
    let projected = to_bytes(response.into_body(), MAX_DOCUMENT).await.ok()
        .and_then(|bytes| project_playlist(id, std::str::from_utf8(&bytes).ok()?));
    match projected {
        Some(text) => playlist_response(text, headers),
        None => error(StatusCode::BAD_GATEWAY, "Invalid playback playlist"),
    }
}
