//! What the extension (and the player) send in, and what the rules engine does
//! with it: new uploads, opened tabs and first plays become cache jobs.

use crate::bridge::PageRead;
use crate::content::*;
use crate::engine::{Core, OpenRequest};
use crate::error::{Error, Result};
use crate::model::*;
use crate::quality::Quality;
use crate::rules::{evaluate, retention_for_request, Decision, Encounter, VideoFacts};
use crate::util::valid_video_id;
use crate::videodb::{EntryRow, STATUS_CANCELED, STATUS_COMPLETE, STATUS_FAILED, STATUS_QUEUED};
use crate::ytdlp::plan_format_source;
use serde_json::{json, Value};

const FEED_KINDS: &[&str] = &[
    "home",
    "subscriptions",
    "search",
    "related",
    "channel",
    "other",
    "tiktok-for-you",
    "tiktok-following",
    "tiktok-profile",
    "tiktok-search",
    "tiktok-related",
];
/// Safety valve: one feed snapshot may queue at most this many automatic jobs.
const MAX_AUTO_QUEUED_PER_INGEST: usize = 10;
const MAX_ITEMS_PER_SNAPSHOT: usize = 500;
pub(crate) const MAX_COMMENTS: usize = 600;

fn clean_items(items: &[Item]) -> Vec<Item> {
    let mut seen = std::collections::HashSet::new();
    items
        .iter()
        .filter(|i| valid_video_id(&i.video_id) && seen.insert(i.video_id.clone()))
        .take(MAX_ITEMS_PER_SNAPSHOT)
        .map(|i| {
            let mut i = i.clone();
            i.title.truncate(300);
            i
        })
        .collect()
}

/// Derive a channel title only when captured authors consistently match the channel origin.
pub fn channel_snapshot_title(source_url: Option<&str>, items: &[Item]) -> Option<String> {
    let source = crate::extract::parse_url(source_url?)?;
    if source.scheme != "https"
        || source.port.is_some()
        || !matches!(
            source.host.as_str(),
            "youtube.com" | "www.youtube.com" | "m.youtube.com"
        )
    {
        return None;
    }
    let channel_id = source
        .path
        .strip_prefix("/channel/")
        .map(|value| value.split('/').next().unwrap_or(""));
    if channel_id.is_none()
        && !source.path.starts_with("/@")
        && !source.path.starts_with("/c/")
        && !source.path.starts_with("/user/")
    {
        return None;
    }
    let first = items.first()?;
    let name = first.channel.as_deref()?.trim();
    if name.is_empty()
        || !items.iter().all(|item| {
            item.channel
                .as_deref()
                .is_some_and(|text| text.trim() == name)
        })
    {
        return None;
    }
    if let Some(id) = channel_id {
        if !id.starts_with("UC")
            || id.len() != 24
            || !items.iter().all(|item| {
                item.channel_id
                    .as_deref()
                    .is_some_and(|recorded| recorded == id)
            })
        {
            return None;
        }
    } else {
        let id = first.channel_id.as_deref()?;
        if !id.starts_with("UC")
            || id.len() != 24
            || !items.iter().all(|item| {
                item.channel_id
                    .as_deref()
                    .is_some_and(|recorded| recorded == id)
            })
        {
            return None;
        }
    }
    Some(crate::extract::clip(name, 120))
}

impl Core {
    // --- ingest ---------------------------------------------------------------------

    pub fn ingest_feed(&self, req: FeedIngest) -> Result<Value> {
        let now = self.now();
        let settings = self.video.settings();
        let kind = if FEED_KINDS.contains(&req.kind.as_str()) {
            req.kind.clone()
        } else {
            "other".to_string()
        };
        let items = clean_items(&req.items);
        if items.is_empty() {
            return Ok(json!({"ok": true, "snapshot_id": null, "new_videos": [], "queued": []}));
        }
        let captured = req.captured_at.unwrap_or(now);
        let related_source = (kind == "related")
            .then(|| {
                req.video_id
                    .as_deref()
                    .filter(|id| valid_video_id(id))
                    .map(|id| format!("https://www.youtube.com/watch?v={id}"))
            })
            .flatten();
        let source = related_source.as_deref().or(req.source_url.as_deref());
        let channel_name = (kind == "channel")
            .then(|| channel_snapshot_title(source, &items))
            .flatten();
        let display_query = channel_name.as_deref().or(req.query.as_deref());
        let snapshot_id =
            self.content
                .add_snapshot(&kind, source, display_query, captured, &items)?;
        if kind == "search" {
            if let Some(q) = req.query.as_deref() {
                let value = serde_json::to_value(&items)?;
                self.content.put_json(
                    KIND_SEARCH,
                    &q.to_lowercase(),
                    &value,
                    ttl_ms(KIND_SEARCH, &settings),
                    now,
                )?;
            }
        }
        for item in &items {
            self.remember_item(item, now)?;
        }
        let ids: Vec<String> = items.iter().map(|i| i.video_id.clone()).collect();
        let new_videos = self.content.mark_seen(&ids, now)?;
        let mut queued = Vec::new();
        if matches!(kind.as_str(), "subscriptions" | "tiktok-following") && settings.auto_prefetch {
            for id in new_videos.iter().take(MAX_AUTO_QUEUED_PER_INGEST) {
                if let Some(entry) = self.apply_rules(id, Encounter::NewUpload)? {
                    queued.push(entry.id);
                }
            }
        }
        Ok(
            json!({"ok": true, "snapshot_id": snapshot_id, "new_videos": new_videos, "queued": queued}),
        )
    }

    fn remember_item(&self, item: &Item, now: i64) -> Result<()> {
        self.remember_item_with_queue(item, now, Self::queue_thumb)
    }

