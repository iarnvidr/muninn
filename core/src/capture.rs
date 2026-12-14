//! What the proxy does with a decrypted YouTube response: classify it, extract
//! the videos / metadata / comments with the defensive parsers in `extract`, and
//! store them in the content cache. Never fails the page: every problem is
//! reported in the returned [`Capture`] and the caller just logs it.

#[cfg(test)]
use crate::content::{KIND_COMMENTS, KIND_META};
use crate::engine::Core;
use crate::extract::{self, Kind};
use crate::model::*;
use crate::util::valid_video_id;
use serde::Serialize;
use serde_json::Value;
use std::io::Read;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Capture {
    pub ts: i64,
    pub url: String,
    /// "browse", "search", "next", "player", "html" or "ignored".
    pub what: String,
    pub kind: Option<String>,
    pub items: usize,
    pub comments: usize,
    pub video_id: Option<String>,
    pub snapshot_id: Option<i64>,
    pub note: Option<String>,
}

pub struct CaptureInput<'a> {
    pub url: &'a str,
    pub referer: Option<&'a str>,
    pub request_body: Option<&'a [u8]>,
    pub body: &'a [u8],
    pub content_type: Option<&'a str>,
    pub content_encoding: Option<&'a str>,
}

/// Decodes a captured body (identity or gzip; the proxy asks for gzip).
pub fn decode_body(body: &[u8], encoding: Option<&str>) -> Result<Vec<u8>, String> {
    match encoding.map(|e| e.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("identity") => Ok(body.to_vec()),
        Some("gzip") | Some("x-gzip") => {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(body)
                .take(64 * 1024 * 1024)
                .read_to_end(&mut out)
                .map_err(|e| format!("gzip: {e}"))?;
            Ok(out)
        }
        Some(other) => Err(format!("unsupported content-encoding {other}")),
    }
}

fn is_watch_or_feed_html(url: &str) -> bool {
    let Some(u) = extract::parse_url(url) else {
        return false;
    };
    let host = u.host.as_str();
    (host == "www.youtube.com" || host == "youtube.com" || host == "m.youtube.com")
        && !u.path.starts_with("/s/")
        && !u.path.starts_with("/embed")
}

pub(crate) struct TopLevelCommentPage {
    pub comments: extract::ExtractedComments,
    pub next: Option<String>,
    reload: bool,
}

fn continuation_actions(json: &Value) -> Result<impl Iterator<Item = &Value>, ()> {
    let mut containers = [None, None];
    for (container, key) in containers
        .iter_mut()
        .zip(["onResponseReceivedEndpoints", "onResponseReceivedActions"])
    {
        if let Some(value) = json.get(key) {
            *container = Some(value.as_array().ok_or(())?);
        }
    }
    Ok(containers.into_iter().flatten().flatten())
}

/// Classify response commands before examining their contents. Only direct
/// continuation items and the root renderer of a thread belong to this page.
pub(crate) fn top_level_comment_page(
    json: &Value,
    requested: Option<&str>,
) -> Option<TopLevelCommentPage> {
    classify_comment_page(json, requested).ok().flatten()
}

