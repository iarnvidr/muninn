//! JSON views for the UI and extension, built from the stores.

use crate::automation::{Automation, CompletionAction};
use crate::bridge::{lookup_or_missing, PageDatabases, PageRead};
use crate::content::*;
use crate::engine::Core;
use crate::error::{Error, Result};
use crate::model::Item;
use crate::quality::{serves, Quality};
use crate::rules::VideoFacts;
use crate::util::valid_video_id;
use crate::videodb::{EntryRow, VideoDb, STATUS_COMPLETE};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// The state shown in the UI: protected, partial (incomplete), speculative
/// (prefetched, never played) or complete.
pub fn display_state(e: &EntryRow, played: bool) -> &'static str {
    entry_state(e.protected, e.is_complete(), &e.origin, played)
}

fn speculative_origin(origin: &str) -> bool {
    matches!(origin, "rule" | "prefetch" | "capture")
}

fn entry_state(protected: bool, complete: bool, origin: &str, played: bool) -> &'static str {
    if protected {
        "protected"
    } else if !complete {
        "partial"
    } else if !played && speculative_origin(origin) {
        "speculative"
    } else {
        "complete"
    }
}

struct EntryMetadata {
    facts: VideoFacts,
    progress: Option<Progress>,
    completed_at: Option<i64>,
    cleanup_due: Option<i64>,
}

/// The row and compressed metadata leave the bridge reader together.
pub(crate) struct PageEntry {
    row: EntryRow,
    item: Option<PageItemBlob>,
    progress: Option<Progress>,
    completed_at: Option<i64>,
    automation: Option<Arc<Automation>>,
}

impl PageEntry {
    pub(crate) fn video_id(&self) -> &str {
        &self.row.video_id
    }

    pub(crate) fn render(self, core: &Core, page: &PageRead<'_>) -> Result<Value> {
        let facts = Core::page_facts(&self.row.video_id, self.item, page)?;
        let cleanup_due = self
            .completed_at
            .zip(self.automation)
            .filter(|(_, config)| config.action(&facts) == Some(CompletionAction::Delete))
            .map(|(at, config)| at + config.cleanup_delay_seconds as i64 * 1000);
        page.check_budget()?;
        let streamable = core.streamable(&self.row);
        page.check_budget()?;
        let metadata = EntryMetadata {
            facts,
            progress: self.progress,
            completed_at: self.completed_at,
            cleanup_due,
        };
        Ok(metadata.render(&self.row, || streamable))
    }
}

impl EntryMetadata {
    fn render(self, e: &EntryRow, streamable: impl Fn() -> bool) -> Value {
        let Self {
            facts,
            progress,
            completed_at,
            cleanup_due,
        } = self;
        let watch_height = progress.as_ref().and_then(|p| p.watch_height);
        let cache_quality = Quality::parse(&e.variant).unwrap_or(Quality::None);
        let serve = if e.is_complete() || streamable() {
            serves(Some((cache_quality, e.actual_height)), watch_height)
        } else {
            serves(None, watch_height)
        };
        json!({
            "id": e.id, "video_id": e.video_id, "variant": e.variant, "requested_quality": e.requested_quality,
            "actual_height": e.actual_height,
            "state": display_state(e, progress.is_some()),
            "status": e.status, "error": e.error, "protected": e.protected, "origin": e.origin,
            "size_bytes": e.size_bytes, "expected_bytes": e.expected_bytes, "progress": e.progress, "speed_bps": e.speed_bps,
            "created_at": e.created_at, "last_access_at": e.last_access_at, "expires_at": e.expires_at,
            "completed_at":completed_at,"cleanup_due_at":cleanup_due,"retention_days":e.retention_days,
            "streamable": streamable(), "media_url": format!("/media/{}", e.id),
            "title": facts.title.or(e.title.clone()), "channel": facts.channel.or(e.channel.clone()), "duration_seconds": facts.duration_seconds.or(e.duration_seconds),
            "thumb_url": format!("/thumb/{}", e.video_id),
            "position_seconds": progress.as_ref().map(|p| p.position_seconds), "watch_height": watch_height,
            "serves": serve, "rule": e.rule, "ext": e.ext,
        })
    }
}

impl Core {
    pub fn entry_view(&self, e: &EntryRow) -> Value {
        let completions = self.completions();
        let metadata = self
            .entry_metadata(&self.video, &self.content, e, &completions, false)
            .expect("non-strict entry metadata uses local fallbacks");
        metadata.render(e, || self.streamable(e))
    }