    fn remember_item_with_queue(
        &self,
        item: &Item,
        now: i64,
        queue_thumb: fn(&Self, &str),
    ) -> Result<()> {
        let ttl = ttl_ms(KIND_ITEM, &self.video.settings());
        // A feed card knows less than a watch page; never overwrite richer data with blanks.
        let merged = match self.content.get_json(KIND_ITEM, &item.video_id, now)? {
            Some(old) => {
                let old: Item = serde_json::from_value(old).unwrap_or_default();
                Item {
                    video_id: item.video_id.clone(),
                    title: if item.title.is_empty() {
                        old.title
                    } else {
                        item.title.clone()
                    },
                    channel: item.channel.clone().or(old.channel),
                    channel_id: item.channel_id.clone().or(old.channel_id),
                    creator_handle: item.creator_handle.clone().or(old.creator_handle),
                    duration_seconds: item.duration_seconds.or(old.duration_seconds),
                    thumbnail: item.thumbnail.clone().or(old.thumbnail),
                    published_text: item.published_text.clone().or(old.published_text),
                    view_text: item.view_text.clone().or(old.view_text),
                    badge: item.badge.clone().or(old.badge),
                }
            }
            None => item.clone(),
        };
        self.content.put_json(
            KIND_ITEM,
            &item.video_id,
            &serde_json::to_value(&merged)?,
            ttl,
            now,
        )?;
        queue_thumb(self, &item.video_id);
        Ok(())
    }