fn classify_comment_page(
    json: &Value,
    requested: Option<&str>,
) -> Result<Option<TopLevelCommentPage>, ()> {
    let mut verified = false;
    let mut reload = false;
    let mut empty_reload = false;
    let mut roots = Vec::new();
    let mut headers = Vec::new();
    let mut cursors = Vec::new();
    let mut anonymous_cursors = Vec::new();
    let mut has_anonymous_body = false;
    let mut has_targeted_body = false;
    let mut has_targetless_body = false;
    for action in continuation_actions(json)? {
        for (command, replaces) in [
            ("reloadContinuationItemsCommand", true),
            ("appendContinuationItemsAction", false),
        ] {
            let page = &action[command];
            let target = match page.get("targetId") {
                None => None,
                Some(Value::String(target)) => Some(target.as_str()),
                _ => return Err(()),
            };
            let section = matches!(
                target,
                Some("comments-section" | "engagement-panel-comments-section")
            );
            if target.is_some() && !section {
                continue;
            }
            let items = &page["continuationItems"];
            let item_has_evidence = |item: &Value| {
                [
                    "commentThreadRenderer",
                    "commentRenderer",
                    "commentViewModel",
                    "continuationItemRenderer",
                ]
                .iter()
                .any(|key| item.get(*key).is_some())
            };
            let has_evidence = || {
                items.as_array().map_or_else(
                    || item_has_evidence(items),
                    |items| items.iter().any(item_has_evidence),
                )
            };
            let header_evidence = items.get("commentsHeaderRenderer").is_some()
                || items.as_array().is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item.get("commentsHeaderRenderer").is_some())
                });
            let slot = match page.get("slot") {
                None => None,
                Some(Value::String(slot))
                    if matches!(
                        slot.as_str(),
                        "RELOAD_CONTINUATION_SLOT_HEADER" | "RELOAD_CONTINUATION_SLOT_BODY"
                    ) =>
                {
                    Some(slot.as_str())
                }
                _ if section || has_evidence() || header_evidence => return Err(()),
                _ => continue,
            };
            let Some(items) = items.as_array() else {
                if section || has_evidence() || header_evidence || slot.is_some() {
                    return Err(());
                }
                continue;
            };
            if (header_evidence && !valid_comment_items(items))
                || items.iter().any(|item| {
                    item.get("commentsHeaderRenderer")
                        .is_some_and(|header| !header.is_object())
                })
            {
                return Err(());
            }
            if slot == Some("RELOAD_CONTINUATION_SLOT_HEADER") {
                let comments_header = section || header_evidence;
                if !valid_comment_items(items)
                    || has_evidence()
                    || (comments_header
                        && items.iter().any(|item| {
                            !item.as_object().is_some_and(|fields| {
                                fields.len() == 1 && fields.contains_key("commentsHeaderRenderer")
                            })
                        }))
                {
                    return Err(());
                }
            }
            headers.extend(
                items
                    .iter()
                    .filter_map(|item| item.get("commentsHeaderRenderer")),
            );
            if slot == Some("RELOAD_CONTINUATION_SLOT_HEADER") {
                continue;
            }
            let anonymous_body = target.is_none() && slot == Some("RELOAD_CONTINUATION_SLOT_BODY");
            has_targeted_body |= section;
            has_targetless_body |= anonymous_body;
            let legacy_body = items
                .iter()
                .any(|item| item.get("commentThreadRenderer").is_some());
            if !section
                && !anonymous_body
                && !legacy_body
                && items
                    .iter()
                    .any(|item| item.get("commentViewModel").is_some())
            {
                return Err(());
            }
            let scoped_body = section || anonymous_body || legacy_body;
            if scoped_body && !valid_comment_items(items) {
                return Err(());
            }
            let before = roots.len();
            if scoped_body {
                roots.extend(items.iter().filter(|item| is_comment_root(item)));
            }
            let has_thread = roots.len() != before;
            has_targetless_body |= target.is_none() && has_thread;
            let has_cursor = items
                .iter()
                .any(|item| item.get("continuationItemRenderer").is_some());
            let unowned_cursor = target.is_none() && !has_thread && has_cursor;
            if has_thread || section || unowned_cursor {
                let mixed_header = !has_thread
                    && has_cursor
                    && items
                        .iter()
                        .any(|item| item.get("commentsHeaderRenderer").is_some());
                // A targetless split has no section identifier of its own. Only
                // a cursor-only BODY can accompany a legacy anonymous root body.
                let ambiguous_split = unowned_cursor
                    && (!anonymous_body
                        || items
                            .iter()
                            .any(|item| item.get("continuationItemRenderer").is_none()));
                let tokens = items
                    .iter()
                    .filter_map(|item| item.get("continuationItemRenderer"))
                    .map(|renderer| {
                        extract::unambiguous_continuation_token(renderer)
                            .filter(|token| Some(token.as_str()) != requested)
                    })
                    .collect::<Option<Vec<_>>>();
                let Some(tokens) = tokens.filter(|_| !mixed_header && !ambiguous_split) else {
                    if has_thread || section {
                        return Err(());
                    }
                    if unowned_cursor {
                        anonymous_cursors.push(None);
                    }
                    continue;
                };
                if has_thread || (section && (items.is_empty() || !tokens.is_empty())) {
                    verified = true;
                    reload |= replaces && has_thread;
                    empty_reload |= replaces && section && items.is_empty();
                    has_anonymous_body |= has_thread && anonymous_body;
                    cursors.extend(tokens);
                } else if anonymous_body {
                    anonymous_cursors.extend(tokens.into_iter().map(Some));
                }
            }
        }
    }
    if has_targeted_body && has_targetless_body {
        return Err(());
    }
    if !verified {
        return if has_targetless_body || !anonymous_cursors.is_empty() {
            Err(())
        } else {
            Ok(None)
        };
    }
    if !anonymous_cursors.is_empty() {
        if !has_anonymous_body {
            // We cannot prove the split belongs to this section, but also
            // cannot prove that the identified body is terminal without it.
            return Err(());
        }
        cursors.extend(
            anonymous_cursors
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .ok_or(())?,
        );
    }
    let next = cursors.first().cloned();
    if cursors.iter().any(|token| Some(token) != next.as_ref()) {
        return Err(());
    }
    reload |= empty_reload && roots.is_empty() && next.is_none();
    let comments =
        extract::extract_comment_roots(&roots, &headers, &json["frameworkUpdates"]).ok_or(())?;
    Ok(Some(TopLevelCommentPage {
        comments,
        next,
        reload,
    }))
}

