//! The native router is not a public representation. Keep user-facing data
//! and same-origin links, not recorded upstream URLs or helper diagnostics.
use super::{error, forward, WebState};
use axum::{
    body::{to_bytes, Body},
    extract::Request,
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use muninn_core::{util::valid_video_id, videodb::split_entry_id};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

// Native lists (including the library) may be larger than a watch document.
const MAX_JSON: usize = 32 * 1024 * 1024;

// Omit the whole display value rather than trying to preserve fragments of
// paths or links. Treat IPs and digit-bearing hostnames conservatively, even
// without a scheme. A port or query delimiter can also identify a single-label host.
fn contains_private_reference(text: &str) -> bool {
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?ix)
            [/\x5c]\S | \S[/\x5c]
            | www\.
            | \b(?:https?|ftp|file):\S
            | \b(?:youtube\.com|youtu\.be|localhost)\b
            | \b[a-z]:\S
            | \b(?:[0-9]{1,3}\.){3}[0-9]{1,3}\b
            | \[[0-9a-f.]*:[0-9a-f:.]+\]
            | \b(?:[a-z0-9-]+\.)*[a-z0-9-]+\.?(?:\?|:[0-9]+\b)
            | \b(?:[a-z0-9-]+\.)+[a-z0-9-]+\.?\x23
        ",
        )
        .expect("valid display redaction pattern")
    });
    static DOTTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:[a-z0-9-]+\.)+[a-z0-9-]+\b").expect("valid dotted hostname pattern")
    });
    REFERENCE.is_match(text)
        || DOTTED.find_iter(text).any(|host| {
            let host = host.as_str();
            host.bytes().any(|b| b.is_ascii_digit())
                && host.bytes().any(|b| b.is_ascii_alphabetic())
        })
}

// Only typed link fields get an exception, and only for the exact route
// generated from the matching validated ID.
fn generated_link(key: &str, value: &Value, id: Option<&str>, video_id: Option<&str>) -> bool {
    let Some(value) = value.as_str() else {
        return false;
    };
    match key {
        "thumb_url" => value
            .strip_prefix("/thumb/")
            .is_some_and(|tail| Some(tail) == video_id && valid_video_id(tail)),
        "media_url" => value.strip_prefix("/media/").is_some_and(|tail| {
            Some(tail) == id
                && split_entry_id(tail)
                    .is_some_and(|(video, variant)| Some(video) == video_id && variant.is_some())
        }),
        _ => false,
    }
}

fn scrub(value: &mut Value) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(scrub),
        Value::Object(object) => {
            for key in ["thumbnail", "source_url"] {
                object.remove(key);
            }
            // Top-level related & feed cards already have thumb_url. Supply the
            // equivalent same-origin link for stored metadata and nested cards.
            if !object.contains_key("thumb_url") {
                if let Some(id) = object
                    .get("video_id")
                    .and_then(Value::as_str)
                    .filter(|id| valid_video_id(id))
                {
                    let thumb = json!(format!("/thumb/{id}"));
                    if object.contains_key("title") {
                        object.insert("thumb_url".into(), thumb);
                    }
                }
            }
            if let Some(diagnostic) = object.get_mut("error").filter(|v| !v.is_null()) {
                *diagnostic = json!("Download details unavailable");
            }
            let id = object.get("id").and_then(Value::as_str);
            let video_id = object.get("video_id").and_then(Value::as_str);
            let keep = |key| {
                object
                    .get(key)
                    .is_some_and(|value| generated_link(key, value, id, video_id))
            };
            let (keep_thumb, keep_media) = (keep("thumb_url"), keep("media_url"));
            for (key, value) in object {
                if (key == "thumb_url" && keep_thumb) || (key == "media_url" && keep_media) {
                    continue;
                }
                // A validated entry ID can also look like a dotted hostname (e.g. abcdefghijk.360).
                if matches!(key.as_str(), "id" | "entry_id")
                    && value.as_str().is_some_and(|id| {
                        split_entry_id(id).is_some_and(|(_, variant)| variant.is_some())
                    })
                {
                    continue;
                }
                scrub(value);
            }
        }
        Value::String(text) if contains_private_reference(text) => *text = "[link omitted]".into(),
        _ => (),
    }
}

