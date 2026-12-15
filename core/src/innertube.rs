//! Fetching what Muninn's watch view shows when the content cache does not have
//! it yet: the watch page's metadata and related videos, and pages of comments
//! through YouTube's own continuation tokens. Plain HTTPS from Rust with a
//! consent cookie; nothing here needs the web views or a login.

use crate::capture::{decode_body, top_level_comment_page};
use crate::content::{KIND_COMMENTS, KIND_META};
use crate::engine::Core;
use crate::error::{Error, Result};
use crate::extract::{self, ContinuationKind};
use crate::model::CommentsIngest;
use crate::util::valid_video_id;
use serde_json::{json, Value};

const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.4 Safari/605.1.15";
/// Continuation state per video: the token for the next page of comments.
pub const KIND_CONT: &str = "comments-cont";
const MAX_PAGE_BYTES: u64 = 16 * 1024 * 1024;

fn page_headers() -> Vec<(&'static str, String)> {
    vec![
        ("User-Agent", UA.to_string()),
        ("Accept-Language", "en-US,en;q=0.9".to_string()),
        ("Accept", "text/html,application/xhtml+xml".to_string()),
        ("Accept-Encoding", "gzip".to_string()),
        // Accepts the EU consent wall.
        ("Cookie", "SOCS=CAI; CONSENT=YES+cb".to_string()),
    ]
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let a = text.find(start)? + start.len();
    let b = text[a..].find(end)? + a;
    Some(&text[a..b])
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct WatchFetch {
    pub title: String,
    pub related: usize,
    pub has_comments_token: bool,
    pub comments: usize,
}

/// Retains the reservation even if the request handler stops awaiting the worker.
pub struct PendingCommentMutation {
    core: std::sync::Arc<Core>,
    slot: usize,
}

impl Drop for PendingCommentMutation {
    fn drop(&mut self) {
        self.core.pending_comment_mutations[self.slot]
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Core {
    pub(crate) fn fetch_watch_metadata(&self, video_id: &str) -> Result<WatchFetch> {
        self.fetch_watch_inner(video_id, false, true)
    }

    /// Fetches the watch page, stores metadata + related videos, remembers the comment
    /// continuation and loads the first page of comments.
    pub fn fetch_watch(&self, video_id: &str) -> Result<WatchFetch> {
        let _gate = self.comment_fetch_gate(video_id);
        self.fetch_watch_inner(video_id, true, true)
    }

    fn fetch_watch_inner(
        &self,
        video_id: &str,
        load_comments: bool,
        require_title: bool,
    ) -> Result<WatchFetch> {
        if !valid_video_id(video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        let url = format!("https://www.youtube.com/watch?v={video_id}&hl=en");
        let resp = self
            .fetcher
            .request("GET", &url, &page_headers(), None, MAX_PAGE_BYTES)?;
        if resp.status != 200 {
            return Err(Error::other(format!(
                "YouTube answered {} for the watch page",
                resp.status
            )));
        }
        let body =
            decode_body(&resp.body, resp.content_encoding.as_deref()).map_err(Error::other)?;
        let html = String::from_utf8_lossy(&body);
        let data = extract::initial_data_from_html(&html);
        let client_version = between(&html, "\"INNERTUBE_CONTEXT_CLIENT_VERSION\":\"", "\"")
            .unwrap_or("2.20260101.00.00")
            .to_string();
        let visitor = between(&html, "\"VISITOR_DATA\":\"", "\"")
            .unwrap_or("")
            .to_string();
        let mut cap = crate::capture::Capture::default();
        if let Some(json) = data.yt_initial_data.as_ref() {
            self.store_video_meta_pub(json, Some(video_id), &mut cap)
                .map_err(Error::other)?;
        }
        if let Some(player) = data.yt_initial_player_response.as_ref() {
            self.store_video_meta_pub(player, Some(video_id), &mut cap)
                .map_err(Error::other)?;
        }
        let token = data
            .yt_initial_data
            .as_ref()
            .and_then(extract::comments_section_token);
        let now = self.now();
        let mut out = WatchFetch {
            has_comments_token: token.is_some(),
            ..WatchFetch::default()
        };
        if let Some(meta) = self.content.get_json(KIND_META, video_id, now)? {
            out.title = meta["title"].as_str().unwrap_or("").to_string();
            out.related = meta["related"].as_array().map_or(0, |r| r.len());
        }
        if load_comments {
            if let Some(token) = token {
                let initial =
                    json!({"token": token, "client_version": client_version, "visitor": visitor});
                out.comments = self.fetch_comment_page(video_id, Some(initial))?;
            }
            // No recognized section token is inconclusive; leave the saved cursor alone.
        }
        if require_title && out.title.trim().is_empty() {
            return Err(Error::other(
                "YouTube returned no data for this video (private, removed or blocked?)",
            ));
        }
        Ok(out)
    }

    fn put_cont(
        &self,
        video_id: &str,
        token: &str,
        client_version: &str,
        visitor: &str,
        fetched: usize,
        generation: Option<&str>,
    ) -> Result<()> {
        let value = json!({"token": token, "client_version": client_version, "visitor": visitor, "fetched": fetched, "generation": generation});
        self.content.put_json(
            KIND_CONT,
            video_id,
            &value,
            (!token.is_empty()).then_some(2 * crate::util::HOUR_MS),
            self.now(),
        )
    }

    pub fn refresh_comments(&self, video_id: &str) -> Result<usize> {
        let _gate = self.comment_fetch_gate(video_id);
        self.rebuild_comment_session(video_id)
    }

    /// Loads the next page of comments for a video and merges it into the cache.
    /// Returns how many comments are stored afterwards; `Ok(0)` when there is no more.
    pub fn load_more_comments(&self, video_id: &str) -> Result<usize> {
        let _gate = self.comment_fetch_gate(video_id);
        self.fetch_comment_page(video_id, None)
    }

    // Serialize the read/merge/publish sequence for each video without holding
    // the SQLite lock during network I/O. Capture writes are guarded by generation.
    fn comment_fetch_slot(&self, video_id: &str) -> usize {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        video_id.hash(&mut hasher);
        (hasher.finish() as usize) % self.comment_fetch_gates.len()
    }

    fn comment_fetch_gate(&self, video_id: &str) -> std::sync::MutexGuard<'_, ()> {
        self.comment_fetch_gates[self.comment_fetch_slot(video_id)]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn try_comment_fetch_gate(
        &self,
        video_id: &str,
    ) -> Option<std::sync::MutexGuard<'_, ()>> {
        let slot = self.comment_fetch_slot(video_id);
        let guard = match self.comment_fetch_gates[slot].try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }?;
        (self.pending_comment_mutations[slot].load(std::sync::atomic::Ordering::SeqCst) == 0)
            .then_some(guard)
    }

    pub fn reserve_comment_mutation(
        self: &std::sync::Arc<Self>,
        video_id: &str,
    ) -> PendingCommentMutation {
        let slot = self.comment_fetch_slot(video_id);
        self.pending_comment_mutations[slot].fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        PendingCommentMutation {
            core: self.clone(),
            slot,
        }
    }

    fn rebuild_comment_session(&self, video_id: &str) -> Result<usize> {
        let watch = self.fetch_watch_inner(video_id, true, false)?;
        if !watch.has_comments_token {
            return Err(Error::other(
                "YouTube did not return a comments cursor; try again later",
            ));
        }
        Ok(watch.comments)
    }

    fn fetch_comment_page(&self, video_id: &str, initial: Option<Value>) -> Result<usize> {
        self.fetch_comment_page_with_budget(video_id, initial, 2)
    }

    fn fetch_comment_page_with_budget(
        &self,
        video_id: &str,
        initial: Option<Value>,
        remaining: usize,
    ) -> Result<usize> {
        let now = self.now();
        let first_page = initial.is_some();
        let state = match initial {
            Some(state) => state,
            None => match self.content.get_json(KIND_CONT, video_id, now)? {
                Some(state) => state,
                None => return self.rebuild_comment_session(video_id),
            },
        };
        let token = state["token"].as_str().unwrap_or("").to_string();
        if !first_page {
            let cached = self.content.get_json(KIND_COMMENTS, video_id, now)?;
            if !cursor_matches_cache(&state, cached.as_ref()) {
                return self.rebuild_comment_session(video_id);
            }
        }
        if token.is_empty() {
            return Ok(0);
        }
        let client_version = state["client_version"]
            .as_str()
            .unwrap_or("2.20260101.00.00")
            .to_string();
        let visitor = state["visitor"].as_str().unwrap_or("").to_string();
        let mut client =
            json!({"clientName": "WEB", "clientVersion": client_version, "hl": "en", "gl": "US"});
        if !visitor.is_empty() {
            client["visitorData"] = json!(visitor);
        }
        let body = json!({"context": {"client": client}, "continuation": token}).to_string();
        let headers = vec![
            ("User-Agent", UA.to_string()),
            ("Content-Type", "application/json".to_string()),
            ("Accept-Encoding", "gzip".to_string()),
            ("Accept-Language", "en-US,en;q=0.9".to_string()),
            ("Origin", "https://www.youtube.com".to_string()),
            ("X-Youtube-Client-Name", "1".to_string()),
            ("X-Youtube-Client-Version", client_version.clone()),
            ("Cookie", "SOCS=CAI; CONSENT=YES+cb".to_string()),
        ];
        let resp = self.fetcher.request(
            "POST",
            "https://www.youtube.com/youtubei/v1/next?prettyPrint=false",
            &headers,
            Some(body.as_bytes()),
            MAX_PAGE_BYTES,
        )?;
        if resp.status != 200 {
            return Err(Error::other(format!(
                "YouTube answered {} for the comments",
                resp.status
            )));
        }
        let raw =
            decode_body(&resp.body, resp.content_encoding.as_deref()).map_err(Error::other)?;
        let json: Value = serde_json::from_slice(&raw)?;
        let page = top_level_comment_page(&json, Some(&token))
            .ok_or_else(|| Error::other("YouTube returned an unrecognized comments page"))?;
        if first_page && page.comments.comments.is_empty() {
            if let Some(next) = &page.next {
                if remaining == 0 || next == &token {
                    return Err(Error::other(
                        "YouTube did not confirm the first comments page",
                    ));
                }
                let mut recovery = state;
                recovery["token"] = json!(next);
                let budget = remaining - 1;
                return self.fetch_comment_page_with_budget(video_id, Some(recovery), budget);
            }
        }
        self.remember_reply_tokens(video_id, &json, &state)?;
        let verified_empty = page.next.is_none() && page.comments.comments.is_empty();
        let next = page.next;
        let prefix = state["fetched"].as_u64().unwrap_or(0) as usize;
        let generation = state["generation"].as_str();
        let result = match self.ingest_comment_session_page(
            CommentsIngest {
                video_id: video_id.into(),
                captured_at: Some(now),
                total: page.comments.total,
                comments: page.comments.comments,
            },
            first_page,
            Some(prefix),
            if first_page { None } else { generation },
            verified_empty,
        ) {
            Ok(result) => result,
            Err(Error::Conflict(_)) if !first_page => {
                return self.rebuild_comment_session(video_id);
            }
            Err(err) => return Err(err),
        };
        let generation = result["generation"].as_str();
        let fetched = result["fetched"].as_u64().unwrap_or_default() as usize;
        let stored = result["stored"].as_u64().unwrap_or_default() as usize;
        let next = next.filter(|_| fetched < crate::ingest::MAX_COMMENTS);
        self.put_cont(
            video_id,
            next.as_deref().unwrap_or(""),
            &client_version,
            &visitor,
            fetched,
            generation,
        )?;
        Ok(stored)
    }

    fn reply_key(video: &str, comment: &str) -> String {
        format!("{video}:{comment}")
    }

    fn remember_reply_tokens(&self, video: &str, page: &Value, context: &Value) -> Result<()> {
        for (parent, token) in extract::comment_reply_tokens(page) {
            let key = Self::reply_key(video, &parent);
            if self
                .content
                .get_json("comment-replies", &key, self.now())?
                .is_some()
            {
                continue;
            }
            let mut state = context.clone();
            state["token"] = json!(token);
            state["comments"] = json!([]);
            self.content.put_json(
                "comment-replies",
                &key,
                &state,
                Some(2 * crate::util::HOUR_MS),
                self.now(),
            )?;
        }
        Ok(())
    }

    pub fn load_replies(&self, video: &str, comment: &str, more: bool) -> Result<Value> {
        if !valid_video_id(video) || comment.is_empty() || comment.len() > 200 {
            return Err(Error::bad("invalid video or comment id"));
        }
        let key = Self::reply_key(video, comment);
        if self
            .content
            .get_json("comment-replies", &key, self.now())?
            .is_none()
        {
            self.fetch_watch(video)?;
        }
        let mut state = self
            .content
            .get_json("comment-replies", &key, self.now())?
            .ok_or_else(|| {
                Error::not_found(
                    "reply link expired or unavailable; refresh comments and try again",
                )
            })?;
        let token = state["token"].as_str().unwrap_or("").to_string();
        if (!state["loaded"].as_bool().unwrap_or(false) || more) && !token.is_empty() {
            let version = state["client_version"]
                .as_str()
                .unwrap_or("2.20260101.00.00");
            let body = json!({"context":{"client":{"clientName":"WEB","clientVersion":version,"hl":"en","gl":"US","visitorData":state["visitor"]}},"continuation":token}).to_string();
            let headers = vec![
                ("User-Agent", UA.to_string()),
                ("Content-Type", "application/json".into()),
                ("Cookie", "SOCS=CAI; CONSENT=YES+cb".into()),
                ("X-Youtube-Client-Name", "1".into()),
                ("X-Youtube-Client-Version", version.into()),
                ("Origin", "https://www.youtube.com".into()),
            ];
            let resp = self.fetcher.request(
                "POST",
                "https://www.youtube.com/youtubei/v1/next?prettyPrint=false",
                &headers,
                Some(body.as_bytes()),
                MAX_PAGE_BYTES,
            )?;
            if resp.status != 200 {
                return Err(Error::other(format!(
                    "YouTube answered {} for replies",
                    resp.status
                )));
            }
            let raw =
                decode_body(&resp.body, resp.content_encoding.as_deref()).map_err(Error::other)?;
            let page: Value = serde_json::from_slice(&raw)?;
            let mut all: Vec<crate::model::Comment> =
                serde_json::from_value(state["comments"].clone()).unwrap_or_default();
            let mut seen: std::collections::HashSet<String> =
                all.iter().map(extract::comment_key).collect();
            for mut c in extract::extract_comments(&page).comments {
                c.is_reply = Some(true);
                if seen.insert(extract::comment_key(&c)) && all.len() < crate::ingest::MAX_COMMENTS
                {
                    all.push(c);
                }
            }
            let next = extract::extract_comment_continuations(&page)
                .into_iter()
                .find(|c| c.kind == ContinuationKind::Page && c.token != token)
                .map(|c| c.token)
                .unwrap_or_default();
            state["token"] = json!(next);
            state["comments"] = json!(all);
            state["loaded"] = json!(true);
            self.content.put_json(
                "comment-replies",
                &key,
                &state,
                Some(2 * crate::util::HOUR_MS),
                self.now(),
            )?;
        }
        Ok(
            json!({"comments":state["comments"],"has_more":state["token"].as_str().is_some_and(|s|!s.is_empty())}),
        )
    }

    /// True when a "load more" would fetch something.
    pub fn has_more_comments(&self, video_id: &str) -> bool {
        self.has_more_comments_at(video_id, self.now())
    }

    fn has_more_comments_at(&self, video_id: &str, now: i64) -> bool {
        let state = self
            .content
            .get_json(KIND_CONT, video_id, now)
            .ok()
            .flatten();
        if state.as_ref().is_some_and(|state| {
            state["token"]
                .as_str()
                .is_some_and(|token| !token.is_empty())
        }) {
            return true;
        }
        let cached = self
            .content
            .get_json(KIND_COMMENTS, video_id, now)
            .ok()
            .flatten();
        match state {
            Some(state) => !cursor_matches_cache(&state, cached.as_ref()),
            None => cached.is_some_and(|entry| {
                entry["comments"]
                    .as_array()
                    .is_some_and(|comments| !comments.is_empty())
            }),
        }
    }
}

fn cursor_matches_cache(state: &Value, cached: Option<&Value>) -> bool {
    cached
        .and_then(|cache| cache["generation"].as_str())
        .is_some_and(|generation| state["generation"].as_str() == Some(generation))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::testutil::test_core;
    use crate::ytdlp::{Fetcher, HttpResponse};
    use std::sync::{Arc, Mutex};

    struct Fake {
        calls: Mutex<Vec<(String, String)>>,
        page: String,
        comments: String,
    }

    impl Fetcher for Fake {
        fn get(&self, url: &str, _max: u64) -> Result<Vec<u8>> {
            Err(Error::other(format!("unexpected GET {url}")))
        }
        fn request(
            &self,
            method: &str,
            url: &str,
            headers: &[(&str, String)],
            body: Option<&[u8]>,
            _max: u64,
        ) -> Result<HttpResponse> {
            self.calls
                .lock()
                .unwrap()
                .push((method.to_string(), url.to_string()));
            assert!(
                headers
                    .iter()
                    .any(|(k, v)| *k == "Cookie" && v.contains("SOCS")),
                "consent cookie is sent"
            );
            if method == "POST" {
                let b: Value = serde_json::from_slice(body.unwrap()).unwrap();
                assert_eq!(b["continuation"], "TOKEN-1");
                assert_eq!(b["context"]["client"]["clientVersion"], "2.20261015.01.00");
                return Ok(HttpResponse {
                    status: 200,
                    content_encoding: None,
                    body: self.comments.clone().into_bytes(),
                });
            }
            Ok(HttpResponse {
                status: 200,
                content_encoding: None,
                body: self.page.clone().into_bytes(),
            })
        }
    }

    fn comment(id: &str) -> Value {
        json!({"commentThreadRenderer": {"comment": {"commentRenderer": {"commentId": id, "authorText": {"simpleText": "Alice"},
            "contentText": {"runs": [{"text": format!("text {id}")}]}, "voteCount": {"simpleText": "3"}, "publishedTimeText": {"runs": [{"text": "1 day ago"}]}}}}})
    }

    #[test]
    fn watch_page_then_comments_land_in_the_cache() {
        let data = json!({
            "currentVideoEndpoint": {"watchEndpoint": {"videoId": "aaaaaaaaaaa"}},
            "contents": {"twoColumnWatchNextResults": {
                "results": {"results": {"contents": [
                    {"videoPrimaryInfoRenderer": {"title": {"runs": [{"text": "A fine video"}]}}},
                    {"itemSectionRenderer": {"sectionIdentifier": "comment-item-section", "contents": [{"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "TOKEN-1"}}}}]}}]}},
                "secondaryResults": {"secondaryResults": {"results": [{"compactVideoRenderer": {"videoId": "ccccccccccc", "title": {"simpleText": "Next up"}, "lengthText": {"simpleText": "2:00"}}}]}}}}});
        let page = format!(
            r#"<html><script>var ytInitialData = {data};</script>"INNERTUBE_CONTEXT_CLIENT_VERSION":"2.20261015.01.00","VISITOR_DATA":"vis"</html>"#
        );
        let comments = json!({"onResponseReceivedEndpoints": [
            {"reloadContinuationItemsCommand": {
                "slot": "RELOAD_CONTINUATION_SLOT_BODY",
                "continuationItems": [comment("c1"), comment("c2")]
            }},
            {"appendContinuationItemsAction": {
                "targetId": "comment-replies-item-c1",
                "continuationItems": [comment("reply"), {"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "REPLY"}}
                }}]
            }},
            {"appendContinuationItemsAction": {
                "slot": "RELOAD_CONTINUATION_SLOT_BODY",
                "continuationItems": [{"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "TOKEN-2"}}
                }}]
            }}
        ]})
        .to_string();
        let fake = Arc::new(Fake {
            calls: Mutex::new(vec![]),
            page,
            comments,
        });
        let (_d, core) = test_core(None, Some(fake.clone()));
        let title = core.fetch_watch_metadata("aaaaaaaaaaa").unwrap();
        assert_eq!(title.title, "A fine video");
        assert!(!core.has_more_comments("aaaaaaaaaaa"));
        assert!(!core.content.has(KIND_COMMENTS, "aaaaaaaaaaa", core.now()));
        assert!(core
            .video
            .entries_for_video("aaaaaaaaaaa")
            .unwrap()
            .is_empty());

        let out = core.fetch_watch("aaaaaaaaaaa").unwrap();
        assert_eq!(out.title, "A fine video");
        assert_eq!(out.related, 1);
        assert!(out.has_comments_token);
        assert_eq!(out.comments, 2, "{out:?}");
        let cursor = core
            .content
            .get_json(KIND_CONT, "aaaaaaaaaaa", core.now())
            .unwrap()
            .unwrap();
        assert_eq!(cursor["token"], "TOKEN-2");
        let stored = core
            .content
            .get_json(KIND_COMMENTS, "aaaaaaaaaaa", core.now())
            .unwrap()
            .unwrap();
        assert_eq!(stored["comments"][0]["author"], "Alice");
        assert_eq!(fake.calls.lock().unwrap().len(), 3);
    }

    #[test]
    fn comment_pages_and_reply_threads_have_separate_continuations_and_caches() {
        struct ThreadFake {
            calls: Mutex<Vec<String>>,
        }
        fn cir(token: &str) -> Value {
            json!({"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":token}}}})
        }
        impl Fetcher for ThreadFake {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                unreachable!()
            }
            fn request(
                &self,
                method: &str,
                _: &str,
                _: &[(&str, String)],
                body: Option<&[u8]>,
                _: u64,
            ) -> Result<HttpResponse> {
                if method == "GET" {
                    let data = json!({"currentVideoEndpoint":{"watchEndpoint":{"videoId":"aaaaaaaaaaa"}},"contents":{"twoColumnWatchNextResults":{"results":{"results":{"contents":[{"videoPrimaryInfoRenderer":{"title":{"simpleText":"Example"}}},{"itemSectionRenderer":{"sectionIdentifier":"comment-item-section","contents":[cir("SECTION")]}}]}}}}});
                    return Ok(HttpResponse {
                        status: 200,
                        content_encoding: None,
                        body: format!("<script>var ytInitialData = {data};</script>").into_bytes(),
                    });
                }
                let b: Value = serde_json::from_slice(body.unwrap()).unwrap();
                let token = b["continuation"].as_str().unwrap();
                self.calls.lock().unwrap().push(token.into());
                let items = match token {
                    "SECTION" => {
                        let mut c = comment("parent");
                        c["commentThreadRenderer"]["replies"] =
                            json!({"commentRepliesRenderer":{"contents":[cir("REPLY1")]}});
                        vec![c, cir("PAGE2")]
                    }
                    "PAGE2" => vec![comment("second")],
                    "REPLY1" => vec![
                        json!({"commentRenderer":{"commentId":"reply1","authorText":{"simpleText":"Bob"},"contentText":{"simpleText":"A reply"}}}),
                        cir("REPLY2"),
                    ],
                    "REPLY2" => vec![
                        json!({"commentRenderer":{"commentId":"reply2","authorText":{"simpleText":"Carol"},"contentText":{"simpleText":"Another reply"}}}),
                    ],
                    other => panic!("unexpected token {other}"),
                };
                let value = json!({"onResponseReceivedEndpoints":[{"appendContinuationItemsAction":{"targetId":"comments-section","continuationItems":items}}]});
                Ok(HttpResponse {
                    status: 200,
                    content_encoding: None,
                    body: value.to_string().into_bytes(),
                })
            }
        }
        let fake = Arc::new(ThreadFake {
            calls: Mutex::new(Vec::new()),
        });
        let (_d, c) = test_core(None, Some(fake.clone()));
        assert_eq!(c.fetch_watch("aaaaaaaaaaa").unwrap().comments, 1);
        let replies = c.load_replies("aaaaaaaaaaa", "parent", false).unwrap();
        assert_eq!(replies["comments"].as_array().unwrap().len(), 1);
        assert_eq!(replies["has_more"], true);
        c.load_replies("aaaaaaaaaaa", "parent", false).unwrap();
        assert_eq!(
            fake.calls.lock().unwrap().len(),
            2,
            "opening cached replies doesn't refetch"
        );
        assert_eq!(c.load_more_comments("aaaaaaaaaaa").unwrap(), 2);
        assert!(!c.has_more_comments("aaaaaaaaaaa"));
        let replies = c.load_replies("aaaaaaaaaaa", "parent", true).unwrap();
        assert_eq!(replies["comments"].as_array().unwrap().len(), 2);
        assert_eq!(replies["has_more"], false);
        assert_eq!(
            *fake.calls.lock().unwrap(),
            vec!["SECTION", "REPLY1", "PAGE2", "REPLY2"]
        );
        assert_eq!(
            c.video_detail("aaaaaaaaaaa").unwrap()["comments"]["comments"]
                .as_array()
                .unwrap()
                .len(),
            2,
            "replies never consume top-level pagination"
        );
    }

    #[test]
    fn a_header_only_continuation_does_not_replace_a_saved_cursor() {
        let fake = Arc::new(Fake {
            calls: Mutex::new(vec![]),
            page: String::new(),
            comments: json!({"onResponseReceivedActions": [{"reloadContinuationItemsCommand": {
                "targetId": "comments-section",
                "continuationItems": [{"commentsHeaderRenderer": {}}, {"auxiliaryRenderer": {}}]
            }}]})
            .to_string(),
        });
        let (_d, core) = test_core(None, Some(fake));
        let id = "aaaaaaaaaaa";
        let version = "2.20261015.01.00";
        core.put_cont(id, "saved", version, "", 1, None).unwrap();
        assert!(core
            .fetch_comment_page(
                id,
                Some(json!({"token": "TOKEN-1", "client_version": version})),
            )
            .is_err());
        let cursor = core.content.get_json(KIND_CONT, id, core.now()).unwrap();
        assert_eq!(cursor.unwrap()["token"], "saved");
    }

    #[test]
    fn malformed_comments_commands_do_not_retire_the_saved_cursor() {
        let header = |items| {
            json!({"reloadContinuationItemsCommand": {
                "targetId": "comments-section", "slot": "RELOAD_CONTINUATION_SLOT_HEADER",
                "continuationItems": items
            }})
        };
        let body = |items| {
            json!({"appendContinuationItemsAction": {
                "targetId": "comments-section", "continuationItems": items
            }})
        };
        let anonymous_header = |items| {
            json!({"reloadContinuationItemsCommand": {
                "slot": "RELOAD_CONTINUATION_SLOT_HEADER", "continuationItems": items
            }})
        };
        let malformed_commands = [
            vec![
                header(json!([{"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "next"}}
                }}])),
                body(json!([comment("root")])),
            ],
            vec![
                anonymous_header(json!([null])),
                body(json!([comment("root")])),
            ],
            vec![
                body(json!([comment("root")])),
                json!({"reloadContinuationItemsCommand": {
                    "slot": null, "continuationItems": [{"commentsHeaderRenderer": null}]
                }}),
            ],
            vec![
                body(json!([comment("root")])),
                json!({"reloadContinuationItemsCommand": {
                    "continuationItems": [{"commentsHeaderRenderer": null}]
                }}),
            ],
            vec![
                body(json!([comment("root")])),
                json!({"reloadContinuationItemsCommand": {
                    "continuationItems": [{"commentsHeaderRenderer": {}}, null]
                }}),
            ],
            vec![
                anonymous_header(Value::Null),
                body(json!([comment("root")])),
            ],
            vec![body(json!([
                {"commentRenderer": {"commentId": "reply"}},
                {"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "reply-next"}}
                }}
            ]))],
            vec![header(json!([null])), body(json!([comment("root")]))],
            vec![body(json!([comment("root"), {}]))],
            vec![
                body(json!([comment("root")])),
                json!({"reloadContinuationItemsCommand": {
                    "slot": null, "continuationItems": [{"continuationItemRenderer": {
                        "continuationEndpoint": {"continuationCommand": {"token": "next"}}
                    }}]
                }}),
            ],
            vec![
                body(json!([comment("root")])),
                json!({"reloadContinuationItemsCommand": {
                    "slot": "RELOAD_CONTINUATION_SLOT_HEADER", "continuationItems": [{
                        "continuationItemRenderer": {
                            "continuationEndpoint": {"continuationCommand": {"token": "next"}}
                        }
                    }]
                }}),
            ],
            vec![
                body(json!([comment("root")])),
                json!({"reloadContinuationItemsCommand": {
                    "continuationItems": {"continuationItemRenderer": {
                        "continuationEndpoint": {"continuationCommand": {"token": "next"}}
                    }}
                }}),
            ],
            vec![json!({"reloadContinuationItemsCommand": {
                "targetId": "comments-section", "slot": null, "continuationItems": []
            }})],
            vec![
                body(json!([comment("root")])),
                json!({"reloadContinuationItemsCommand": {
                    "slot": "RELOAD_CONTINUATION_SLOT_HEADER",
                    "continuationItems": [{"commentsHeaderRenderer": null}]
                }}),
            ],
        ];
        let malformed_container = json!({
            "onResponseReceivedActions": [body(json!([comment("root")]))],
            "onResponseReceivedEndpoints": {"appendContinuationItemsAction": {
                "targetId": "comments-section", "continuationItems": [{"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "next"}}
                }}]
            }}
        });
        let responses = malformed_commands
            .into_iter()
            .map(|commands| json!({"onResponseReceivedActions": commands}))
            .chain(std::iter::once(malformed_container));
        for response in responses {
            let fake = Arc::new(Fake {
                calls: Mutex::new(vec![]),
                page: String::new(),
                comments: response.to_string(),
            });
            let (_d, core) = test_core(None, Some(fake));
            let id = "aaaaaaaaaaa";
            let version = "2.20261015.01.00";
            core.put_cont(id, "saved", version, "", 1, None).unwrap();
            assert!(core
                .fetch_comment_page(
                    id,
                    Some(json!({"token": "TOKEN-1", "client_version": version})),
                )
                .is_err());
            let cursor = core.content.get_json(KIND_CONT, id, core.now()).unwrap();
            assert_eq!(cursor.unwrap()["token"], "saved");
            assert!(core
                .content
                .get_json(KIND_COMMENTS, id, core.now())
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn an_inconclusive_rebuild_returns_an_error_without_discarding_the_saved_cursor() {
        let fake = Arc::new(Fake {
            calls: Mutex::new(vec![]),
            page: r#"<script>var ytInitialPlayerResponse = {"videoDetails":{"videoId":"aaaaaaaaaaa","title":"Example"}};</script>"#.into(),
            comments: String::new(),
        });
        let (_d, core) = test_core(None, Some(fake));
        let id = "aaaaaaaaaaa";
        core.ingest_comments(CommentsIngest {
            video_id: id.into(),
            ..CommentsIngest::default()
        })
        .unwrap();
        for token in ["saved", ""] {
            core.put_cont(id, token, "2.20261015.01.00", "", 1, None)
                .unwrap();
            assert!(core.has_more_comments(id));
            for result in [core.load_more_comments(id), core.refresh_comments(id)] {
                let error = result.unwrap_err();
                assert!(error
                    .to_string()
                    .contains("did not return a comments cursor"));
            }
            let cursor = core.content.get_json(KIND_CONT, id, core.now()).unwrap();
            assert_eq!(cursor.unwrap()["token"], token);
        }
    }

    #[test]
    fn only_a_usable_cursor_expires_while_its_comments_are_retained() {
        let (_d, core) = test_core(None, None);
        let id = "aaaaaaaaaaa";
        let version = "2.20261015.01.00";
        core.ingest_comments(CommentsIngest {
            video_id: id.into(),
            comments: vec![crate::model::Comment {
                text: "Retained comment".into(),
                ..Default::default()
            }],
            ..CommentsIngest::default()
        })
        .unwrap();
        let cached = core
            .content
            .get_json(KIND_COMMENTS, id, core.now())
            .unwrap();
        let generation = cached.as_ref().unwrap()["generation"].as_str().unwrap();
        core.put_cont(id, "", version, "", 1, Some(generation))
            .unwrap();
        assert!(!core.has_more_comments_at(id, core.now() + 3 * crate::util::HOUR_MS));
        core.put_cont(id, "next", version, "", 1, Some(generation))
            .unwrap();
        let later = core.now() + 3 * crate::util::HOUR_MS;
        assert!(core
            .content
            .get_json(KIND_CONT, id, later)
            .unwrap()
            .is_none());
        assert!(core.has_more_comments_at(id, later));
    }

    #[test]
    fn detail_does_not_confirm_a_cursor_while_comment_fetch_holds_the_gate() {
        let (_d, core) = test_core(None, None);
        let id = "aaaaaaaaaaa";
        let gate = core.comment_fetch_gate(id);
        assert!(core.video_detail(id).unwrap()["has_more_comments"].is_null());
        drop(gate);
        let queued = core.reserve_comment_mutation(id);
        assert!(core.video_detail(id).unwrap()["has_more_comments"].is_null());
        drop(queued);
        assert_eq!(core.video_detail(id).unwrap()["has_more_comments"], false);
    }

    #[test]
    fn retained_comments_without_a_cursor_offer_recovery() {
        let (_d, core) = test_core(None, None);
        let id = "aaaaaaaaaaa";
        assert!(!core.has_more_comments(id));
        core.ingest_comments(CommentsIngest {
            video_id: id.into(),
            comments: vec![crate::model::Comment {
                text: "Retained comment".into(),
                ..Default::default()
            }],
            ..CommentsIngest::default()
        })
        .unwrap();
        assert!(core.has_more_comments(id));
    }

    #[test]
    fn a_comments_refresh_does_not_require_a_title() {
        let data = json!({"contents": {"twoColumnWatchNextResults": {"results": {"results": {"contents": [{"itemSectionRenderer": {
            "sectionIdentifier": "comment-item-section", "contents": [{
                "continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "TOKEN-1"}}
                }
            }]
        }}]}}}}});
        let fake = Arc::new(Fake {
            calls: Mutex::new(vec![]),
            page: format!(
                r#"<script>var ytInitialData = {data};</script>"INNERTUBE_CONTEXT_CLIENT_VERSION":"2.20261015.01.00""#
            ),
            comments: json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {
                "targetId": "comments-section", "continuationItems": [comment("root")]
            }}]})
            .to_string(),
        });
        let (_d, core) = test_core(None, Some(fake.clone()));
        let id = "aaaaaaaaaaa";
        assert!(core.fetch_watch_metadata(id).is_err());
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
        assert_eq!(core.refresh_comments(id).unwrap(), 1);
    }

    #[test]
    fn a_continuation_only_first_page_can_reach_a_confirmed_page() {
        struct RecoveryFake(Mutex<Vec<String>>);
        impl Fetcher for RecoveryFake {
            fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
                unreachable!()
            }

            fn request(
                &self,
                _: &str,
                _: &str,
                _: &[(&str, String)],
                body: Option<&[u8]>,
                _: u64,
            ) -> Result<HttpResponse> {
                let request: Value = serde_json::from_slice(body.unwrap()).unwrap();
                let token = request["continuation"].as_str().unwrap();
                self.0.lock().unwrap().push(token.to_owned());
                let items = match token {
                    "TOKEN-1" => vec![json!({"continuationItemRenderer": {
                        "continuationEndpoint": {"continuationCommand": {"token": "TOKEN-2"}}
                    }})],
                    "TOKEN-2" => vec![comment("recovered")],
                    _ => panic!("unexpected token {token}"),
                };
                Ok(HttpResponse {
                    status: 200,
                    content_encoding: None,
                    body: json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {
                        "targetId": "comments-section", "continuationItems": items
                    }}]})
                    .to_string()
                    .into_bytes(),
                })
            }
        }
        let fake = Arc::new(RecoveryFake(Mutex::new(Vec::new())));
        let (_d, core) = test_core(None, Some(fake.clone()));
        let id = "aaaaaaaaaaa";
        let initial = json!({"token": "TOKEN-1", "client_version": "2.20261015.01.00"});
        assert_eq!(core.fetch_comment_page(id, Some(initial)).unwrap(), 1);
        assert_eq!(*fake.0.lock().unwrap(), vec!["TOKEN-1", "TOKEN-2"]);
        assert!(core.content.is_fresh(KIND_COMMENTS, id, core.now()));
    }

    #[test]
    fn a_verified_empty_first_page_is_fresh() {
        let fake = Arc::new(Fake {
            calls: Mutex::new(vec![]),
            page: String::new(),
            comments: json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {
                "targetId": "comments-section", "continuationItems": []
            }}]})
            .to_string(),
        });
        let (_d, core) = test_core(None, Some(fake));
        let id = "aaaaaaaaaaa";
        core.ingest_comments(CommentsIngest {
            video_id: id.into(),
            ..CommentsIngest::default()
        })
        .unwrap();
        assert!(!core.content.is_fresh(KIND_COMMENTS, id, core.now()));
        let initial = json!({"token": "TOKEN-1", "client_version": "2.20261015.01.00"});
        assert_eq!(core.fetch_comment_page(id, Some(initial)).unwrap(), 0);
        assert!(core.content.is_fresh(KIND_COMMENTS, id, core.now()));
        assert!(!core.has_more_comments(id));
    }

    #[test]
    fn a_missing_video_is_an_error_not_an_empty_page() {
        let fake = Arc::new(Fake {
            calls: Mutex::new(vec![]),
            page: "<html>nothing here</html>".into(),
            comments: String::new(),
        });
        let (_d, core) = test_core(None, Some(fake));
        assert!(core.fetch_watch("aaaaaaaaaaa").is_err());
        assert!(core.fetch_watch("../evil").is_err());
    }
}