fn is_comment_root(item: &Value) -> bool {
    item.get("commentThreadRenderer").is_some() || item.get("commentViewModel").is_some()
}

fn valid_comment_items(items: &[Value]) -> bool {
    items.iter().all(extract::valid_top_level_comment_item)
}

fn initial_watch_comments(json: &Value) -> Option<extract::ExtractedComments> {
    let contents = &json["contents"];
    if !(contents["twoColumnWatchNextResults"].is_object()
        || contents["singleColumnWatchNextResults"].is_object())
    {
        return None;
    }
    let mut roots = Vec::new();
    let mut headers = Vec::new();
    let mut cursor = None;
    let valid = extract::visit_watch_comment_sections(json, |section| {
        let Some(items) = section["contents"].as_array() else {
            return false;
        };
        if !valid_comment_items(items)
            || !items
                .iter()
                .filter_map(|item| item.get("continuationItemRenderer"))
                .all(|renderer| extract::merge_comment_cursor(&mut cursor, renderer))
        {
            return false;
        }
        roots.extend(items.iter().filter(|item| is_comment_root(item)));
        headers.extend(
            items
                .iter()
                .filter_map(|item| item.get("commentsHeaderRenderer")),
        );
        true
    });
    if !valid || roots.is_empty() {
        return None;
    }
    extract::extract_comment_roots(&roots, &headers, &json["frameworkUpdates"])
}

impl Core {
    /// Entry point for the proxy. Safe to call from any thread.
    pub fn capture(&self, input: CaptureInput<'_>) -> Capture {
        let now = self.now();
        let mut cap = Capture {
            ts: now,
            url: input.url.chars().take(200).collect(),
            what: "ignored".into(),
            ..Capture::default()
        };
        let result = self.capture_inner(&input, &mut cap);
        if let Err(note) = result {
            cap.note = Some(note);
        }
        self.record_capture(&cap);
        if cap.kind.is_some() || cap.note.is_some() {
            self.log_event(if cap.note.is_some() { "warn" } else { "info" }, "content.captured",
                serde_json::json!({"kind":cap.kind,"items":cap.items,"comments":cap.comments,"snapshot_id":cap.snapshot_id,"has_error":cap.note.is_some()}));
        }
        cap
    }

    fn capture_inner(&self, input: &CaptureInput<'_>, cap: &mut Capture) -> Result<(), String> {
        let body = decode_body(input.body, input.content_encoding)?;
        if crate::tiktok::is_tiktok_url(input.url) {
            return crate::tiktok::capture(self, input, cap, &body);
        }
        let is_html = input
            .content_type
            .is_some_and(|c| c.to_ascii_lowercase().contains("text/html"));
        if is_html {
            if !is_watch_or_feed_html(input.url) {
                return Ok(());
            }
            cap.what = "html".into();
            let html = String::from_utf8_lossy(&body);
            let data = extract::initial_data_from_html(&html);
            let ctx = extract::page_context(input.url);
            cap.kind = Some(ctx.kind.as_str().to_string());
            cap.video_id = ctx.video_id.clone();
            if let Some(json) = data.yt_initial_data.as_ref() {
                self.store_page_json(
                    json,
                    ctx.kind,
                    ctx.query.as_deref(),
                    ctx.video_id.as_deref(),
                    input.url,
                    None,
                    cap,
                )?;
            }
            if let Some(player) = data.yt_initial_player_response.as_ref() {
                self.store_video_meta(player, ctx.video_id.as_deref(), cap)?;
            }
            return Ok(());
        }
        let classified =
            extract::classify_request_bytes(input.url, input.request_body, input.referer);
        let Some(endpoint) = classified.endpoint.clone() else {
            return Ok(());
        };
        cap.what = endpoint.clone();
        let json: Value =
            serde_json::from_slice(&body).map_err(|e| format!("response is not JSON: {e}"))?;
        let kind = classified.kind.unwrap_or(Kind::Other);
        cap.kind = Some(kind.as_str().to_string());
        cap.video_id = classified.video_id.clone();
        match endpoint.as_str() {
            "browse" | "search" => {
                self.store_page_json(
                    &json,
                    kind,
                    classified.query.as_deref(),
                    None,
                    input.referer.unwrap_or(input.url),
                    classified.continuation_token.as_deref(),
                    cap,
                )?;
            }
            "next" => {
                if !classified.continuation_known {
                    return self.store_video_meta(&json, classified.video_id.as_deref(), cap);
                }
                self.store_page_json(
                    &json,
                    Kind::Related,
                    None,
                    classified.video_id.as_deref(),
                    input.referer.unwrap_or(input.url),
                    classified.continuation_token.as_deref(),
                    cap,
                )?;
            }
            "player" => self.store_video_meta(&json, classified.video_id.as_deref(), cap)?,
            _ => {}
        }
        Ok(())
    }