    fn entry_metadata(
        &self,
        video: &VideoDb,
        content: &ContentCache,
        e: &EntryRow,
        completions: &BTreeMap<String, i64>,
        strict: bool,
    ) -> Result<EntryMetadata> {
        let facts = self.lookup_facts(content, &e.video_id, strict)?;
        let progress = lookup_or_missing(content.get_progress(&e.video_id), strict)?;
        let completed_at = completions.get(&e.video_id).copied();
        let cleanup_due = if !e.protected
            && Self::automation_in(video, strict)?.action(&facts) == Some(CompletionAction::Delete)
        {
            match completed_at {
                Some(at) => Some(
                    at + Self::automation_in(video, strict)?.cleanup_delay_seconds as i64 * 1000,
                ),
                None => None,
            }
        } else {
            None
        };
        Ok(EntryMetadata {
            facts,
            progress,
            completed_at,
            cleanup_due,
        })
    }

    pub(crate) fn page_entries(
        &self,
        db: &PageDatabases<'_>,
        rows: Vec<EntryRow>,
    ) -> Result<Vec<PageEntry>> {
        let completions = Self::completions_in(db.video, true)?;
        let mut automation = None;
        rows.into_iter()
            .map(|row| {
                db.check_budget()?;
                let item = db.item_blob(&row.video_id, self.now())?;
                let progress = lookup_or_missing(db.content.get_progress(&row.video_id), true)?;
                let completed_at = completions.get(&row.video_id).copied();
                let policy = if row.protected {
                    None
                } else {
                    if automation.is_none() {
                        automation = Some(Arc::new(Self::automation_in(db.video, true)?));
                    }
                    automation.clone()
                };
                Ok(PageEntry {
                    row,
                    item,
                    progress,
                    completed_at,
                    automation: policy,
                })
            })
            .collect()
    }

    pub fn entries_view(&self, state: Option<&str>) -> Result<Vec<Value>> {
        Ok(self
            .video
            .list_entries()?
            .iter()
            .map(|e| self.entry_view(e))
            .filter(|v| state.map_or(true, |s| s.is_empty() || v["state"] == s))
            .collect())
    }

    pub fn entries_page_view(
        &self,
        page: &PageRead<'_>,
        state: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Value>, bool)> {
        let (entries, has_more) = page.read(|db| {
            let (rows, has_more) = match state.filter(|s| !s.is_empty()) {
                None => db.video.bridge_entries_page(limit, offset)?,
                // State selection needs only ordering, state fields, and
                // whether a progress row exists, not its playback metadata.
                Some(state) => db.video.bridge_entries_page_where(limit, offset, |entry| {
                    db.check_budget()?;
                    let complete = entry.status == STATUS_COMPLETE;
                    let played = complete
                        && !entry.protected
                        && speculative_origin(&entry.origin)
                        && db.content.has_progress(&entry.video_id)?;
                    Ok(entry_state(entry.protected, complete, &entry.origin, played) == state)
                })?,
            };
            Ok((self.page_entries(db, rows)?, has_more))
        })?;
        let rows = entries
            .into_iter()
            .map(|entry| entry.render(self, page))
            .collect::<Result<_>>()?;
        Ok((rows, has_more))
    }

    fn item_view(&self, item: &Item, by_video: &HashMap<String, Vec<EntryRow>>) -> Value {
        Self::item_view_in(&self.content, item, by_video, false)
            .expect("non-strict feed metadata uses local fallbacks")
    }

    fn item_view_in(
        content: &ContentCache,
        item: &Item,
        by_video: &HashMap<String, Vec<EntryRow>>,
        strict: bool,
    ) -> Result<Value> {
        let best = by_video.get(&item.video_id).and_then(|entries| {
            entries
                .iter()
                .filter(|e| e.status != "failed" && e.status != "canceled")
                .max_by_key(|e| {
                    (
                        e.is_complete(),
                        Quality::parse(&e.variant).map_or(0, |q| q.height()),
                    )
                })
        });
        let progress = lookup_or_missing(content.get_progress(&item.video_id), strict)?;
        let mut v = serde_json::to_value(item).unwrap_or(Value::Null);
        v["thumb_url"] = json!(format!("/thumb/{}", item.video_id));
        v["cached"] = match best {
            Some(e) => {
                json!({"id": e.id, "variant": e.variant, "state": display_state(e, progress.is_some()), "progress": e.progress})
            }
            None => Value::Null,
        };
        v["position_seconds"] = json!(progress.map(|p| p.position_seconds));
        Ok(v)
    }

    fn entries_by_video(&self) -> HashMap<String, Vec<EntryRow>> {
        group_entries(self.video.list_entries().unwrap_or_default())
    }