/// Only display fields from cached top-level comments; never send the raw
/// document, reply metadata, or unfiltered upstream links to the PWA.
fn project_comments(detail: &Value) -> Vec<Value> {
    detail["comments"]["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|comment| comment["is_reply"].as_bool() != Some(true))
        .filter_map(|comment| {
            Some(json!({
                "author": comment["author"].as_str(),
                "published_text": comment["published_text"].as_str(),
                "text": comment["text"].as_str()?,
                "likes": comment["likes"].as_u64(),
            }))
        })
        .collect()
}

/// Descriptions may embed upstream URLs; omit them entirely.
fn project_detail(detail: &Value) -> Value {
    let meta = detail["meta"].as_object().map(|meta| {
        [
            "video_id",
            "title",
            "channel",
            "channel_id",
            "duration_seconds",
            "view_count",
            "published_text",
            "is_live",
            "related",
            "captured_at",
        ]
        .into_iter()
        .filter_map(|key| meta.get(key).map(|value| (key.to_owned(), value.clone())))
        .collect::<serde_json::Map<String, Value>>()
    });
    let mut projected = json!({
        "video_id": detail["video_id"], "meta": meta,
        "has_more_comments": detail["has_more_comments"], "related": detail["related"],
        "comments_fresh": detail["comments_fresh"],
        "comments": {"comments": project_comments(detail)},
        "entries": detail["entries"], "position_seconds": detail["position_seconds"],
        "watch_height": detail["watch_height"], "serves": detail["serves"],
    });
    scrub(&mut projected);
    projected
}

pub(super) async fn serve(state: &WebState, mut req: Request) -> Response {
    let path = req.uri().path();
    let api = path.starts_with("/api/");
    let tools = path == "/api/tools";
    let detail = path.starts_with("/api/video/");
    let head = req.method() == Method::HEAD;
    if api && head {
        *req.method_mut() = Method::GET;
    }
    let native = forward(state, req).await;
    let status = native.status();
    let mut response = if status.is_client_error() || status.is_server_error() {
        if !api && status == StatusCode::RANGE_NOT_SATISFIABLE {
            // Preserve the protocol headers of a media range error, not its body.
            let mut range = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            for name in [
                header::CONTENT_RANGE,
                header::ACCEPT_RANGES,
                header::CONTENT_TYPE,
                header::CONTENT_LENGTH,
            ] {
                if let Some(value) = native.headers().get(&name) {
                    range.headers_mut().insert(name, value.clone());
                }
            }
            range
        } else {
            let text = match status {
                StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => "Invalid request",
                StatusCode::NOT_FOUND => "Not found",
                StatusCode::CONFLICT => "Operation currently unavailable",
                _ => "Request failed",
            };
            error(status, text)
        }
    } else if api {
        // Rebuild JSON responses from scratch; no native headers accompany a
        // projected body (including HEAD's GET-derived representation).
        match to_bytes(native.into_body(), MAX_JSON)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        {
            Some(mut value) => {
                if tools {
                    value = json!({
                        "ytdlp": {"installed":value["ytdlp"]["installed"]},
                        "ffmpeg": {"found":value["ffmpeg"]["found"]},
                        "js_runtime": {"found":value["js_runtime"]["found"]},
                        "can_merge":value["can_merge"],
                    });
                } else if detail {
                    value = project_detail(&value);
                } else {
                    scrub(&mut value);
                }
                (status, Json(value)).into_response()
            }
            None => error(StatusCode::BAD_GATEWAY, "Could not read server response"),
        }
    } else {
        native
    };
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}