    /// Feed items, video metadata, related videos and comments from one document.
    #[allow(clippy::too_many_arguments)]
    fn store_page_json(
        &self,
        json: &Value,
        kind: Kind,
        query: Option<&str>,
        video_id: Option<&str>,
        source_url: &str,
        requested: Option<&str>,
        cap: &mut Capture,
    ) -> Result<(), String> {
        self.discover_channels(
            json,
            kind == Kind::Subscriptions || source_url.contains("/feed/channels"),
        )
        .map_err(|e| e.to_string())?;
        let now = self.now();
        if kind == Kind::Related || kind == Kind::Video {
            if let Some(id) = video_id.filter(|v| valid_video_id(v)) {
                cap.video_id = Some(id.to_string());
                self.store_video_meta(json, Some(id), cap)?;
                let Ok(page) = classify_comment_page(json, requested) else {
                    return Ok(());
                };
                let parsed = page.and_then(|page| {
                    let empty =
                        page.reload && page.next.is_none() && page.comments.comments.is_empty();
                    (empty || !page.comments.comments.is_empty()).then_some((
                        page.comments,
                        page.reload,
                        empty,
                    ))
                });
                let Some((found, refresh, verified_empty)) = parsed.or_else(|| {
                    if requested.is_some() {
                        return None;
                    }
                    initial_watch_comments(json).map(|comments| (comments, true, false))
                }) else {
                    return Ok(());
                };
                let result = self
                    .ingest_comment_session_page(
                        CommentsIngest {
                            video_id: id.into(),
                            captured_at: Some(now),
                            total: found.total,
                            comments: found.comments,
                        },
                        refresh,
                        None,
                        None,
                        verified_empty,
                    )
                    .map_err(|e| e.to_string())?;
                cap.comments = result["stored"].as_u64().unwrap_or_default() as usize;
            }
            return Ok(());
        }
        let items = extract::extract_feed(json, false);
        cap.items = items.len();
        if items.is_empty() {
            return Ok(());
        }
        let feed_kind = match kind {
            Kind::Home | Kind::Subscriptions | Kind::Search | Kind::Channel => kind.as_str(),
            _ => "other",
        };
        let out = self
            .ingest_feed(FeedIngest {
                kind: feed_kind.into(),
                source_url: Some(source_url.chars().take(500).collect()),
                query: query.map(str::to_string),
                video_id: None,
                captured_at: Some(now),
                continuation: requested.is_some(),
                items,
            })
            .map_err(|e| e.to_string())?;
        cap.snapshot_id = out["snapshot_id"].as_i64();
        Ok(())
    }

    pub(crate) fn store_video_meta_pub(
        &self,
        json: &Value,
        video_id: Option<&str>,
        cap: &mut Capture,
    ) -> Result<(), String> {
        self.store_video_meta(json, video_id, cap)
    }