    pub fn feed_view(&self, snapshot: Snapshot) -> Value {
        let by_video = self.entries_by_video();
        let stale = self.feed_stale_in(&self.video, &self.content, &snapshot);
        let items: Vec<_> = snapshot
            .items
            .iter()
            .map(|i| self.item_view(i, &by_video))
            .collect();
        let source_title = (snapshot.meta.kind == "channel")
            .then(|| {
                crate::ingest::channel_snapshot_title(
                    snapshot.meta.source_url.as_deref(),
                    &snapshot.items,
                )
            })
            .flatten();
        feed_json(snapshot.meta, stale, items, source_title)
    }

    pub fn feed_page_view(&self, db: &PageDatabases<'_>, snapshot: Snapshot) -> Result<Value> {
        db.check_budget()?;
        let ids = snapshot
            .items
            .iter()
            .map(|item| item.video_id.clone())
            .collect::<Vec<_>>();
        let by_video = group_entries(db.video.entries_for_videos(&ids)?);
        let settings = db.video.lookup_settings(true)?;
        // "stale" describes the feed, not this particular (possibly old) snapshot.
        let stale = db.content.bridge_feed_is_stale(
            &snapshot.meta.kind,
            self.now(),
            settings.feed_refresh_minutes,
        )?;
        let items = snapshot
            .items
            .iter()
            .map(|i| {
                db.check_budget()?;
                Self::item_view_in(db.content, i, &by_video, true)
            })
            .collect::<Result<Vec<_>>>()?;
        let source_title = (snapshot.meta.kind == "channel")
            .then(|| {
                crate::ingest::channel_snapshot_title(
                    snapshot.meta.source_url.as_deref(),
                    &snapshot.items,
                )
            })
            .flatten();
        Ok(feed_json(snapshot.meta, stale, items, source_title))
    }

    fn feed_stale_in(&self, video: &VideoDb, content: &ContentCache, snapshot: &Snapshot) -> bool {
        let settings = video.settings();
        // "stale" describes the feed, not this particular (possibly old) snapshot.
        content.feed_is_stale(
            &snapshot.meta.kind,
            self.now(),
            settings.feed_refresh_minutes,
        )
    }

    pub fn video_detail(&self, video_id: &str) -> Result<Value> {
        if !valid_video_id(video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        let now = if self.is_offline() { 0 } else { self.now() };
        let meta = self.content.get_json(KIND_META, video_id, now)?;
        let (comments, has_more_comments, comments_fresh) = {
            let gate = self.try_comment_fetch_gate(video_id);
            let comments = self.content.get_json(KIND_COMMENTS, video_id, now)?;
            let cursor = gate.as_ref().map(|_| self.has_more_comments(video_id));
            let fresh = gate.is_some()
                && comments.is_some()
                && now != 0
                && self.content.is_fresh(KIND_COMMENTS, video_id, now);
            (comments, cursor, fresh)
        };
        let related: Vec<Item> = meta
            .as_ref()
            .and_then(|m| m.get("related").cloned())
            .and_then(|r| serde_json::from_value(r).ok())
            .unwrap_or_default();
        let by_video = self.entries_by_video();
        let entries = self.video.entries_for_video(video_id)?;
        let progress = self.content.get_progress(video_id)?;
        let watch_height = progress.as_ref().and_then(|p| p.watch_height);
        let best = entries
            .iter()
            .filter(|e| self.streamable(e))
            .max_by_key(|e| {
                (
                    e.is_complete(),
                    e.actual_height
                        .unwrap_or_else(|| Quality::parse(&e.variant).map_or(0, |q| q.height())),
                )
            });
        let serve = serves(
            best.map(|e| {
                (
                    Quality::parse(&e.variant).unwrap_or(Quality::None),
                    e.actual_height,
                )
            }),
            watch_height,
        );
        Ok(json!({
            "video_id": video_id, "meta": meta, "comments": comments,
            "has_more_comments": has_more_comments, "comments_fresh": comments_fresh,
            "related": related.iter().map(|i| self.item_view(i, &by_video)).collect::<Vec<_>>(),
            "entries": entries.iter().map(|e| self.entry_view(e)).collect::<Vec<_>>(),
            "position_seconds": progress.as_ref().map(|p| p.position_seconds), "watch_height": watch_height, "serves": serve,
        }))
    }

    pub fn status_view(&self) -> Value {
        let tools = self.tools();
        json!({
            "ok": true, "app": "muninn", "version": crate::engine::VERSION, "paired": true,
            "data_dir": self.paths.data_dir, "port": self.port(),
            "tools": tools,
        })
    }

    pub fn jobs_page_view(
        &self,
        db: &PageDatabases<'_>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Value>> {
        Ok(db
            .video
            .jobs_page(limit as i64, offset as i64)?
            .iter()
            .map(job_view)
            .collect())
    }

    pub fn jobs_view(&self) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for status in ["downloading", "queued", "failed"] {
            for e in self.video.entries_with_status(status)? {
                out.push(job_view(&e));
            }
        }
        Ok(out)
    }
}

