//! Desktop adapter to the owner's Muninn server. Never forward a local capability,
//! cookie, query, redirect or arbitrary destination across the trust boundary.
use super::{header, json_error, Body, Bytes, HeaderMap, Method, Path, Response, StatusCode};
use std::io::Read;
use std::time::Duration;

fn allowed(method: &Method, path: &str) -> bool {
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        ["warm"] => *method == Method::POST,
        ["post", id] => {
            *method == Method::GET && id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
        }
        ["youtube", "feed"] => *method == Method::POST,
        ["instagram" | "tiktok"] => *method == Method::GET,
        ["instagram" | "tiktok", "add" | "sync" | "edit" | "keep" | "retry" | "feed" | "comments" | "library"] => {
            *method == Method::POST
        }
        ["youtube", "session"] => *method == Method::GET,
        ["youtube", "home" | "subscriptions"] => *method == Method::POST,
        ["file" | "stream", id, name] => {
            (*method == Method::GET || *method == Method::HEAD)
                && id.len() == 32
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && name.split_once('.').is_some_and(|(stem, ext)| {
                    !stem.is_empty()
                        && stem.bytes().all(|b| b.is_ascii_digit())
                        && matches!(ext, "jpg" | "mp4" | "webp" | "png" | "mp3" | "m4a")
                })
        }
        _ => false,
    }
}

pub(super) async fn relay(
    Path(path): Path<String>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let limit = 32768;
    if !allowed(&method, &path) || body.len() > limit {
        return json_error(StatusCode::BAD_REQUEST, "Invalid social library request");
    }
    let Some(origin) = std::env::var("MUNINN_SOCIAL_ORIGIN")
        .ok()
        .or_else(|| option_env!("MUNINN_SOCIAL_ORIGIN").map(String::from))
        .filter(|s| {
            s.strip_prefix("https://").is_some_and(|host| {
                !host.is_empty()
                    && host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
            })
        })
    else {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Configure MUNINN_SOCIAL_ORIGIN for the shared library.",
        );
    };
    let failed = || {
        json_error(
            StatusCode::BAD_GATEWAY,
            "Cannot reach Muninn. Check your tailnet connection.",
        )
    };
    let result = tokio::task::spawn_blocking(move || {
        // Reuse connections across feed, thumbnail, and range requests.
        static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
        let agent = AGENT.get_or_init(|| {
            ureq::AgentBuilder::new()
                .redirects(0)
                .timeout_connect(Duration::from_secs(8))
                .timeout_read(Duration::from_secs(45))
                .build()
        });
        let mut req = agent
            .request(method.as_str(), &format!("{origin}/api/social/{path}"))
            .set("Origin", &origin)
            .set("Authorization", "Bearer tailnet");
        if let Some(range) = headers.get(header::RANGE).and_then(|h| h.to_str().ok()) {
            req = req.set("Range", range);
        }
        let result = if method == Method::POST {
            req.set("Content-Type", "application/json")
                .send_bytes(&body)
        } else {
            req.call()
        };
        match result {
            Ok(res) | Err(ureq::Error::Status(_, res)) if !matches!(res.status(), 300..=399) => {
                Some((origin, res))
            }
            _ => None,
        }
    })
    .await;
    let Ok(Some((origin, res))) = result else {
        return failed();
    };
    let mut builder = Response::builder()
        .status(res.status())
        .header("cache-control", "private, no-store")
        .header("x-content-type-options", "nosniff");
    for key in [
        "content-type",
        "content-range",
        "accept-ranges",
        "content-length",
    ] {
        if let Some(v) = res.header(key) {
            builder = builder.header(key, v);
        }
    }
    // Login opens in the system browser on the same configured tailnet host.
    builder = builder.header("x-muninn-social-origin", origin);
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    tokio::task::spawn_blocking(move || {
        let mut reader = res.into_reader();
        let mut chunk = [0; 65536];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if tx
                        .blocking_send(Ok(Bytes::copy_from_slice(&chunk[..n])))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| failed())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_operations_and_assets() {
        assert!(allowed(&Method::POST, "instagram/add"));
        assert!(allowed(&Method::POST, "instagram/feed"));
        assert!(allowed(&Method::POST, "warm"));
        let post = format!("post/{}", "a".repeat(32));
        assert!(allowed(&Method::GET, &post));
        assert!(!allowed(&Method::POST, &post));
        assert!(!allowed(&Method::GET, "post/../instagram"));
        assert!(allowed(&Method::POST, "youtube/feed"));
        assert!(!allowed(&Method::GET, "warm"));
        assert!(allowed(&Method::POST, "instagram/library"));
        assert!(allowed(&Method::POST, "instagram/keep"));
        assert!(allowed(&Method::POST, "tiktok/keep"));
        assert!(!allowed(&Method::GET, "tiktok/keep"));
        assert!(!allowed(&Method::POST, "youtube/keep"));
        assert!(allowed(&Method::POST, "tiktok/library"));
        assert!(!allowed(&Method::POST, "youtube/library"));
        for platform in ["instagram", "tiktok"] {
            let path = format!("{platform}/comments");
            assert!(allowed(&Method::POST, &path));
            assert!(!allowed(&Method::GET, &path));
            assert!(!allowed(&Method::POST, &format!("{path}/other")));
        }
        assert!(allowed(&Method::GET, "youtube/session"));
        assert!(!allowed(&Method::POST, "youtube/session"));
        for kind in ["home", "subscriptions"] {
            assert!(allowed(&Method::POST, &format!("youtube/{kind}")));
            assert!(!allowed(&Method::POST, &format!("desktop/{kind}")));
        }
        assert!(!allowed(&Method::POST, "desktop/other"));
        assert!(allowed(
            &Method::GET,
            "stream/0123456789abcdef0123456789abcdef/0.mp4"
        ));
        assert!(allowed(
            &Method::GET,
            "file/0123456789abcdef0123456789abcdef/3.mp4"
        ));
        for path in [
            "youtube",
            "instagram/add",
            "file/../1.jpg",
            "file/0123456789abcdef0123456789abcdef/../1.jpg",
            "tiktok?token=x",
        ] {
            assert!(!allowed(&Method::GET, path));
        }
    }
}