    fn store_video_meta(
        &self,
        json: &Value,
        video_id: Option<&str>,
        cap: &mut Capture,
    ) -> Result<(), String> {
        let Some(mut meta) = extract::extract_video_meta(json) else {
            return Ok(());
        };
        if meta.video_id.is_empty() {
            if let Some(id) = video_id {
                meta.video_id = id.to_string();
            }
        }
        if !valid_video_id(&meta.video_id) || meta.title.is_empty() && meta.related.is_empty() {
            return Ok(());
        }
        cap.video_id = Some(meta.video_id.clone());
        self.ingest_video(meta).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Adds comments to what is cached for the video (first page replaces nothing,
    /// later pages append) and returns how many are stored.
    pub fn merge_comments(
        &self,
        video_id: &str,
        fresh: Vec<Comment>,
        total: Option<u64>,
        now: i64,
    ) -> crate::error::Result<usize> {
        let result = self.ingest_comment_page(
            CommentsIngest {
                video_id: video_id.into(),
                captured_at: Some(now),
                total,
                comments: fresh,
            },
            false,
        )?;
        Ok(result["stored"].as_u64().unwrap_or_default() as usize)
    }

    fn record_capture(&self, cap: &Capture) {
        let mut log = self.capture_log.lock().unwrap_or_else(|e| e.into_inner());
        log.push_back(cap.clone());
        while log.len() > 200 {
            log.pop_front();
        }
    }

    pub fn recent_captures(&self, limit: usize) -> Vec<Capture> {
        let log = self.capture_log.lock().unwrap_or_else(|e| e.into_inner());
        log.iter().rev().take(limit).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::testutil::test_core;
    use serde_json::json;
    use std::io::Write;

    fn gz(bytes: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(bytes).unwrap();
        e.finish().unwrap()
    }

    fn video(id: &str, title: &str) -> Value {
        json!({"videoRenderer": {"videoId": id, "title": {"runs": [{"text": title}]},
            "ownerText": {"runs": [{"text": "Chan", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCabcdefghijklmnopqrstuv"}}}]},
            "lengthText": {"simpleText": "3:05"}, "thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/x/hq.jpg", "width": 480, "height": 270}]}}})
    }

    #[test]
    fn a_gzipped_browse_response_lands_as_a_feed_snapshot() {
        let (_d, core) = test_core(None, None);
        let body = json!({"contents": {"items": [video("aaaaaaaaaaa", "First"), video("bbbbbbbbbbb", "Second")]}}).to_string();
        let req = json!({"browseId": "FEwhat_to_watch", "context": {}}).to_string();
        let cap = core.capture(CaptureInput {
            url: "https://www.youtube.com/youtubei/v1/browse?prettyPrint=false",
            referer: Some("https://www.youtube.com/"),
            request_body: Some(req.as_bytes()),
            body: &gz(body.as_bytes()),
            content_type: Some("application/json"),
            content_encoding: Some("gzip"),
        });
        assert_eq!(
            (cap.what.as_str(), cap.kind.as_deref(), cap.items),
            ("browse", Some("home"), 2),
            "{cap:?}"
        );
        let snap = core.content.latest_snapshot("home").unwrap().unwrap();
        assert_eq!(snap.items.len(), 2);
        assert_eq!(core.recent_captures(5).len(), 1);
    }

    #[test]
    fn top_level_page_rejects_anonymous_and_malformed_cursors() {
        for (target, item) in [
            (
                Value::Null,
                json!({"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "unrelated"}}
                }}),
            ),
            (
                json!("comments-section"),
                json!({"continuationItemRenderer": {}}),
            ),
        ] {
            let response = json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {
                "targetId": target, "slot": "RELOAD_CONTINUATION_SLOT_BODY",
                "continuationItems": [item]
            }}]});
            assert!(top_level_comment_page(&response, None).is_none());
        }
        let empty = json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {
            "targetId": "comments-section", "continuationItems": []
        }}]});
        let page = top_level_comment_page(&empty, None).unwrap();
        assert!(page.comments.comments.is_empty());
        assert!(page.next.is_none());
    }

    #[test]
    fn top_level_page_rejects_malformed_and_competing_split_cursors() {
        let thread = json!({"reloadContinuationItemsCommand": {
            "slot": "RELOAD_CONTINUATION_SLOT_BODY",
            "continuationItems": [{"commentThreadRenderer": {"comment": {"commentRenderer": {
                "commentId": "root", "contentText": {"simpleText": "Root"}
            }}}}]
        }});
        let split = |token: &str| {
            json!({"appendContinuationItemsAction": {
                "slot": "RELOAD_CONTINUATION_SLOT_BODY",
                "continuationItems": [{"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": token}}
                }}]
            }})
        };
        let ambiguous = json!({"onResponseReceivedActions": [thread, split("a"), split("b")]});
        assert!(top_level_comment_page(&ambiguous, None).is_none());
        let mut malformed = thread;
        malformed["reloadContinuationItemsCommand"]["continuationItems"]
            .as_array_mut()
            .unwrap()
            .push(json!({"continuationItemRenderer": {}}));
        let response = json!({"onResponseReceivedActions": [malformed]});
        assert!(top_level_comment_page(&response, None).is_none());
    }

    #[test]
    fn top_level_page_requires_resolved_threads() {
        let response = json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {
            "targetId": "comments-section",
            "continuationItems": [
                {"commentThreadRenderer": {"comment": {"commentRenderer": {
                    "commentId": "valid", "contentText": {"simpleText": "Valid sibling"}
                }}}},
                {"commentThreadRenderer": {"commentViewModel": {"commentKey": "missing"}}}
            ]
        }}]});
        assert!(top_level_comment_page(&response, None).is_none());
    }

    #[test]
    fn legacy_body_validates_direct_view_models_after_identifying_scope() {
        let response = json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {
            "continuationItems": [
                {"commentThreadRenderer": {"comment": {"commentRenderer": {
                    "commentId": "root", "contentText": {"simpleText": "Root"}
                }}}},
                {"commentViewModel": null}
            ]
        }}]});
        assert!(top_level_comment_page(&response, None).is_none());
    }

    #[test]
    fn mixed_or_malformed_bodies_cannot_end_a_targeted_page() {
        let root = json!({"commentThreadRenderer": {"comment": {"commentRenderer": {
            "commentId": "root", "contentText": {"simpleText": "Root"}
        }}}});
        let targeted = json!({"appendContinuationItemsAction": {
            "targetId": "comments-section", "continuationItems": [root.clone()]
        }});
        let anonymous = json!({"reloadContinuationItemsCommand": {
            "slot": "RELOAD_CONTINUATION_SLOT_BODY", "continuationItems": [root]
        }});
        let malformed = json!({"appendContinuationItemsAction": {
            "targetId": "comments-section", "continuationItems": {}
        }});
        let empty_body = json!({"reloadContinuationItemsCommand": {
            "slot": "RELOAD_CONTINUATION_SLOT_BODY", "continuationItems": []
        }});
        let malformed_item = json!({"appendContinuationItemsAction": {
            "targetId": "comments-section", "continuationItems": [null]
        }});
        let empty_item = json!({"appendContinuationItemsAction": {
            "targetId": "comments-section", "continuationItems": [{}]
        }});
        for sibling in [anonymous, malformed, empty_body, malformed_item, empty_item] {
            let response = json!({"onResponseReceivedActions": [targeted.clone(), sibling]});
            assert!(top_level_comment_page(&response, None).is_none());
        }
    }

    #[test]
    fn targeted_body_with_unowned_split_is_not_terminal() {
        let response = json!({"onResponseReceivedActions": [
            {"reloadContinuationItemsCommand": {
                "targetId": "comments-section", "continuationItems": []
            }},
            {"appendContinuationItemsAction": {
                "slot": "RELOAD_CONTINUATION_SLOT_BODY",
                "continuationItems": [{"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "split"}}
                }}]
            }}
        ]});
        assert!(top_level_comment_page(&response, None).is_none());
        let mut slotless = response;
        slotless["onResponseReceivedActions"][1]["appendContinuationItemsAction"]
            .as_object_mut()
            .unwrap()
            .remove("slot");
        assert!(top_level_comment_page(&slotless, None).is_none());
    }

    #[test]
    fn captured_reload_rejects_an_echoed_request_cursor() {
        let (_d, core) = test_core(None, None);
        let response = json!({"onResponseReceivedActions": [{"reloadContinuationItemsCommand": {
            "targetId": "comments-section", "continuationItems": [
                {"commentThreadRenderer": {"comment": {"commentRenderer": {
                    "commentId": "fresh", "contentText": {"simpleText": "Fresh"}
                }}}},
                {"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "echo"}}
                }}
            ]
        }}]})
        .to_string();
        let oversized = format!(
            r#"{{"continuation":"echo","padding":"{}"}}"#,
            "x".repeat(300_000)
        );
        for request_body in [
            Some(br#"{"continuation":"echo"}"#.as_slice()),
            Some(oversized.as_bytes()),
            None,
        ] {
            let capture = core.capture(CaptureInput {
                url: "https://www.youtube.com/youtubei/v1/next",
                referer: Some("https://www.youtube.com/watch?v=aaaaaaaaaaa"),
                request_body,
                body: response.as_bytes(),
                content_type: Some("application/json"),
                content_encoding: None,
            });
            assert_eq!(capture.comments, 0);
            assert!(core
                .content
                .get_json(KIND_COMMENTS, "aaaaaaaaaaa", core.now())
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn inline_watch_capture_honors_panel_scope_and_explicit_targets() {
        let root = json!({"commentThreadRenderer": {"comment": {"commentRenderer": {
            "commentId": "root", "contentText": {"simpleText": "Panel comment"}
        }}}});
        let mut response = json!({
            "contents": {"twoColumnWatchNextResults": {}},
            "engagementPanels": [{"engagementPanelSectionListRenderer": {
                "panelIdentifier": "engagement-panel-comments-section",
                "content": {"itemSectionRenderer": {
                    "targetId": "related", "sectionIdentifier": "comment-item-section",
                    "contents": [root]
                }}
            }}]
        });
        response["unrelated"] = json!({"itemSectionRenderer": {
            "sectionIdentifier": "comment-item-section",
            "contents": [{"commentThreadRenderer": {"comment": {"commentRenderer": {
                "commentId": "unrelated", "contentText": {"simpleText": "Ignore me"}
            }}}}, {"continuationItemRenderer": {
                "continuationEndpoint": {"continuationCommand": {"token": "unrelated"}}
            }}]
        }});
        assert!(extract::comments_section_token(&response).is_none());
        assert!(initial_watch_comments(&response).is_none());
        response["engagementPanels"][0]["engagementPanelSectionListRenderer"]["content"]
            ["itemSectionRenderer"]["targetId"] = json!("comments-section");
        assert_eq!(initial_watch_comments(&response).unwrap().comments.len(), 1);
        response["engagementPanels"][0]["engagementPanelSectionListRenderer"]["content"]
            ["itemSectionRenderer"]["contents"]
            .as_array_mut()
            .unwrap()
            .push(json!({"commentsHeaderRenderer": null}));
        assert!(initial_watch_comments(&response).is_none());
    }

    #[test]
    fn malformed_target_does_not_establish_anonymous_scope() {
        let response = json!({"onResponseReceivedActions": [{"reloadContinuationItemsCommand": {
            "targetId": {}, "slot": "RELOAD_CONTINUATION_SLOT_BODY",
            "continuationItems": [{"commentViewModel": {"commentKey": "root"}}]
        }}]});
        assert!(classify_comment_page(&response, None).is_err());
        let mut null_target = response;
        null_target["onResponseReceivedActions"][0]["reloadContinuationItemsCommand"]["targetId"] =
            Value::Null;
        assert!(classify_comment_page(&null_target, None).is_err());
    }

    #[test]
    fn inline_watch_roots_survive_a_cursor_only_command() {
        let (_d, core) = test_core(None, None);
        let id = "aaaaaaaaaaa";
        let response = json!({
            "contents": {"twoColumnWatchNextResults": {"results": {"results": {"contents": [
                {"itemSectionRenderer": {"sectionIdentifier": "comment-item-section", "contents": [
                    {"commentThreadRenderer": {"comment": {"commentRenderer": {
                        "commentId": "inline", "contentText": {"simpleText": "Inline"}
                    }}}}
                ]}}
            ]}}}},
            "onResponseReceivedActions": [{"appendContinuationItemsAction": {
                "targetId": "comments-section", "continuationItems": [{"continuationItemRenderer": {
                    "continuationEndpoint": {"continuationCommand": {"token": "next"}}
                }}]
            }}]
        });
        let mut cap = Capture::default();
        core.store_page_json(&response, Kind::Related, None, Some(id), "", None, &mut cap)
            .unwrap();
        assert_eq!(cap.comments, 1);
        assert!(core.content.is_fresh(KIND_COMMENTS, id, core.now()));
        let mut bad_command = response.clone();
        bad_command["onResponseReceivedActions"][0]["appendContinuationItemsAction"]
            ["continuationItems"] = json!([{}]);
        let mut rejected = Capture::default();
        core.store_page_json(
            &bad_command,
            Kind::Related,
            None,
            Some(id),
            "",
            None,
            &mut rejected,
        )
        .unwrap();
        assert_eq!(rejected.comments, 0);
        let mut unowned = response.clone();
        unowned["onResponseReceivedActions"] = json!([{"appendContinuationItemsAction": {
            "continuationItems": [{"commentViewModel": {"commentKey": "unowned"}}]
        }}]);
        assert!(classify_comment_page(&unowned, None).is_err());
        let mut malformed = response;
        let section = &mut malformed["contents"]["twoColumnWatchNextResults"]["results"]["results"]
            ["contents"][0]["itemSectionRenderer"]["contents"];
        section
            .as_array_mut()
            .unwrap()
            .push(json!({"continuationItemRenderer": {}}));
        assert!(initial_watch_comments(&malformed).is_none());
    }

    #[test]
    fn empty_reload_does_not_promote_a_separate_append() {
        let reload = json!({"reloadContinuationItemsCommand": {
            "targetId": "comments-section", "continuationItems": []
        }});
        let append = json!({"appendContinuationItemsAction": {
            "targetId": "comments-section", "continuationItems": [{"commentThreadRenderer": {
                "comment": {"commentRenderer": {"contentText": {"simpleText": "Later"}}}
            }}]
        }});
        let response = json!({"onResponseReceivedActions": [reload, append]});
        let page = top_level_comment_page(&response, None).unwrap();
        assert!(!page.reload);
        assert_eq!(page.comments.comments[0].text, "Later");
    }

    #[test]
    fn captured_comment_reload_refreshes_a_full_cache_but_append_does_not() {
        let (_d, core) = test_core(None, None);
        let id = "aaaaaaaaaaa";
        core.ingest_comments(CommentsIngest {
            video_id: id.into(),
            comments: (0..crate::ingest::MAX_COMMENTS)
                .map(|i| Comment {
                    text: format!("Old {i}"),
                    ..Comment::default()
                })
                .collect(),
            ..CommentsIngest::default()
        })
        .unwrap();
        for (command, first) in [
            ("appendContinuationItemsAction", "Old 0"),
            ("reloadContinuationItemsCommand", "Fresh"),
        ] {
            let response = json!({"onResponseReceivedEndpoints": [{(command): {
                "continuationItems": [{"commentThreadRenderer": {"comment": {"commentRenderer": {
                    "commentId": "fresh", "contentText": {"simpleText": "Fresh"}
                }}}}]
            }}, {"reloadContinuationItemsCommand": {
                "targetId": "comment-replies-item-fresh",
                "continuationItems": [{"commentRenderer": {
                    "commentId": "reply", "contentText": {"simpleText": "Reply"}
                }}]
            }}]});
            let mut cap = Capture::default();
            core.store_page_json(
                &response,
                Kind::Related,
                None,
                Some(id),
                "",
                Some("requested"),
                &mut cap,
            )
            .unwrap();
            assert_eq!(cap.comments, crate::ingest::MAX_COMMENTS);
            let stored = core
                .content
                .get_json(KIND_COMMENTS, id, core.now())
                .unwrap()
                .unwrap();
            assert_eq!(stored["comments"][0]["text"], first);
        }
    }

    #[test]
    fn watch_page_html_stores_metadata_without_failing_on_junk() {
        let (_d, core) = test_core(None, None);
        let data = json!({"currentVideoEndpoint": {"watchEndpoint": {"videoId": "aaaaaaaaaaa"}}, "contents": {"twoColumnWatchNextResults": {"results": {"results": {"contents": [{"videoPrimaryInfoRenderer": {"title": {"runs": [{"text": "Hello"}]}}}]}},
            "secondaryResults": {"secondaryResults": {"results": [json!({"compactVideoRenderer": video("ccccccccccc", "Related one")["videoRenderer"].clone()})]}}}}});
        let html = format!(
            "<html><script>var ytInitialData = {};</script></html>",
            data
        );
        let cap = core.capture(CaptureInput {
            url: "https://www.youtube.com/watch?v=aaaaaaaaaaa",
            referer: None,
            request_body: None,
            body: html.as_bytes(),
            content_type: Some("text/html; charset=utf-8"),
            content_encoding: None,
        });
        assert_eq!(cap.what, "html");
        assert_eq!(cap.video_id.as_deref(), Some("aaaaaaaaaaa"));
        assert!(
            core.content
                .get_json(KIND_META, "aaaaaaaaaaa", core.now())
                .unwrap()
                .is_some(),
            "{cap:?}"
        );
        let junk = core.capture(CaptureInput {
            url: "https://www.youtube.com/youtubei/v1/next",
            referer: None,
            request_body: Some(b"not json"),
            body: b"<<<",
            content_type: Some("application/json"),
            content_encoding: None,
        });
        assert!(junk.note.is_some(), "junk is reported, not raised");
    }

    #[test]
    fn unrelated_urls_and_encodings_are_ignored_or_reported() {
        let (_d, core) = test_core(None, None);
        let c = core.capture(CaptureInput {
            url: "https://www.youtube.com/s/player/base.js",
            referer: None,
            request_body: None,
            body: b"x",
            content_type: Some("text/javascript"),
            content_encoding: None,
        });
        assert_eq!(c.what, "ignored");
        let c = core.capture(CaptureInput {
            url: "https://www.youtube.com/youtubei/v1/browse",
            referer: None,
            request_body: None,
            body: b"x",
            content_type: Some("application/json"),
            content_encoding: Some("br"),
        });
        assert!(c.note.unwrap().contains("unsupported"));
    }

    #[test]
    fn comment_pages_accumulate() {
        let (_d, core) = test_core(None, None);
        let mk = |n: usize, off: usize| {
            (0..n)
                .map(|i| Comment {
                    id: Some(format!("c{}", off + i)),
                    author: "a".into(),
                    text: format!("t{}", off + i),
                    ..Comment::default()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            core.merge_comments("aaaaaaaaaaa", mk(20, 0), Some(500), 1000)
                .unwrap(),
            20
        );
        assert_eq!(
            core.merge_comments("aaaaaaaaaaa", mk(20, 10), None, 1000)
                .unwrap(),
            30
        );
        let got = core
            .content
            .get_json(KIND_COMMENTS, "aaaaaaaaaaa", 1001)
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                got["comments"].as_array().unwrap().len(),
                got["total"].clone()
            ),
            (30, json!(500))
        );
    }
}