fn feed_json(
    meta: SnapshotMeta,
    stale: bool,
    items: Vec<Value>,
    source_title: Option<String>,
) -> Value {
    json!({
        "id": meta.id, "kind": meta.kind, "captured_at": meta.captured_at,
        "source_url": meta.source_url, "query": meta.query, "source_title": source_title, "stale": stale,
        "items": items,
    })
}

fn group_entries(entries: Vec<EntryRow>) -> HashMap<String, Vec<EntryRow>> {
    let mut map: HashMap<String, Vec<EntryRow>> = HashMap::new();
    for entry in entries {
        map.entry(entry.video_id.clone()).or_default().push(entry);
    }
    map
}

fn job_view(e: &EntryRow) -> Value {
    json!({"entry_id": e.id, "status": e.status, "progress": e.progress, "speed_bps": e.speed_bps, "error": e.error, "started_at": e.started_at})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::testutil::test_core;
    use crate::model::{FeedIngest, VideoIngest};
    use crate::videodb::STATUS_COMPLETE;

    #[test]
    fn state_derivation() {
        let mut e = EntryRow::new("aaaaaaaaaaa", "360", "360", "rule", 1);
        assert_eq!(display_state(&e, false), "partial");
        e.status = STATUS_COMPLETE.into();
        assert_eq!(display_state(&e, false), "speculative");
        assert_eq!(display_state(&e, true), "complete");
        e.origin = "manual".into();
        assert_eq!(display_state(&e, false), "complete");
        e.protected = true;
        assert_eq!(display_state(&e, false), "protected");
    }

    #[test]
    fn feed_view_shows_cache_state_and_progress() {
        let (_d, core) = test_core(None, None);
        let item = |id: &str| Item {
            video_id: id.into(),
            title: id.into(),
            ..Item::default()
        };
        core.ingest_feed(FeedIngest {
            kind: "home".into(),
            items: vec![item("aaaaaaaaaaa"), item("bbbbbbbbbbb")],
            ..FeedIngest::default()
        })
        .unwrap();
        let mut e = EntryRow::new("aaaaaaaaaaa", "360", "360", "rule", 1);
        e.status = STATUS_COMPLETE.into();
        core.video.insert_entry(&e).unwrap();
        let view = core.feed_view(core.content.latest_snapshot("home").unwrap().unwrap());
        assert_eq!(view["items"][0]["cached"]["state"], "speculative");
        assert!(view["items"][1]["cached"].is_null());
        assert_eq!(view["items"][0]["thumb_url"], "/thumb/aaaaaaaaaaa");
        assert_eq!(view["stale"], false);
        core.set_now_for_tests(Some(core.now() + 2 * 3_600_000));
        assert_eq!(
            core.feed_view(core.content.latest_snapshot("home").unwrap().unwrap())["stale"],
            true
        );
    }

    #[test]
    fn video_detail_reports_cache_quality_against_watch_quality() {
        let (_d, core) = test_core(None, None);
        core.ingest_video(VideoIngest {
            video_id: "aaaaaaaaaaa".into(),
            title: "T".into(),
            related: vec![Item {
                video_id: "bbbbbbbbbbb".into(),
                title: "R".into(),
                ..Item::default()
            }],
            ..VideoIngest::default()
        })
        .unwrap();
        let path = core.paths.video_dir.join("aaaaaaaaaaa.360.mp4");
        std::fs::write(&path, b"x").unwrap();
        let mut e = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", 1);
        e.status = STATUS_COMPLETE.into();
        e.file_path = Some(path.display().to_string());
        e.actual_height = Some(360);
        core.video.insert_entry(&e).unwrap();
        core.content
            .record_progress("aaaaaaaaaaa", 5.0, Some(100.0), Some(720), 5)
            .unwrap();
        let d = core.video_detail("aaaaaaaaaaa").unwrap();
        assert_eq!(d["serves"], "downgrade");
        assert_eq!(d["watch_height"], 720);
        assert_eq!(d["related"][0]["video_id"], "bbbbbbbbbbb");
        assert_eq!(d["entries"][0]["serves"], "downgrade");
        assert!(core.video_detail("bad").is_err());
    }
}