    pub fn ingest_video(&self, req: VideoIngest) -> Result<Value> {
        if !valid_video_id(&req.video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        let now = self.now();
        let settings = self.video.settings();
        let mut req = req;
        req.title = req.title.trim().to_owned();
        req.related = clean_items(&req.related);
        let key = req.video_id.clone();
        let meta = self.content.update_json(
            KIND_META,
            &key,
            ttl_ms(KIND_META, &settings),
            now,
            true,
            |old| {
                let old = old.and_then(|v| serde_json::from_value(v).ok());
                let req = crate::merge::merge_video_meta(&req, old.as_ref());
                Ok(json!({
                    "video_id": req.video_id, "title": req.title, "channel": req.channel, "channel_id": req.channel_id,
                    "duration_seconds": req.duration_seconds, "description": req.description.as_deref().map(|d| d.chars().take(5000).collect::<String>()),
                    "thumbnail": req.thumbnail, "view_count": req.view_count, "published_text": req.published_text,
                    "is_live": req.is_live, "related": req.related, "captured_at": req.captured_at.unwrap_or(now),
                }))
            },
        )?;
        let req: VideoIngest = serde_json::from_value(meta)?;
        let related = clean_items(&req.related);
        self.remember_item(
            &Item {
                video_id: req.video_id.clone(),
                title: req.title.clone(),
                channel: req.channel.clone(),
                channel_id: req.channel_id.clone(),
                creator_handle: None,
                duration_seconds: req.duration_seconds,
                thumbnail: req.thumbnail.clone(),
                published_text: req.published_text.clone(),
                view_text: None,
                badge: None,
            },
            now,
        )?;
        for item in &related {
            self.remember_item(item, now)?;
        }
        if !related.is_empty() {
            let parent_url = format!("https://www.youtube.com/watch?v={}", req.video_id);
            let parent_title = crate::extract::clip(&req.title, 140);
            self.content.add_snapshot(
                "related",
                Some(&parent_url),
                (!parent_title.is_empty()).then_some(parent_title.as_str()),
                now,
                &related,
            )?;
        }
        Ok(json!({"ok": true}))
    }

    pub fn ingest_comments(&self, req: CommentsIngest) -> Result<Value> {
        self.ingest_comment_page(req, true)
    }

    pub(crate) fn ingest_comment_page(
        &self,
        req: CommentsIngest,
        first_page: bool,
    ) -> Result<Value> {
        self.ingest_comment_session_page(req, first_page, None, None, false)
    }

    pub(crate) fn ingest_comment_session_page(
        &self,
        req: CommentsIngest,
        first_page: bool,
        prefix: Option<usize>,
        expected_generation: Option<&str>,
        verified_empty: bool,
    ) -> Result<Value> {
        if !valid_video_id(&req.video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        let now = self.now();
        let mut fetched = 0;
        let value = self.content.update_json(
            KIND_COMMENTS,
            &req.video_id,
            ttl_ms(KIND_COMMENTS, &self.video.settings()),
            now,
            first_page && (verified_empty || !req.comments.is_empty()),
            |old| {
                if let Some(expected) = expected_generation {
                    if old.as_ref().and_then(|v| v["generation"].as_str()) != Some(expected) {
                        return Err(Error::Conflict("comments cache changed".into()));
                    }
                }
                // Captured appends keep the existing prefix in place. Only
                // a replacement or a pagination merge needs a new generation.
                let generation = if !first_page && prefix.is_none() {
                    old.as_ref()
                        .and_then(|v| v["generation"].as_str())
                        .map(str::to_owned)
                } else {
                    None
                }
                .unwrap_or_else(muninn_domain::util::random_token);
                let old: CommentsIngest = old
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let mut seen = std::collections::HashSet::new();
                let (first, rest) = if first_page {
                    (req.comments, old.comments)
                } else {
                    let mut old = old.comments;
                    if let Some(prefix) = prefix {
                        let tail = old.split_off(prefix.min(old.len()));
                        old.extend(req.comments);
                        (old, tail)
                    } else {
                        (old, req.comments)
                    }
                };
                let first_len = first.len();
                let comments: Vec<_> = first
                    .into_iter()
                    .chain(rest)
                    .enumerate()
                    .map(|(index, mut c)| {
                        c.text.truncate(c.text.floor_char_boundary(4000));
                        c.author.truncate(c.author.floor_char_boundary(200));
                        (index, c)
                    })
                    .filter(|(_, c)| seen.insert(crate::extract::comment_key(c)))
                    .take(MAX_COMMENTS)
                    .map(|(index, c)| {
                        fetched += usize::from(index < first_len);
                        c
                    })
                    .collect();
                Ok(json!({"video_id": req.video_id, "captured_at": req.captured_at.unwrap_or(now), "total": req.total.or(old.total), "comments": comments, "generation": generation}))
            },
        )?;
        let mut result =
            json!({"ok": true, "stored": value["comments"].as_array().map_or(0, Vec::len)});
        if prefix.is_some() {
            result["fetched"] = json!(fetched);
            result["generation"] = value["generation"].clone();
        }
        Ok(result)
    }

    pub fn ingest_tab(&self, mut req: TabIngest) -> Result<Value> {
        let now = self.now();
        if req.tab_id.is_empty() {
            return Err(Error::bad("tab_id is required"));
        }
        if let Some(v) = &req.video_id {
            if !valid_video_id(v) {
                req.video_id = None;
            }
        }
        if !matches!(req.state.as_str(), "open" | "hidden" | "closed") {
            req.state = "open".into();
        }
        req.url.truncate(2000);
        let change = self.browsing.upsert_tab(&req, now)?;
        let mut queued = None;
        if let (Some(video), true) = (change.opened_video, req.state == "open") {
            if self.video.settings().auto_prefetch {
                if let Some(entry) = self.apply_rules(&video, Encounter::OpenTab)? {
                    queued = Some(entry.id);
                }
            }
        }
        Ok(json!({"ok": true, "queued": queued}))
    }

    pub fn ingest_playback(&self, req: PlaybackIngest) -> Result<Value> {
        self.ingest_playback_inner(req, true)
    }

    /// Records resume progress and playback state without granting completion or eviction credit.
    pub fn ingest_playback_progress(&self, req: PlaybackIngest) -> Result<Value> {
        self.ingest_playback_inner(req, false)
    }

    fn ingest_playback_inner(&self, req: PlaybackIngest, allow_completion: bool) -> Result<Value> {
        if !valid_video_id(&req.video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        if !req.position_seconds.is_finite()
            || req.position_seconds < 0.0
            || req
                .duration_seconds
                .is_some_and(|d| !d.is_finite() || d <= 0.0)
        {
            return Err(Error::bad("invalid playback position or duration"));
        }
        if req.started {
            self.record_actual_playback(&req.video_id)?;
        }
        {
            let mut leases = self
                .playback_leases
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            leases.retain(|_, until| *until > self.now());
            if req.ended {
                leases.remove(&req.video_id);
            } else {
                leases.insert(req.video_id.clone(), self.now() + 120_000);
            }
        }
        let reached = allow_completion
            && req.duration_seconds.is_some_and(|d| {
                req.position_seconds / d >= self.automation().completion_percent as f64 / 100.0
            });
        if reached && (req.ended || req.paused.is_some()) {
            self.mark_completed(&req.video_id)?;
        } else if req.paused == Some(false) {
            self.resume_cleanup(&req.video_id)?;
        }
        let now = self.now();
        let first = if allow_completion {
            self.content.record_progress(
                &req.video_id,
                req.position_seconds,
                req.duration_seconds,
                req.watch_height,
                now,
            )?
        } else {
            self.content.record_resume_progress(
                &req.video_id,
                req.position_seconds,
                req.duration_seconds,
                req.watch_height,
                now,
            )?
        };
        self.browsing.set_position(
            &req.video_id,
            req.position_seconds,
            req.duration_seconds,
            req.watch_height,
            now,
        )?;
        for e in self.video.entries_for_video(&req.video_id)? {
            self.video.touch(&e.id, now)?;
        }
        let mut queued = None;
        if first && self.video.settings().auto_prefetch {
            if let Some(entry) = self.apply_rules(&req.video_id, Encounter::FirstPlay)? {
                queued = Some(entry.id);
            }
        }
        Ok(
            json!({"ok": true, "first_play": first, "queued": queued, "completion_policy": self.completion_policy(&req.video_id)}),
        )
    }

    // --- rules and cache requests -------------------------------------------------------

    pub fn facts_for(&self, video_id: &str) -> VideoFacts {
        self.lookup_facts(&self.content, video_id, false)
            .expect("non-strict video facts use local fallbacks")
    }

    pub(crate) fn lookup_facts(
        &self,
        content: &ContentCache,
        video_id: &str,
        strict: bool,
    ) -> Result<VideoFacts> {
        let item: Option<Item> = crate::bridge::lookup_or_missing(
            content.get_json(KIND_ITEM, video_id, self.now()),
            strict,
        )?
        .and_then(|v| serde_json::from_value(v).ok());
        Ok(Self::item_facts(video_id, item))
    }

    pub(crate) fn page_facts(
        video_id: &str,
        blob: Option<PageItemBlob>,
        page: &PageRead<'_>,
    ) -> Result<VideoFacts> {
        let item = page
            .decode_item_blob(blob)?
            .and_then(|v| serde_json::from_value(v).ok());
        page.check_budget()?;
        Ok(Self::item_facts(video_id, item))
    }

    fn item_facts(video_id: &str, item: Option<Item>) -> VideoFacts {
        match item {
            Some(i) => VideoFacts {
                video_id: video_id.into(),
                title: Some(i.title).filter(|t| !t.is_empty()),
                channel: i.channel,
                channel_id: i.channel_id,
                duration_seconds: i.duration_seconds,
            },
            None => VideoFacts {
                video_id: video_id.into(),
                ..VideoFacts::default()
            },
        }
    }

    /// Runs the rules for an encounter and queues what they decide.
    pub fn apply_rules(&self, video_id: &str, encounter: Encounter) -> Result<Option<EntryRow>> {
        let facts = self.facts_for(video_id);
        let rules = self.video.rules();
        let Some(decision) = evaluate(&rules, &facts, encounter) else {
            return Ok(None);
        };
        if decision.quality == Quality::None {
            return Ok(None);
        }
        Ok(Some(self.create_entry(
            &facts,
            decision.quality,
            &decision,
            "rule",
            false,
        )?))
    }

    /// A user request (button in the extension or the UI). An explicit quality
    /// overrides the rule's; retention still comes from the matching rule.
    pub fn request_cache(&self, req: CacheRequest) -> Result<(Option<EntryRow>, Decision)> {
        self.request_cache_with_queue(req, Self::queue_thumb)
    }

    pub fn bridge_request_cache(&self, req: CacheRequest) -> Result<(Option<EntryRow>, Decision)> {
        self.request_cache_with_queue(req, Self::queue_bridge_thumb)
    }

    fn request_cache_with_queue(
        &self,
        req: CacheRequest,
        queue_thumb: fn(&Self, &str),
    ) -> Result<(Option<EntryRow>, Decision)> {
        if !valid_video_id(&req.video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        let now = self.now();
        let mut facts = self.facts_for(&req.video_id);
        if let Some(t) = req.title.clone().filter(|t| !t.is_empty()) {
            facts.title = Some(t);
        }
        facts.channel = req.channel.clone().or(facts.channel);
        facts.channel_id = req.channel_id.clone().or(facts.channel_id);
        facts.duration_seconds = req.duration_seconds.or(facts.duration_seconds);
        // Remember what the page told us so the entry has a title even without a feed.
        if let Some(title) = facts.title.clone() {
            self.remember_item_with_queue(
                &Item {
                    video_id: req.video_id.clone(),
                    title,
                    channel: facts.channel.clone(),
                    channel_id: facts.channel_id.clone(),
                    duration_seconds: facts.duration_seconds,
                    ..Item::default()
                },
                now,
                queue_thumb,
            )?;
        }
        let rules = self.video.rules();
        let explicit = match req.quality.as_deref() {
            Some(q) => Some(
                Quality::parse(q).ok_or_else(|| Error::bad(format!("unknown quality '{q}'")))?,
            ),
            None => None,
        };
        let mut decision = match explicit {
            Some(_) => retention_for_request(&rules, &facts),
            None => evaluate(&rules, &facts, Encounter::Manual)
                .unwrap_or_else(|| retention_for_request(&rules, &facts)),
        };
        if let Some(q) = explicit {
            decision.quality = q;
        }
        if decision.quality == Quality::None && !req.protect {
            return Ok((None, decision));
        }
        let quality = if decision.quality == Quality::None {
            Quality::P360
        } else {
            decision.quality
        };
        let entry = self.create_entry_with_queue(
            &facts,
            quality,
            &decision,
            "manual",
            req.protect,
            queue_thumb,
        )?;
        Ok((Some(entry), decision))
    }

    /// Creates (or revives) the entry for a video at a quality and queues it.
    pub fn create_entry(
        &self,
        facts: &VideoFacts,
        quality: Quality,
        decision: &Decision,
        origin: &str,
        protect: bool,
    ) -> Result<EntryRow> {
        self.create_entry_with_queue(facts, quality, decision, origin, protect, Self::queue_thumb)
    }

    fn create_entry_with_queue(
        &self,
        facts: &VideoFacts,
        quality: Quality,
        decision: &Decision,
        origin: &str,
        protect: bool,
        queue_thumb: fn(&Self, &str),
    ) -> Result<EntryRow> {
        let now = self.now();
        let has_ffmpeg = self.tools().ffmpeg.found;
        let plan = plan_format_source(quality, has_ffmpeg, &facts.video_id)
            .ok_or_else(|| Error::bad("nothing to cache for this source and quality"))?;
        let existing = self.video.entries_for_video(&facts.video_id)?;
        let id = crate::videodb::entry_id(&facts.video_id, plan.variant.as_str());
        let expires = if protect {
            None
        } else {
            self.retention_expiry(now, decision.retention_days)
        };

        if let Some(mut e) = existing.iter().find(|e| e.id == id).cloned() {
            if matches!(e.status.as_str(), STATUS_FAILED | STATUS_CANCELED) {
                self.video.set_status(&e.id, STATUS_QUEUED, None, now)?;
                e.status = STATUS_QUEUED.into();
            }
            // A new request extends retention, never shortens it.
            if !e.protected {
                let later = match (e.expires_at, expires) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    _ => None,
                };
                if later != e.expires_at {
                    self.video.set_expiry(
                        &e.id,
                        later,
                        Some(decision.retention_days),
                        decision.rule.as_deref(),
                    )?;
                }
            }
            self.video.touch(&e.id, now)?;
            if protect {
                self.promote(&e.id)?;
            }
            self.wake_scheduler();
            return Ok(self.video.get_entry(&e.id)?.unwrap_or(e));
        }
        // A sharper copy that is already cached or on its way covers a lower request.
        if origin != "manual" && plan.variant != Quality::Audio {
            if let Some(better) = existing.iter().find(|e| {
                e.variant != "audio"
                    && Quality::parse(&e.variant).map_or(0, |q| q.height()) >= plan.variant.height()
                    && matches!(
                        e.status.as_str(),
                        "queued" | "downloading" | STATUS_COMPLETE
                    )
            }) {
                self.video.touch(&better.id, now)?;
                if protect {
                    self.promote(&better.id)?;
                }
                return Ok(self
                    .video
                    .get_entry(&better.id)?
                    .unwrap_or_else(|| better.clone()));
            }
        }
        let mut row = EntryRow::new(
            &facts.video_id,
            plan.variant.as_str(),
            quality.as_str(),
            origin,
            now,
        );
        row.title = facts.title.clone();
        row.channel = facts.channel.clone();
        row.duration_seconds = facts.duration_seconds;
        row.retention_days = Some(decision.retention_days);
        row.rule = decision.rule.clone();
        row.expires_at = expires;
        row.protected = protect;
        if plan.downgraded {
            row.error = Some(format!(
                "ffmpeg not found: caching {}p as 360p",
                quality.height()
            ));
        }
        self.video.insert_entry(&row)?;
        queue_thumb(self, &facts.video_id);
        self.wake_scheduler();
        Ok(row)
    }

    /// `POST /api/open`: make sure something is cached and tell the app to show it.
    pub fn open_video(
        &self,
        video_id: &str,
        quality: Option<&str>,
    ) -> Result<(Option<EntryRow>, Decision)> {
        if !valid_video_id(video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        let now = self.now();
        let existing = self.video.entries_for_video(video_id)?;
        let usable = existing
            .iter()
            .find(|e| {
                matches!(
                    e.status.as_str(),
                    "queued" | "downloading" | STATUS_COMPLETE
                )
            })
            .cloned();
        let result = match (usable, quality) {
            (Some(e), None) => {
                self.video.touch(&e.id, now)?;
                (
                    Some(e),
                    Decision {
                        rule_id: None,
                        rule: None,
                        quality: Quality::None,
                        retention_days: 0,
                    },
                )
            }
            (_, q) => self.request_cache(CacheRequest {
                video_id: video_id.into(),
                quality: Some(q.unwrap_or("360").to_string()),
                ..CacheRequest::default()
            })?,
        };
        let req = {
            let mut opens = self.opens.lock().unwrap_or_else(|e| e.into_inner());
            opens.0 += 1;
            let req = OpenRequest {
                seq: opens.0,
                video_id: video_id.into(),
                ts: now,
            };
            opens.1.push_back(req.clone());
            while opens.1.len() > 50 {
                opens.1.pop_front();
            }
            req
        };
        if let Some(hook) = self
            .open_hook
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            hook(&req);
        }
        Ok(result)
    }

    pub fn pending_opens(&self, after: u64) -> (u64, Vec<OpenRequest>) {
        let opens = self.opens.lock().unwrap_or_else(|e| e.into_inner());
        (
            opens.0,
            opens.1.iter().filter(|r| r.seq > after).cloned().collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::testutil::test_core;
    use crate::rules::Trigger;

    fn item(id: &str, title: &str, channel: &str, dur: u32) -> Item {
        Item {
            video_id: id.into(),
            title: title.into(),
            channel: Some(channel.into()),
            duration_seconds: Some(dur),
            ..Item::default()
        }
    }

    fn feed(kind: &str, items: Vec<Item>) -> FeedIngest {
        FeedIngest {
            kind: kind.into(),
            items,
            ..FeedIngest::default()
        }
    }

    #[test]
    fn related_snapshots_remember_the_parent_video_and_its_title() {
        let (_dir, core) = test_core(None, None);
        core.ingest_video(VideoIngest {
            video_id: "aaaaaaaaaaa".into(),
            title: "Why the Rust borrow checker matters".into(),
            related: vec![item("bbbbbbbbbbb", "Recommended video", "Creator", 120)],
            ..VideoIngest::default()
        })
        .unwrap();
        let snap = core.content.latest_snapshot("related").unwrap().unwrap();
        assert_eq!(
            snap.meta.source_url.as_deref(),
            Some("https://www.youtube.com/watch?v=aaaaaaaaaaa")
        );
        assert_eq!(
            snap.meta.query.as_deref(),
            Some("Why the Rust borrow checker matters")
        );
        assert_eq!(snap.items[0].video_id, "bbbbbbbbbbb");

        core.ingest_feed(FeedIngest {
            kind: "related".into(),
            video_id: Some("ccccccccccc".into()),
            items: vec![item("ddddddddddd", "Another recommendation", "Creator", 60)],
            ..FeedIngest::default()
        })
        .unwrap();
        let snap = core.content.latest_snapshot("related").unwrap().unwrap();
        assert_eq!(
            snap.meta.source_url.as_deref(),
            Some("https://www.youtube.com/watch?v=ccccccccccc")
        );
        assert!(snap.meta.query.is_none());
    }

    #[test]
    fn channel_titles_only_come_from_matching_captured_channel_data() {
        let source = "https://www.youtube.com/channel/UCabcdefghijklmnopqrstuv/videos";
        let same_channel = vec![Item {
            video_id: "aaaaaaaaaaa".into(),
            title: "Upload".into(),
            channel: Some("Example Studio".into()),
            channel_id: Some("UCabcdefghijklmnopqrstuv".into()),
            ..Item::default()
        }];
        assert_eq!(
            channel_snapshot_title(Some(source), &same_channel).as_deref(),
            Some("Example Studio")
        );
        let mut no_ids = same_channel.clone();
        no_ids[0].channel_id = None;
        assert!(channel_snapshot_title(Some(source), &no_ids).is_none());
        let mut mixed = same_channel.clone();
        mixed.push(Item {
            video_id: "bbbbbbbbbbb".into(),
            title: "Another upload".into(),
            channel: Some("Example Studio".into()),
            ..Item::default()
        });
        assert!(channel_snapshot_title(Some(source), &mixed).is_none());
        assert!(channel_snapshot_title(
            Some("https://example.test/channel/UCabcdefghijklmnopqrstuv"),
            &same_channel
        )
        .is_none());
        let mut wrong = same_channel.clone();
        wrong[0].channel_id = Some("UCxxxxxxxxxxxxxxxxxxxxxx".into());
        assert!(channel_snapshot_title(Some(source), &wrong).is_none());

        let handle = "https://www.youtube.com/@example";
        let mut handle_items = same_channel.clone();
        assert_eq!(
            channel_snapshot_title(Some(handle), &handle_items).as_deref(),
            Some("Example Studio")
        );
        let mut different_id = handle_items[0].clone();
        different_id.video_id = "bbbbbbbbbbb".into();
        different_id.channel_id = Some("UCxxxxxxxxxxxxxxxxxxxxxx".into());
        handle_items.push(different_id);
        assert!(channel_snapshot_title(Some(handle), &handle_items).is_none());
        let mut missing_id = same_channel.clone();
        missing_id[0].channel_id = None;
        assert!(channel_snapshot_title(Some(handle), &missing_id).is_none());
        let mut mixed_titles = same_channel.clone();
        mixed_titles.push(same_channel[0].clone());
        mixed_titles[0].channel = Some("Different title".into());
        assert!(channel_snapshot_title(Some(handle), &mixed_titles).is_none());
        assert_eq!(
            channel_snapshot_title(Some(handle), &same_channel).as_deref(),
            Some("Example Studio")
        );

        let (_dir, core) = test_core(None, None);
        core.ingest_feed(FeedIngest {
            kind: "channel".into(),
            source_url: Some(source.into()),
            items: same_channel,
            ..FeedIngest::default()
        })
        .unwrap();
        let snap = core.content.latest_snapshot("channel").unwrap().unwrap();
        assert_eq!(snap.meta.query.as_deref(), Some("Example Studio"));
    }

    #[test]
    fn comment_ingest_preserves_utf8_at_byte_limits() {
        let (_dir, core) = test_core(None, None);
        let text_prefix = "a".repeat(3999);
        let author_prefix = "b".repeat(198);
        let comment = Comment {
            text: format!("{text_prefix}é"),
            author: format!("{author_prefix}界"),
            ..Default::default()
        };
        let id = "aaaaaaaaaaa";
        core.ingest_comments(CommentsIngest {
            video_id: id.into(),
            comments: vec![comment],
            ..Default::default()
        })
        .unwrap();
        let doc = core
            .content
            .get_json(KIND_COMMENTS, id, core.now())
            .unwrap()
            .unwrap();
        assert_eq!(doc["comments"][0]["text"], text_prefix.as_str());
        assert_eq!(doc["comments"][0]["author"], author_prefix.as_str());
    }

    #[test]
    fn feed_snapshots_are_saved_and_dedup_filtered() {
        let (_d, core) = test_core(None, None);
        let r = core
            .ingest_feed(feed(
                "home",
                vec![
                    item("aaaaaaaaaaa", "A", "C", 100),
                    item("aaaaaaaaaaa", "dup", "C", 100),
                    item("bad", "x", "C", 1),
                    item("bbbbbbbbbbb", "B", "C", 5),
                ],
            ))
            .unwrap();
        assert!(r["snapshot_id"].is_i64());
        let snap = core.content.latest_snapshot("home").unwrap().unwrap();
        assert_eq!(
            snap.items
                .iter()
                .map(|i| i.video_id.as_str())
                .collect::<Vec<_>>(),
            vec!["aaaaaaaaaaa", "bbbbbbbbbbb"]
        );
        // A second snapshot does not replace the first.
        core.ingest_feed(feed("home", vec![item("ccccccccccc", "C", "C", 5)]))
            .unwrap();
        assert_eq!(
            core.content.list_snapshots(Some("home"), 10).unwrap().len(),
            2
        );
        // Item metadata is remembered for the rules engine.
        assert_eq!(core.facts_for("aaaaaaaaaaa").title.as_deref(), Some("A"));
        // Unknown kinds are stored as "other"; empty feeds store nothing.
        core.ingest_feed(feed("weird", vec![item("ddddddddddd", "D", "C", 5)]))
            .unwrap();
        assert_eq!(
            core.content
                .list_snapshots(Some("other"), 10)
                .unwrap()
                .len(),
            1
        );
        let r = core.ingest_feed(feed("home", vec![])).unwrap();
        assert!(r["snapshot_id"].is_null());
    }

    #[test]
    fn new_uploads_from_favorite_channels_are_queued_at_480_or_360_without_ffmpeg() {
        let (_d, core) = test_core(None, None);
        let mut rules = core.video.rules();
        rules
            .iter_mut()
            .find(|r| r.trigger == Trigger::NewUpload)
            .unwrap()
            .matcher
            .channels = vec!["Fav".into()];
        core.video.put_rules(&rules).unwrap();
        let r = core
            .ingest_feed(feed(
                "subscriptions",
                vec![
                    item("aaaaaaaaaaa", "New one", "Fav", 600),
                    item("bbbbbbbbbbb", "Other", "Nope", 600),
                ],
            ))
            .unwrap();
        assert_eq!(r["new_videos"].as_array().unwrap().len(), 2);
        let queued = r["queued"].as_array().unwrap();
        assert_eq!(queued.len(), 1);
        // No ffmpeg in the test environment: 480p honestly becomes 360p (format 18).
        assert_eq!(queued[0], "aaaaaaaaaaa.360");
        let e = core.video.get_entry("aaaaaaaaaaa.360").unwrap().unwrap();
        assert_eq!(
            (
                e.origin.as_str(),
                e.requested_quality.as_str(),
                e.retention_days
            ),
            ("rule", "480", Some(0))
        );
        assert!(e.error.as_deref().unwrap().contains("ffmpeg"));
        // Seeing the same videos again is not a new upload.
        let again = core
            .ingest_feed(feed(
                "subscriptions",
                vec![item("aaaaaaaaaaa", "New one", "Fav", 600)],
            ))
            .unwrap();
        assert!(again["new_videos"].as_array().unwrap().is_empty());
        assert!(again["queued"].as_array().unwrap().is_empty());
    }

    #[test]
    fn auto_prefetch_switch_disables_rule_triggers() {
        let (_d, core) = test_core(None, None);
        let mut s = core.video.settings();
        s.auto_prefetch = false;
        core.video.put_settings(&s).unwrap();
        core.ingest_video(VideoIngest {
            video_id: "aaaaaaaaaaa".into(),
            title: "Podcast #1".into(),
            duration_seconds: Some(7200),
            ..VideoIngest::default()
        })
        .unwrap();
        let r = core
            .ingest_tab(TabIngest {
                tab_id: "1".into(),
                url: "https://www.youtube.com/watch?v=aaaaaaaaaaa".into(),
                video_id: Some("aaaaaaaaaaa".into()),
                state: "open".into(),
                ..TabIngest::default()
            })
            .unwrap();
        assert!(r["queued"].is_null());
        assert!(core.video.list_entries().unwrap().is_empty());
    }

    #[test]
    fn full_comment_cache_accepts_a_new_first_page() {
        let (_d, core) = test_core(None, None);
        let id = "aaaaaaaaaaa";
        let make = |text: String| Comment {
            text,
            ..Comment::default()
        };
        core.ingest_comments(CommentsIngest {
            video_id: id.into(),
            total: Some(999),
            comments: (0..MAX_COMMENTS)
                .map(|i| make(format!("Old {i}")))
                .collect(),
            ..CommentsIngest::default()
        })
        .unwrap();
        core.ingest_comments(CommentsIngest {
            video_id: id.into(),
            comments: vec![make("New first page".into())],
            ..CommentsIngest::default()
        })
        .unwrap();
        let stored = core
            .content
            .get_json(KIND_COMMENTS, id, core.now())
            .unwrap()
            .unwrap();
        assert_eq!(stored["total"], 999);
        assert_eq!(stored["comments"].as_array().unwrap().len(), MAX_COMMENTS);
        assert_eq!(stored["comments"][0]["text"], "New first page");
        assert_eq!(stored["comments"][1]["text"], "Old 0");
    }

    #[test]
    fn opening_a_podcast_tab_queues_audio_only() {
        let (_d, core) = test_core(None, None);
        core.ingest_video(VideoIngest {
            video_id: "aaaaaaaaaaa".into(),
            title: "Great Podcast #12 with a guest".into(),
            channel: Some("Pod".into()),
            duration_seconds: Some(5400),
            ..VideoIngest::default()
        })
        .unwrap();
        let tab = |state: &str| TabIngest {
            tab_id: "7".into(),
            url: "https://www.youtube.com/watch?v=aaaaaaaaaaa".into(),
            video_id: Some("aaaaaaaaaaa".into()),
            state: state.into(),
            ..TabIngest::default()
        };
        let r = core.ingest_tab(tab("open")).unwrap();
        assert_eq!(r["queued"], "aaaaaaaaaaa.audio");
        let e = core.video.get_entry("aaaaaaaaaaa.audio").unwrap().unwrap();
        assert_eq!(
            (e.retention_days, e.origin.as_str(), e.rule.as_deref()),
            (Some(0), "rule", Some("Podcasts / interviews"))
        );
        // The same tab reporting again does not queue twice.
        assert!(core.ingest_tab(tab("open")).unwrap()["queued"].is_null());
        assert_eq!(core.video.list_entries().unwrap().len(), 1);
    }

    #[test]
    fn first_play_triggers_talking_head_360() {
        let (_d, core) = test_core(None, None);
        core.ingest_video(VideoIngest {
            video_id: "aaaaaaaaaaa".into(),
            title: "My honest review".into(),
            duration_seconds: Some(600),
            ..VideoIngest::default()
        })
        .unwrap();
        let play = |pos: f64| PlaybackIngest {
            video_id: "aaaaaaaaaaa".into(),
            position_seconds: pos,
            duration_seconds: Some(600.0),
            watch_height: Some(720),
            ..PlaybackIngest::default()
        };
        let r = core.ingest_playback(play(1.0)).unwrap();
        assert_eq!(r["first_play"], true);
        assert_eq!(r["queued"], "aaaaaaaaaaa.360");
        let r = core.ingest_playback(play(6.0)).unwrap();
        assert_eq!(r["first_play"], false);
        assert!(r["queued"].is_null());
        // Cached quality vs watch quality is tracked separately.
        assert_eq!(
            core.content
                .get_progress("aaaaaaaaaaa")
                .unwrap()
                .unwrap()
                .watch_height,
            Some(720)
        );
    }

    #[test]
    fn manual_requests_override_quality_but_keep_rule_retention() {
        let (_d, core) = test_core(None, None);
        let mut rules = core.video.rules();
        rules
            .iter_mut()
            .find(|r| r.id == "seed-music")
            .unwrap()
            .retention_days = 30;
        core.video.put_rules(&rules).unwrap();
        core.ingest_video(VideoIngest {
            video_id: "aaaaaaaaaaa".into(),
            title: "Band - Song (Official Video)".into(),
            duration_seconds: Some(240),
            ..VideoIngest::default()
        })
        .unwrap();
        // Music rule is manual-only 720p/30d; no ffmpeg here so it lands as 360.
        let (e, d) = core
            .request_cache(CacheRequest {
                video_id: "aaaaaaaaaaa".into(),
                ..CacheRequest::default()
            })
            .unwrap();
        assert_eq!(d.quality, Quality::P720);
        assert_eq!(d.retention_days, 30);
        assert_eq!(e.unwrap().id, "aaaaaaaaaaa.360");
        // "Everything else" decides none: nothing is queued without an explicit quality.
        let (e, d) = core
            .request_cache(CacheRequest {
                video_id: "bbbbbbbbbbb".into(),
                title: Some("Random".into()),
                ..CacheRequest::default()
            })
            .unwrap();
        assert!(e.is_none());
        assert_eq!((d.quality, d.retention_days), (Quality::None, 0));
        // An explicit quality wins and defaults to retaining until watched.
        let (e, d) = core
            .request_cache(CacheRequest {
                video_id: "bbbbbbbbbbb".into(),
                quality: Some("audio".into()),
                ..CacheRequest::default()
            })
            .unwrap();
        let e = e.unwrap();
        assert_eq!((e.id.as_str(), d.retention_days), ("bbbbbbbbbbb.audio", 0));
        assert!(e.expires_at.is_none());
        assert!(core
            .request_cache(CacheRequest {
                video_id: "nope".into(),
                ..CacheRequest::default()
            })
            .is_err());
        assert!(core
            .request_cache(CacheRequest {
                video_id: "bbbbbbbbbbb".into(),
                quality: Some("4k".into()),
                ..CacheRequest::default()
            })
            .is_err());
    }

    #[test]
    fn automatic_requests_reuse_sharper_copies_but_manual_quality_changes_create_a_copy() {
        let (_d, core) = test_core(None, None);
        let mut e = EntryRow::new("aaaaaaaaaaa", "720", "720", "manual", 1);
        e.status = STATUS_COMPLETE.into();
        core.video.insert_entry(&e).unwrap();
        let facts = VideoFacts {
            video_id: "aaaaaaaaaaa".into(),
            ..Default::default()
        };
        let decision = retention_for_request(&[], &facts);
        assert_eq!(
            core.create_entry(&facts, Quality::P360, &decision, "rule", false)
                .unwrap()
                .id,
            "aaaaaaaaaaa.720"
        );
        let (got, _) = core
            .request_cache(CacheRequest {
                video_id: "aaaaaaaaaaa".into(),
                quality: Some("360".into()),
                ..CacheRequest::default()
            })
            .unwrap();
        assert_eq!(got.unwrap().id, "aaaaaaaaaaa.360");
        assert_eq!(core.video.list_entries().unwrap().len(), 2);
    }

    #[test]
    fn comments_are_capped_and_retained_after_a_day() {
        let (_d, core) = test_core(None, None);
        core.set_now_for_tests(Some(1_000_000));
        let comments: Vec<Comment> = (0..900)
            .map(|i| Comment {
                author: format!("a{i}"),
                text: "hi".into(),
                ..Comment::default()
            })
            .collect();
        core.ingest_comments(CommentsIngest {
            video_id: "aaaaaaaaaaa".into(),
            comments,
            ..CommentsIngest::default()
        })
        .unwrap();
        let got = core
            .content
            .get_json(KIND_COMMENTS, "aaaaaaaaaaa", 1_000_001)
            .unwrap()
            .unwrap();
        assert_eq!(got["comments"].as_array().unwrap().len(), 600);
        assert!(core
            .content
            .get_json(KIND_COMMENTS, "aaaaaaaaaaa", 1_000_000 + 24 * 3_600_000)
            .unwrap()
            .is_some());
    }

    #[test]
    fn hidden_tabs_keep_metadata_with_no_media_after_restart() {
        use crate::engine::{Core, CoreConfig};

        let (dir, core) = test_core(None, None);
        let mut settings = core.video.settings();
        settings.auto_prefetch = false;
        core.apply_settings(&settings).unwrap();
        let ids = ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"];
        let mut expected = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let video: VideoIngest = serde_json::from_value(json!({
                "video_id": id, "title": format!("Title {i}"), "channel": "Channel",
                "thumbnail": "https://i.ytimg.com/vi/aaaaaaaaaaa/default.jpg",
                "duration_seconds": 120, "published_text": "2020-01-01",
                "description": "Description",
                "related": [{"video_id":"ddddddddddd", "title":"Related"}]
            }))
            .unwrap();
            core.ingest_video(video).unwrap();
            core.ingest_comments(CommentsIngest {
                video_id: (*id).into(),
                comments: vec![Comment {
                    author: "Author".into(),
                    text: "Saved comment".into(),
                    ..Comment::default()
                }],
                ..CommentsIngest::default()
            })
            .unwrap();
            core.ingest_comments(CommentsIngest {
                video_id: (*id).into(),
                ..CommentsIngest::default()
            })
            .unwrap();
            let tab = |state: &str| TabIngest {
                tab_id: (i + 1).to_string(),
                url: format!("https://www.youtube.com/watch?v={id}"),
                video_id: Some((*id).into()),
                state: state.into(),
                ..TabIngest::default()
            };
            core.ingest_tab(tab("open")).unwrap();
            core.ingest_video(VideoIngest {
                video_id: (*id).into(),
                ..VideoIngest::default()
            })
            .unwrap();
            let before = core.video_detail(id).unwrap();
            assert_eq!(before["meta"]["title"], format!("Title {i}"));
            assert_eq!(before["meta"]["channel"], "Channel");
            assert_eq!(before["meta"]["duration_seconds"], 120);
            assert_eq!(before["meta"]["published_text"], "2020-01-01");
            assert_eq!(before["meta"]["description"], "Description");
            assert_eq!(
                before["meta"]["thumbnail"],
                "https://i.ytimg.com/vi/aaaaaaaaaaa/default.jpg"
            );
            assert_eq!(before["meta"]["related"][0]["title"], "Related");
            assert_eq!(before["comments"]["comments"][0]["text"], "Saved comment");
            expected.push((before["meta"].clone(), before["comments"].clone()));
            core.ingest_tab(tab("hidden")).unwrap();
            let after = core.video_detail(id).unwrap();
            assert_eq!(
                after["meta"], before["meta"],
                "unload must not delete metadata"
            );
            assert_eq!(after["comments"], before["comments"]);
        }
        let future = core.now() + 60 * crate::util::DAY_MS;
        core.content.purge_expired(future).unwrap();
        drop(core);

        let restored = Core::open(CoreConfig {
            data_dir: dir.path().to_path_buf(),
            tool_dirs: Some(vec![]),
            spawn_workers: false,
            ..CoreConfig::default()
        })
        .unwrap();
        restored.set_now_for_tests(Some(future));
        let rows = restored.browsing.tabs().unwrap();
        for (id, (meta, comments)) in ids.into_iter().zip(expected) {
            assert!(rows.iter().any(|row| row.video_id.as_deref() == Some(id)));
            assert!(restored.video.entries_for_video(id).unwrap().is_empty());
            let detail = restored.video_detail(id).unwrap();
            assert_eq!(detail["meta"], meta);
            assert_eq!(detail["comments"], comments);
        }
    }

    #[test]
    fn open_requests_are_sequenced() {
        let (_d, core) = test_core(None, None);
        let (e, _) = core.open_video("aaaaaaaaaaa", None).unwrap();
        assert_eq!(e.unwrap().id, "aaaaaaaaaaa.360");
        core.open_video("aaaaaaaaaaa", None).unwrap();
        let (seq, items) = core.pending_opens(0);
        assert_eq!((seq, items.len()), (2, 2));
        assert_eq!(core.pending_opens(1).1.len(), 1);
        assert!(core.pending_opens(2).1.is_empty());
        assert_eq!(core.video.list_entries().unwrap().len(), 1);
    }
}
