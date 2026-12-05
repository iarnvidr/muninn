//! Public channel upload polling, independent of Google sign-in. Explicit channel IDs only.
use crate::model::VideoIngest;
use crate::quality::Quality;
use crate::rules::Decision;
use crate::{Core, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::{atomic::Ordering, Arc};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub channel_id: String,
    pub quality: Quality,
    #[serde(default)]
    pub retention_days: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub keep: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "interval")]
    pub poll_minutes: u32,
    #[serde(default = "limit")]
    pub max_per_poll: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredChannel {
    pub channel_id: String,
    pub name: String,
}

const FETCH_RETRIES: usize = 2;
const POLL_RETRIES: usize = 6;
#[cfg(not(test))]
const FETCH_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(100);
#[cfg(test)]
const FETCH_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(1);

fn sanitize_diagnostic(message: &str) -> String {
    let (status, reason, _) = classify_fetch_error(message);
    let diagnostic = status.map_or_else(
        || reason.to_owned(),
        |code| format!("HTTP {code}: {reason}"),
    );
    diagnostic.chars().take(200).collect()
}

fn classify_fetch_error(message: &str) -> (Option<u16>, &'static str, bool) {
    let status = message.split_once("status code ").and_then(|(_, rest)| {
        let digits = rest.as_bytes().get(..3)?;
        if !digits.iter().all(u8::is_ascii_digit)
            || rest.as_bytes().get(3).is_some_and(u8::is_ascii_digit)
        {
            return None;
        }
        let code = ((digits[0] - b'0') as u16) * 100
            + ((digits[1] - b'0') as u16) * 10
            + (digits[2] - b'0') as u16;
        (100..=599).contains(&code).then_some(code)
    });
    let mut end = message.len().min(4096);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    let bounded = &message[..end];
    let body = if let Some(url) = bounded.find("http") {
        bounded[url..]
            .find(": ")
            .map_or("", |n| &bounded[url + n + 2..])
    } else {
        bounded
    };
    let contains = |needle: &str| {
        body.as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    };
    let reason = if contains("timed out") || contains("timeout") {
        "timeout"
    } else if contains("connection") || contains("dns") {
        "connection error"
    } else {
        "request failed"
    };
    let transient = status.map_or_else(
        || reason == "timeout" || reason == "connection error",
        |code| code == 408 || code == 429 || (500..=599).contains(&code),
    );
    (status, reason, transient)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const POLL_ID: &str = "UCaaaaaaaaaaaaaaaaaaaaaa";

    fn poll_core(fetcher: Arc<dyn crate::ytdlp::Fetcher>) -> (tempfile::TempDir, Arc<Core>) {
        let (dir, core) = crate::engine::testutil::test_core(None, Some(fetcher));
        core.set_now_for_tests(Some(10_000_000));
        core.put_subscriptions(&[Channel {
            channel_id: POLL_ID.into(),
            name: "Creator".into(),
            quality: Quality::P1080,
            retention_days: 0,
            keep: false,
            enabled: true,
            poll_minutes: 60,
            max_per_poll: 3,
        }])
        .unwrap();
        (dir, core)
    }

    #[test]
    fn transient_fetch_error_retries_and_records_success() {
        struct Retry(AtomicUsize);
        impl crate::ytdlp::Fetcher for Retry {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(crate::Error::bad("GET https://www.youtube.com/feeds/videos.xml?channel_id=UCaaaaaaaaaaaaaaaaaaaaaa: Network Error: timed out reading response"))
                } else {
                    Ok(b"<feed><entry><yt:videoId>aaaaaaaaaaa</yt:videoId><title>Upload</title></entry></feed>".to_vec())
                }
            }
        }
        let fetcher = Arc::new(Retry(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        core.poll_channels().unwrap();
        assert_eq!(fetcher.0.load(Ordering::SeqCst), 2);
        assert_eq!(
            core.video
                .kv_get(&format!("channel-result:{POLL_ID}"))
                .unwrap()
                .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                .unwrap()["queued"],
            1
        );
    }

    #[test]
    fn not_found_fetch_error_is_not_retried_and_is_recorded() {
        struct Missing(AtomicUsize);
        impl crate::ytdlp::Fetcher for Missing {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(crate::Error::bad("GET https://www.youtube.com/feeds/videos.xml?channel_id=UCaaaaaaaaaaaaaaaaaaaaaa: status code 404"))
            }
        }
        let fetcher = Arc::new(Missing(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        core.poll_channels().unwrap();
        assert_eq!(fetcher.0.load(Ordering::SeqCst), 1);
        let result: Value = serde_json::from_str(
            &core
                .video
                .kv_get(&format!("channel-result:{POLL_ID}"))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(result["error"].as_str().is_some());
        assert!(result["reason"].as_str().unwrap().contains("404"));
        assert_eq!(result["diagnostic"], "HTTP 404: request failed");
    }

    #[test]
    fn persistent_timeout_retries_then_records_failure() {
        struct Timeout(AtomicUsize);
        impl crate::ytdlp::Fetcher for Timeout {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(crate::Error::bad("GET https://www.youtube.com/feeds/videos.xml?channel_id=UCaaaaaaaaaaaaaaaaaaaaaa: Network Error: timed out reading response"))
            }
        }
        let fetcher = Arc::new(Timeout(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        core.poll_channels().unwrap();
        assert_eq!(fetcher.0.load(Ordering::SeqCst), 1 + FETCH_RETRIES);
        let result: Value = serde_json::from_str(
            &core
                .video
                .kv_get(&format!("channel-result:{POLL_ID}"))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(result["error"].as_str().is_some());
        assert_eq!(result["reason"], "timeout");
    }

    #[test]
    fn oversized_response_is_not_retried() {
        struct Oversized(AtomicUsize);
        impl crate::ytdlp::Fetcher for Oversized {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(crate::Error::bad("GET https://www.youtube.com/feeds/videos.xml?channel_id=UCDNSaaaaaaaaaaaaaaaaaaa: response larger than 1048576 bytes"))
            }
        }
        let fetcher = Arc::new(Oversized(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        let mut channels = core.subscriptions();
        channels[0].channel_id = "UCDNSaaaaaaaaaaaaaaaaaaa".into();
        core.put_subscriptions(&channels).unwrap();
        core.poll_channels().unwrap();
        assert_eq!(fetcher.0.load(Ordering::SeqCst), 1);
        let result: Value = serde_json::from_str(
            &core
                .video
                .kv_get("channel-result:UCDNSaaaaaaaaaaaaaaaaaaa")
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(result["diagnostic"]
            .as_str()
            .unwrap()
            .contains("request failed"));
    }

    #[test]
    fn permanent_server_error_is_not_retried() {
        struct Permanent(AtomicUsize);
        impl crate::ytdlp::Fetcher for Permanent {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(crate::Error::bad("status code 501"))
            }
        }
        let fetcher = Arc::new(Permanent(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        core.poll_channels().unwrap();
        assert_eq!(fetcher.0.load(Ordering::SeqCst), 1 + FETCH_RETRIES);
        let result: Value = serde_json::from_str(
            &core
                .video
                .kv_get(&format!("channel-result:{POLL_ID}"))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(result["reason"].as_str().unwrap().contains("501"));
    }

    #[test]
    fn bad_gateway_retries_once_then_records_success() {
        struct Retry(AtomicUsize);
        impl crate::ytdlp::Fetcher for Retry {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(crate::Error::bad("status code 502"))
                } else {
                    Ok(b"<feed><entry><yt:videoId>aaaaaaaaaaa</yt:videoId><title>Upload</title></entry></feed>".to_vec())
                }
            }
        }
        let fetcher = Arc::new(Retry(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        core.poll_channels().unwrap();
        assert_eq!(fetcher.0.load(Ordering::SeqCst), 2);
        let result: Value = serde_json::from_str(
            &core
                .video
                .kv_get(&format!("channel-result:{POLL_ID}"))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(result["queued"], 1);
    }

    #[test]
    fn poll_retry_budget_bounds_many_bad_gateway_channels() {
        struct Busy(AtomicUsize);
        impl crate::ytdlp::Fetcher for Busy {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(crate::Error::bad("status code 502"))
            }
        }
        let fetcher = Arc::new(Busy(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        let mut channels = core.subscriptions();
        for n in 0..19 {
            let mut channel = channels[0].clone();
            channel.channel_id = format!("UC{:022}", n);
            channels.push(channel);
        }
        core.put_subscriptions(&channels).unwrap();
        core.poll_channels().unwrap();
        assert_eq!(
            fetcher.0.load(Ordering::SeqCst),
            channels.len() + POLL_RETRIES
        );
    }

    #[test]
    fn overload_cools_down_provider_for_remaining_channels() {
        struct Busy(AtomicUsize);
        impl crate::ytdlp::Fetcher for Busy {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(crate::Error::bad("status code 503"))
            }
        }
        let fetcher = Arc::new(Busy(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        let mut channels = core.subscriptions();
        let mut second = channels[0].clone();
        second.channel_id = "UCbbbbbbbbbbbbbbbbbbbbbb".into();
        channels.push(second);
        core.put_subscriptions(&channels).unwrap();
        core.poll_channels().unwrap();
        assert_eq!(fetcher.0.load(Ordering::SeqCst), 1 + FETCH_RETRIES);
    }

    #[test]
    fn recovered_service_unavailable_does_not_cool_down_other_channels() {
        struct Recover(AtomicUsize);
        impl crate::ytdlp::Fetcher for Recover {
            fn get(&self, url: &str, _: u64) -> Result<Vec<u8>> {
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                if url.contains(POLL_ID) && n == 0 {
                    return Err(crate::Error::bad("status code 503"));
                }
                Ok(b"<feed><entry><yt:videoId>aaaaaaaaaaa</yt:videoId><title>Upload</title></entry></feed>".to_vec())
            }
        }
        let fetcher = Arc::new(Recover(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        let mut channels = core.subscriptions();
        let mut second = channels[0].clone();
        second.channel_id = "UCbbbbbbbbbbbbbbbbbbbbbb".into();
        channels.push(second);
        core.put_subscriptions(&channels).unwrap();
        core.poll_channels().unwrap();
        assert_eq!(fetcher.0.load(Ordering::SeqCst), 3);
        assert_eq!(
            core.video
                .kv_get("channel-result:UCbbbbbbbbbbbbbbbbbbbbbb")
                .unwrap()
                .unwrap()
                .contains("provider cooldown"),
            false
        );
        assert_eq!(
            core.video
                .kv_get("channel-check:UCbbbbbbbbbbbbbbbbbbbbbb")
                .unwrap()
                .unwrap(),
            "10000000"
        );
    }

    #[test]
    fn rate_limit_is_not_retried() {
        struct Limited(AtomicUsize);
        impl crate::ytdlp::Fetcher for Limited {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(crate::Error::bad("status code 429"))
            }
        }
        let fetcher = Arc::new(Limited(AtomicUsize::new(0)));
        let (_dir, core) = poll_core(fetcher.clone());
        core.poll_channels().unwrap();
        std::thread::sleep(FETCH_RETRY_BACKOFF);
        assert_eq!(fetcher.0.load(Ordering::SeqCst), 1 + FETCH_RETRIES);
        let result: Value = serde_json::from_str(
            &core
                .video
                .kv_get(&format!("channel-result:{POLL_ID}"))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(result["reason"].as_str().unwrap().contains("429"));
    }

    #[test]
    fn fetch_error_classification_ignores_numbers_in_urls() {
        assert_eq!(
            classify_fetch_error(
                "GET https://youtube.test/feeds?channel_id=UC404abcdefghijklmnopqrstuv: ok"
            ),
            (None, "request failed", false)
        );
        assert_eq!(classify_fetch_error("GET https://youtube.test/feeds?channel_id=UC500abcdefghijklmnopqrstuv: status code 404"), (Some(404), "request failed", false));
        assert_eq!(
            classify_fetch_error("Connection Failed"),
            (None, "connection error", true)
        );
        assert_eq!(
            classify_fetch_error("Network Error: timed out reading response"),
            (None, "timeout", true)
        );
        assert_eq!(
            classify_fetch_error("status code 503"),
            (Some(503), "request failed", true)
        );
        assert!(classify_fetch_error("status code 501").2);
        assert!(classify_fetch_error("status code 505").2);
        assert!(classify_fetch_error("status code 408").2);
        assert_eq!(
            classify_fetch_error("status code 429"),
            (Some(429), "request failed", true)
        );
        assert!(!classify_fetch_error("response was too large").2);
        assert!(
            !classify_fetch_error(
                "GET https://youtube.test/?channel_id=UCDNSabc: response larger than limit"
            )
            .2
        );
        assert_eq!(
            classify_fetch_error("status code 99"),
            (None, "request failed", false)
        );
    }

    #[test]
    fn diagnostic_is_sanitized_and_bounded() {
        assert_eq!(
            sanitize_diagnostic(
                "GET https://user:secret@example.test/private/secret-token: timed out"
            ),
            "timeout"
        );
        assert_eq!(
            sanitize_diagnostic("Authorization: Bearer secret-token"),
            "request failed"
        );
        assert_eq!(
            sanitize_diagnostic("https://example.test/feed?token=abc@secret"),
            "request failed"
        );
        assert!(!sanitize_diagnostic("https://example.test/feed?token=abc@secret").contains("abc"));
        assert!(
            !sanitize_diagnostic("https://example.test/feed?token=abc@secret").contains("secret")
        );
        assert_eq!(
            sanitize_diagnostic("https://user:pw@example.test/feed"),
            "request failed"
        );
        assert_eq!(
            sanitize_diagnostic("https://example.test/feed"),
            "request failed"
        );
        assert_eq!(
            sanitize_diagnostic(&"x".repeat(3_000_000)),
            "request failed"
        );
        let multibyte = "界".repeat(100_000);
        assert_eq!(
            classify_fetch_error(&multibyte),
            (None, "request failed", false)
        );
        assert_eq!(sanitize_diagnostic(&multibyte), "request failed");
    }
    #[test]
    fn signed_in_channel_renderers_become_named_candidates_without_enabling_downloads() {
        let (_d, core) = crate::engine::testutil::test_core(None, None);
        let payload = json!({"contents":[{"channelRenderer":{"channelId":"UCabcdefghijklmnopqrstuv","title":{"simpleText":"Example channel"}}},{"guideEntryRenderer":{"title":{"simpleText":"Second channel"},"navigationEndpoint":{"browseEndpoint":{"browseId":"UCzyxwvutsrqponmlkjihgfe"}}}}]});
        core.discover_channels(&payload, true).unwrap();
        let known = core.known_channels();
        let known = known.as_array().unwrap();
        assert_eq!(known.len(), 2);
        assert_eq!(known[0]["name"], "Example channel");
        assert_eq!(known[0]["source"], "subscriptions");
        assert!(
            core.subscriptions().is_empty(),
            "Discovery must not opt every subscription into downloads"
        );
    }
}
fn yes() -> bool {
    true
}
fn interval() -> u32 {
    60
}
fn limit() -> usize {
    3
}

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    s.split_once(&format!("<{name}>"))?
        .1
        .split_once(&format!("</{name}>"))
        .map(|p| p.0)
}
fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}
pub fn parse_feed(s: &str, channel: &str) -> Vec<VideoIngest> {
    s.split("<entry>")
        .skip(1)
        .filter_map(|e| {
            let id = tag(e, "yt:videoId")?;
            crate::util::valid_video_id(id).then(|| VideoIngest {
                video_id: id.into(),
                title: unescape(tag(e, "title").unwrap_or(id)),
                channel_id: Some(channel.into()),
                channel: tag(e, "name").map(unescape),
                published_text: tag(e, "published").map(str::to_owned),
                ..Default::default()
            })
        })
        .collect()
}
impl Core {
    pub fn ingest_channel_candidates(
        &self,
        channels: &[DiscoveredChannel],
        phase: &str,
        expected_account: Option<&str>,
    ) -> Result<()> {
        if channels.len() > 1000
            || !matches!(
                phase,
                "loading" | "ready" | "empty" | "needs_sign_in" | "error"
            )
        {
            return Err(Error::bad("invalid discovery report"));
        }
        let _guard = self.channel_lock.lock().unwrap_or_else(|e| e.into_inner());
        let account = self.account.read().unwrap_or_else(|e| e.into_inner());
        if expected_account.is_some_and(|key| {
            account.signed_in != Some(true) || account.key.as_deref() != Some(key)
        }) {
            return Err(Error::Conflict(
                "YouTube account changed during subscription discovery".into(),
            ));
        }
        let mut known: BTreeMap<String, Value> = self
            .video
            .kv_get("known-channels")?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if matches!(phase, "ready" | "empty") {
            if let Some(key) = expected_account {
                for (id, value) in &mut known {
                    if value["subscription_account"].as_str() == Some(key)
                        && !channels.iter().any(|c| &c.channel_id == id)
                    {
                        value["subscription_account"] = Value::Null;
                    }
                }
            }
        }
        for channel in channels {
            if channel.channel_id.len() != 24
                || !channel.channel_id.starts_with("UC")
                || !channel
                    .channel_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                || channel.name.chars().count() > 200
            {
                return Err(Error::bad("invalid discovered channel"));
            }
            // Signed-out pages can contain channel suggestions: never call those subscriptions.
            if phase != "needs_sign_in" {
                if let Some(key) = expected_account {
                    let marker = format!("unsubscribed:{key}:{}", channel.channel_id);
                    let unsubscribed_at = self
                        .video
                        .kv_get(&marker)?
                        .and_then(|v| v.parse::<i64>().ok());
                    if unsubscribed_at.is_some_and(|at| account.changed_at > at) {
                        self.video.kv_put(&marker, "")?;
                    }
                }
                known.insert(channel.channel_id.clone(),json!({"channel_id":channel.channel_id,"name":channel.name,"source":"subscriptions","last_seen_at":self.now(),"subscription_account":expected_account}));
            }
        }
        while known.len() > 1000 {
            known.pop_first();
        }
        self.video
            .kv_put("known-channels", &serde_json::to_string(&known)?)?;
        self.video.kv_put(
            "channel-discovery",
            &json!({"phase":phase,"count":channels.len(),"updated_at":self.now(),"subscription_account":expected_account}).to_string(),
        )?;
        self.log_event(
            "info",
            "channels.discovered",
            json!({"phase":phase,"count":channels.len()}),
        );
        Ok(())
    }
    pub fn channel_discovery(&self) -> Value {
        let mut result: Value = self
            .video
            .kv_get("channel-discovery")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({"phase":"idle"}));
        result["account"] = self.youtube_account();
        result["subscriptions_current"] = json!(
            self.youtube_account_key()
                .as_deref()
                .is_some_and(|key| result["subscription_account"].as_str() == Some(key))
                && !self.is_offline()
        );
        result
            .as_object_mut()
            .map(|v| v.remove("subscription_account"));
        if result["account"]["state"] == "signed_out" {
            result["phase"] = json!("needs_sign_in");
        }
        result
    }
    pub fn known_channels(&self) -> Value {
        let mut channels: BTreeMap<String, Value> = self
            .video
            .kv_get("known-channels")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        for snapshot in self.content.list_snapshots(None, 100).unwrap_or_default() {
            if let Ok(Some(feed)) = self.content.get_snapshot(snapshot.id) {
                for item in feed.items {
                    if let Some(id) = item
                        .channel_id
                        .filter(|s| s.starts_with("UC") && s.len() == 24)
                    {
                        channels.entry(id.clone()).or_insert(json!({"channel_id":id,"name":item.channel.unwrap_or_default(),"source":if snapshot.kind=="subscriptions" {"subscriptions"} else {"browsing"}}));
                    }
                }
            }
        }
        for config in self.effective_subscriptions() {
            channels.entry(config.channel_id.clone()).or_insert(
                json!({"channel_id":config.channel_id,"name":config.name,"source":"configured"}),
            );
        }
        let account = self.youtube_account_key();
        for (id, channel) in channels.iter_mut() {
            let same_account = account
                .as_deref()
                .is_some_and(|key| channel["subscription_account"].as_str() == Some(key));
            let unsubscribed = account.as_ref().is_some_and(|key| {
                self.video
                    .kv_get(&format!("unsubscribed:{key}:{id}"))
                    .ok()
                    .flatten()
                    .and_then(|v| v.parse::<i64>().ok())
                    .is_some()
            });
            channel["unsubscribed"] = json!(unsubscribed);
            channel["youtube_subscription"] = json!(if unsubscribed {
                "unsubscribed"
            } else if same_account && !self.is_offline() {
                "current"
            } else if channel["source"] == "subscriptions" {
                "cached"
            } else {
                "unknown"
            });
            channel
                .as_object_mut()
                .map(|c| c.remove("subscription_account"));
            channel["last_checked_at"] = json!(self
                .video
                .kv_get(&format!("channel-check:{id}"))
                .ok()
                .flatten()
                .and_then(|s| s.parse::<i64>().ok()));
            channel["last_result"] = self
                .video
                .kv_get(&format!("channel-result:{id}"))
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or(Value::Null);
        }
        json!(channels.into_values().collect::<Vec<_>>())
    }

    /// Called only after the signed-in YouTube page confirms removal. Existing
    /// videos stay in the library; automatic channel following stops.
    pub fn confirm_channel_unsubscribed(&self, id: &str, expected_account: &str) -> Result<()> {
        if id.len() != 24
            || !id.starts_with("UC")
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(Error::bad("Invalid channel ID"));
        }
        let _lock = self.channel_lock.lock().unwrap_or_else(|e| e.into_inner());
        let account = self.account.read().unwrap_or_else(|e| e.into_inner());
        if account.signed_in != Some(true) || account.key.as_deref() != Some(expected_account) {
            return Err(Error::Conflict(
                "YouTube account changed. Reload subscriptions before retrying.".into(),
            ));
        }
        let configs: Vec<Channel> = self
            .subscriptions()
            .into_iter()
            .filter(|c| c.channel_id != id)
            .collect();
        let mut groups = self.channel_groups();
        for g in &mut groups {
            g.channel_ids.retain(|c| c != id);
        }
        self.video
            .kv_put("subscriptions", &serde_json::to_string(&configs)?)?;
        self.video
            .kv_put("channel-groups", &serde_json::to_string(&groups)?)?;
        self.video.kv_put(
            &format!("unsubscribed:{expected_account}:{id}"),
            &self.now().to_string(),
        )?;
        self.log_event("info", "channel.unsubscribed", json!({"channel_id":id}));
        Ok(())
    }

    pub(crate) fn discover_channels(&self, data: &Value, subscribed: bool) -> Result<()> {
        fn text(value: &Value) -> String {
            value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value["simpleText"].as_str().map(str::to_owned))
                .unwrap_or_else(|| {
                    value["runs"]
                        .as_array()
                        .map(|runs| runs.iter().filter_map(|r| r["text"].as_str()).collect())
                        .unwrap_or_default()
                })
        }
        fn walk(data: &Value, depth: usize, out: &mut BTreeMap<String, Value>, subscribed: bool) {
            if depth > 50 || out.len() >= 1000 {
                return;
            }
            if let Some(map) = data.as_object() {
                for key in ["channelRenderer", "guideEntryRenderer"] {
                    if let Some(channel) = map.get(key) {
                        let id = channel["channelId"].as_str().or_else(|| {
                            channel
                                .pointer("/navigationEndpoint/browseEndpoint/browseId")
                                .and_then(Value::as_str)
                        });
                        if let Some(id) = id.filter(|s| s.starts_with("UC") && s.len() == 24) {
                            out.insert(id.into(),json!({"channel_id":id,"name":text(&channel["title"]),"source":if subscribed {"subscriptions"} else {"browsing"}}));
                        }
                    }
                }
                for value in map.values() {
                    walk(value, depth + 1, out, subscribed);
                }
            } else if let Some(a) = data.as_array() {
                for value in a {
                    walk(value, depth + 1, out, subscribed);
                }
            }
        }
        let mut found = BTreeMap::new();
        walk(data, 0, &mut found, subscribed);
        if found.is_empty() {
            return Ok(());
        }
        let _guard = self.channel_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut known: BTreeMap<String, Value> = self
            .video
            .kv_get("known-channels")?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        for (id, mut value) in found {
            if subscribed || !known.contains_key(&id) {
                if let Some(key) = known.get(&id).and_then(|v| v.get("subscription_account")) {
                    value["subscription_account"] = key.clone();
                }
                known.insert(id, value);
            }
        }
        while known.len() > 1000 {
            known.pop_first();
        }
        self.video
            .kv_put("known-channels", &serde_json::to_string(&known)?)
    }

    pub fn check_channels_now(self: &Arc<Self>) -> Result<()> {
        self.require_online()?;
        if !self.video.settings().auto_prefetch {
            return Err(Error::bad("Enable automatic downloads first"));
        }
        for c in self.effective_subscriptions().iter().filter(|c| c.enabled) {
            self.video.kv_put(
                &format!("channel-check:{}", c.channel_id),
                &(self.now() - c.poll_minutes as i64 * 60000 - 1).to_string(),
            )?;
        }
        self.poll_subscriptions();
        Ok(())
    }
    pub fn subscriptions(&self) -> Vec<Channel> {
        self.video
            .kv_get("subscriptions")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn put_subscriptions(&self, channels: &[Channel]) -> Result<()> {
        let mut seen = HashSet::new();
        if channels.len() > 1000 {
            return Err(Error::bad("at most 1000 channel overrides"));
        }
        for c in channels {
            if !c.channel_id.starts_with("UC")
                || c.channel_id.len() != 24
                || !c
                    .channel_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                || !seen.insert(c.channel_id.clone())
                || !(5..=10080).contains(&c.poll_minutes)
                || !(1..=15).contains(&c.max_per_poll)
                || c.retention_days > 3650
                || c.quality == Quality::None
                || c.name.len() > 200
            {
                return Err(Error::bad("channels need unique UC IDs, quality, retention <=3650 days, poll interval 5..10080 minutes and max_per_poll 1..15"));
            }
        }
        self.video
            .kv_put("subscriptions", &serde_json::to_string(channels)?)?;
        self.wake_scheduler();
        Ok(())
    }
    pub fn poll_subscriptions(self: &Arc<Self>) {
        if self.is_offline()
            || (!self.video.settings().auto_prefetch && !self.video.settings().favourite_carousel)
            || self.effective_subscriptions().is_empty()
            || self.subscription_polling.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let core = self.clone();
        if std::thread::Builder::new()
            .name("muninn-channels".into())
            .spawn(move || {
                if core.poll_channels().is_err() {
                    core.log_event("error", "channels.poll_failed", json!({}));
                }
                core.subscription_polling.store(false, Ordering::SeqCst);
            })
            .is_err()
        {
            self.subscription_polling.store(false, Ordering::SeqCst);
        }
    }
    pub fn poll_channels(&self) -> Result<()> {
        if self.is_offline() {
            return Ok(());
        }
        let settings = self.video.settings();
        let favourites = self.favourite_channels();
        let mut provider_cooldown: Option<u16> = None;
        let mut poll_retries = 0;
        for c in self.effective_subscriptions().into_iter().filter(|c| {
            (c.enabled && settings.auto_prefetch)
                || (settings.favourite_carousel && favourites.contains(&c.channel_id))
        }) {
            if self.is_offline() {
                break;
            }
            let key = format!("channel-check:{}", c.channel_id);
            let last = self
                .video
                .kv_get(&key)?
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            if self.now() - last < c.poll_minutes as i64 * 60000 {
                continue;
            }
            // Record attempts too: a failed channel must not spin every scheduler tick.
            self.video.kv_put(&key, &self.now().to_string())?;
            let url = format!(
                "https://www.youtube.com/feeds/videos.xml?channel_id={}",
                c.channel_id
            );
            if let Some(status) = provider_cooldown {
                let reason = format!("HTTP {status}: provider cooldown");
                let diagnostic = reason.clone();
                self.video.kv_put(&format!("channel-result:{}", c.channel_id), &json!({"error":"Could not fetch channel uploads", "reason":reason, "diagnostic":diagnostic}).to_string())?;
                continue;
            }
            let mut retries = 0;
            let (data, failure) = loop {
                match self.fetcher.get(&url, 1024 * 1024) {
                    Ok(data) => break (Some(data), None),
                    Err(error) => {
                        let (status, reason, transient) = classify_fetch_error(&error.to_string());
                        if transient && retries < FETCH_RETRIES && poll_retries < POLL_RETRIES {
                            retries += 1;
                            poll_retries += 1;
                            std::thread::sleep(FETCH_RETRY_BACKOFF);
                            continue;
                        }
                        let diagnostic = sanitize_diagnostic(&error.to_string());
                        let reason = status.map_or_else(
                            || reason.to_owned(),
                            |code| format!("HTTP {code}: {reason}"),
                        );
                        if matches!(status, Some(429 | 503)) {
                            provider_cooldown = status;
                        }
                        break (None, Some((reason, status, diagnostic)));
                    }
                }
            };
            let data = match data {
                Some(data) => data,
                None => {
                    let (reason, status, diagnostic) = failure.unwrap_or_else(|| {
                        ("request failed".into(), None, "request failed".into())
                    });
                    self.video.kv_put(
                        &format!("channel-result:{}", c.channel_id),
                        &json!({"error":"Could not fetch channel uploads", "reason":reason, "diagnostic":diagnostic}).to_string(),
                    )?;
                    self.log_event(
                        "error",
                        "channel.fetch_failed",
                        json!({"channel_id":c.channel_id, "error":reason, "status":status, "diagnostic":diagnostic}),
                    );
                    continue;
                }
            };
            let items = parse_feed(&String::from_utf8_lossy(&data), &c.channel_id);
            if items.is_empty() {
                self.video.kv_put(
                    &format!("channel-result:{}", c.channel_id),
                    &json!({"error":"No uploads found in channel feed"}).to_string(),
                )?;
                self.log_event(
                    "warn",
                    "channel.empty_feed",
                    json!({"channel_id":c.channel_id}),
                );
                continue;
            }
            let seen_key = format!("channel-seen:{}", c.channel_id);
            let mut seen: HashSet<String> = self
                .video
                .kv_get(&seen_key)?
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let mut queued = 0;
            for item in &items {
                if seen.contains(&item.video_id) {
                    continue;
                }
                if queued < c.max_per_poll {
                    self.ingest_video(item.clone())?;
                    if favourites.contains(&c.channel_id) && settings.favourite_carousel {
                        self.feature_upload(item)?;
                    }
                    let facts = self.facts_for(&item.video_id);
                    let decision = Decision {
                        rule_id: None,
                        rule: Some(format!("channel:{}", c.channel_id)),
                        quality: c.quality,
                        retention_days: c.retention_days,
                    };
                    if c.enabled && settings.auto_prefetch {
                        self.create_entry(&facts, c.quality, &decision, "subscription", c.keep)?;
                    }
                    queued += 1;
                }
                // Do not drain the entire historical feed over successive polls.
                seen.insert(item.video_id.clone());
            }
            // Bounded history covers the current feed; old uploads cannot reappear as new.
            seen.retain(|id| items.iter().any(|i| &i.video_id == id));
            self.video
                .kv_put(&seen_key, &serde_json::to_string(&seen)?)?;
            self.log_event(
                "info",
                "channel.polled",
                json!({"channel_id":c.channel_id,"queued":queued}),
            );
            self.video.kv_put(
                &format!("channel-result:{}", c.channel_id),
                &json!({"queued":queued}).to_string(),
            )?;
        }
        Ok(())
    }
}
