//! The data behind Muninn's own watch view: make sure metadata, related videos,
//! comments and a playable source exist for a video, and report how far along
//! each is. Cache-only: a finished cache entry wins over growing disk-backed HLS.

use crate::content::{KIND_COMMENTS, KIND_META};
use crate::engine::Core;
use crate::error::{Error, Result};
use crate::innertube::WatchFetch;
use crate::stream::{playlist_progress, playlist_progress_for_web};
use crate::util::valid_video_id;
use crate::videodb::EntryRow;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_META_WORKERS: usize = 4;
const MAX_META_RECORDS: usize = 128;
const META_RETRY_DELAY: Duration = Duration::from_secs(10);
const META_BUSY: &str = "Watch metadata is busy; try again shortly";
const META_WORKER_FAILED: &str = "Watch metadata worker failed; try again shortly";

#[derive(Clone)]
pub(crate) enum MetaFetch {
    Running,
    Busy { at: Instant },
    Deferred { at: Instant },
    Finished { error: Option<String>, at: Instant },
}

#[derive(Debug, PartialEq, Eq)]
enum MetaAdmission {
    Start,
    Join,
    Cached,
    CoolingDown,
    Busy,
}

/// Must be called under the metadata map lock, so the slot is reserved before spawning.
fn reserve_meta(
    fetches: &mut HashMap<String, MetaFetch>,
    id: &str,
    have_meta: bool,
) -> MetaAdmission {
    match fetches.get(id) {
        Some(MetaFetch::Running) => return MetaAdmission::Join,
        Some(MetaFetch::Finished { error: None, .. }) if have_meta => {
            return MetaAdmission::Cached;
        }
        Some(MetaFetch::Finished { at, .. }) if at.elapsed() < META_RETRY_DELAY => {
            return MetaAdmission::CoolingDown;
        }
        _ => (),
    }
    if fetches.len() >= MAX_META_RECORDS && !fetches.contains_key(id) {
        let oldest = fetches
            .iter()
            .filter_map(|(id, state)| match state {
                MetaFetch::Finished { at, .. }
                | MetaFetch::Busy { at }
                | MetaFetch::Deferred { at } => Some((id, *at)),
                MetaFetch::Running => None,
            })
            .min_by_key(|(_, at)| *at)
            .map(|(id, _)| id.clone());
        let Some(oldest) = oldest else {
            return MetaAdmission::Busy;
        };
        fetches.remove(&oldest);
    }
    if fetches
        .values()
        .filter(|state| matches!(state, MetaFetch::Running))
        .count()
        >= MAX_META_WORKERS
    {
        fetches.insert(id.into(), MetaFetch::Busy { at: Instant::now() });
        return MetaAdmission::Busy;
    }
    fetches.insert(id.into(), MetaFetch::Running);
    MetaAdmission::Start
}

/// Frees a reserved worker slot on both normal exit and unwind.
struct MetaReservation<'a> {
    core: &'a Core,
    id: String,
    error: Option<String>,
    deferred: bool,
}

impl Drop for MetaReservation<'_> {
    fn drop(&mut self) {
        let mut fetches = self
            .core
            .web_meta_fetches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(state) = fetches.get_mut(&self.id) {
            let at = Instant::now();
            *state = if self.deferred {
                MetaFetch::Deferred { at }
            } else {
                MetaFetch::Finished {
                    error: self.error.take(),
                    at,
                }
            };
        }
    }
}

/// Independently reports on-disk MEDIA availability for a video tab. This is
/// not the cached YouTube page, tab hibernation, or a playable streaming URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TabMediaCache {
    pub state: &'static str, // cached | downloading | queued | failed | missing
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress_percent: Option<u8>,
}

impl TabMediaCache {
    fn missing() -> Self {
        Self {
            state: "missing",
            variant: None,
            progress_percent: None,
        }
    }
    fn progress(value: f64) -> Option<u8> {
        (value.is_finite() && value > 0.0).then(|| (value * 100.0).clamp(0.0, 99.0) as u8)
    }
    fn entry(entry: &EntryRow) -> Option<Self> {
        match entry.status.as_str() {
            "complete" => entry
                .file_path
                .as_deref()
                .filter(|path| {
                    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
                })
                .map(|_| Self {
                    state: "cached",
                    variant: Some(entry.variant.clone()),
                    progress_percent: None,
                }),
            "downloading" => Some(Self {
                state: "downloading",
                variant: None,
                progress_percent: Self::progress(entry.progress),
            }),
            "queued" => Some(Self {
                state: "queued",
                variant: None,
                progress_percent: None,
            }),
            "failed" | "canceled" => Some(Self {
                state: "failed",
                variant: None,
                progress_percent: None,
            }),
            _ => None,
        }
    }
    fn priority(&self) -> u8 {
        match self.state {
            "cached" => 4,
            "downloading" => 3,
            "queued" => 2,
            "failed" => 1,
            _ => 0,
        }
    }
    fn quality(&self) -> u32 {
        self.variant
            .as_deref()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }
    fn prefer(&self, other: &Self) -> bool {
        self.priority() > other.priority()
            || (self.priority() == other.priority() && self.quality() > other.quality())
            || (self.state == "downloading"
                && other.state == "downloading"
                && self.progress_percent > other.progress_percent)
    }
}

impl Core {
    /// Read all open watch tabs in one SQLite batch. A complete entry only
    /// counts as cached when the actual media file exists and is non-empty.
    /// The download status changes independently from the tab list revision.
    pub fn tab_media_caches(&self, video_ids: &[String]) -> Result<HashMap<String, TabMediaCache>> {
        self.tab_media_with_titles(video_ids, &mut HashMap::new())
    }

    pub fn tab_media_with_titles(
        &self,
        video_ids: &[String],
        titles: &mut HashMap<String, String>,
    ) -> Result<HashMap<String, TabMediaCache>> {
        let mut unique = Vec::new();
        let mut seen = HashSet::new();
        for id in video_ids {
            if valid_video_id(id) && seen.insert(id.as_str()) {
                unique.push(id.clone());
            }
        }
        let rows = self.video.entries_for_videos(&unique)?;
        let mut statuses: HashMap<String, TabMediaCache> = unique
            .iter()
            .map(|id| (id.clone(), TabMediaCache::missing()))
            .collect();
        for row in rows {
            if let Some(title) = row.title.as_ref().filter(|s| !s.is_empty()) {
                titles
                    .entry(row.video_id.clone())
                    .or_insert_with(|| title.clone());
            }
            if let Some(candidate) = TabMediaCache::entry(&row) {
                let current = statuses
                    .entry(row.video_id)
                    .or_insert_with(TabMediaCache::missing);
                if candidate.prefer(current) {
                    *current = candidate;
                }
            }
        }
        // An HLS stream can be resolving before its disk entry exists. Display
        // this as pending rather than incorrectly claiming it is not downloading.
        for id in unique {
            if let Some(job) = self.stream_job(&id) {
                let st = job.state.lock().unwrap_or_else(|e| e.into_inner());
                let candidate = match st.phase.as_str() {
                    "resolving" | "starting" => Some(TabMediaCache {
                        state: "queued",
                        variant: None,
                        progress_percent: None,
                    }),
                    "caching" | "done" => Some(TabMediaCache {
                        state: "downloading",
                        variant: None,
                        progress_percent: TabMediaCache::progress(st.progress),
                    }),
                    "failed" | "canceled" => Some(TabMediaCache {
                        state: "failed",
                        variant: None,
                        progress_percent: None,
                    }),
                    _ => None,
                };
                if let Some(candidate) = candidate {
                    let current = statuses.entry(id).or_insert_with(TabMediaCache::missing);
                    if candidate.prefer(current) {
                        *current = candidate;
                    }
                }
            }
        }
        Ok(statuses)
    }

    /// Persist an explicit background-tab acquisition without starting playback.
    /// The ordinary scheduler admits this queue entry into the local HLS/cache
    /// pipeline when capacity is available; opening many tabs never drops work
    /// at the foreground stream limit or preempts an existing download.
    pub fn prepare_background_watch(
        self: &Arc<Self>,
        video_id: &str,
        audio_only: bool,
    ) -> Result<Value> {
        if !valid_video_id(video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        self.resume_cleanup(video_id)?;
        // Share admission with foreground opens and other background intents.
        let _guard = self
            .streams
            .start_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = self.best_complete_entry(video_id) {
            self.video.touch(&entry.id, self.now())?;
            return Ok(self.watch_status(video_id));
        }
        if self.stream_job(video_id).is_some_and(|job| {
            matches!(
                job.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .phase
                    .as_str(),
                "resolving" | "starting" | "caching" | "done"
            )
        }) {
            return Ok(self.watch_status(video_id));
        }
        if let Some(entry) = self
            .video
            .entries_for_video(video_id)?
            .into_iter()
            .find(|entry| {
                matches!(entry.status.as_str(), "queued" | "downloading")
                    || self.is_running(&entry.id)
            })
        {
            self.video.touch(&entry.id, self.now())?;
            self.wake_scheduler();
            return Ok(self.watch_status(video_id));
        }
        let quality = if audio_only {
            crate::quality::Quality::Audio
        } else {
            crate::stream::variant_for_height(self.video.settings().watch_height)
        };
        let facts = self.facts_for(video_id);
        let decision = crate::rules::retention_for_request(&self.video.rules(), &facts);
        // A failed foreground/manual attempt may own this same row. Retag the
        // retry before create_entry wakes the scheduler; never retag a worker.
        if let Some(plan) = crate::ytdlp::plan_format(quality, self.tools().ffmpeg.found) {
            let id = crate::videodb::entry_id(video_id, plan.variant.as_str());
            if let Some(entry) = self.video.get_entry(&id)? {
                if matches!(entry.status.as_str(), "failed" | "canceled") && !self.is_running(&id) {
                    self.video.set_origin(&id, "background-tab")?;
                }
            }
        }
        self.create_entry(&facts, quality, &decision, "background-tab", false)?;
        Ok(self.watch_status(video_id))
    }

    /// Starts whatever is missing and returns the current status.
    pub fn watch_open(self: &Arc<Self>, video_id: &str, audio_only: bool) -> Result<Value> {
        self.watch_open_for(video_id, audio_only, None)
    }

    pub fn watch_open_for(
        self: &Arc<Self>,
        video_id: &str,
        audio_only: bool,
        request: Option<(&str, u64)>,
    ) -> Result<Value> {
        if !valid_video_id(video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        // Direct-file and stream opens supersede old compatibility work too.
        self.admit_playback_request(request)?;
        self.resume_cleanup(video_id)?;
        let cached = self.best_complete_entry(video_id);
        self.log_event("info", "watch.open", json!({"video_id":video_id,"cached":cached.is_some(),"entry_id":cached.as_ref().map(|e|&e.id),"container":cached.as_ref().and_then(|e|e.ext.as_ref()),"bytes":cached.as_ref().map(|e|e.size_bytes)}));
        self.ensure_meta(video_id);
        if let Some(entry) = self.best_complete_entry(video_id) {
            let playback = if matches!(entry.ext.as_deref(), Some("mkv" | "webm")) {
                self.prepare_local_playback_for(&entry.id, None, request)?
            } else {
                self.check_playback_request(request)?;
                Self::cached_file(&entry)
            };
            let _ = self.video.touch(&entry.id, self.now());
            return Ok(self.watch_status_inner(video_id, false, Some(playback)));
        }
        // Failures are reported through the status, not raised here.
        self.check_playback_request(request)?;
        match self.start_stream(video_id, audio_only) {
            Ok(_) => {
                self.streams
                    .errors
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(video_id);
            }
            Err(e) => self.record_start_error(video_id, &e),
        }
        Ok(self.watch_status(video_id))
    }

    /// Watch inputs for the server/PWA adapter, not a native wire response.
    pub fn watch_open_for_web(self: &Arc<Self>, video_id: &str, audio_only: bool) -> Result<Value> {
        if !valid_video_id(video_id) {
            return Err(Error::bad("invalid video_id"));
        }
        self.resume_cleanup(video_id)?;
        let cached = self.best_complete_entry(video_id);
        self.log_event("info", "watch.open", json!({"video_id":video_id,"cached":cached.is_some(),"entry_id":cached.as_ref().map(|e|&e.id),"container":cached.as_ref().and_then(|e|e.ext.as_ref()),"bytes":cached.as_ref().map(|e|e.size_bytes)}));
        self.finish_web_watch_open(video_id, audio_only, cached)
    }

    fn finish_web_watch_open(
        self: &Arc<Self>,
        video_id: &str,
        audio_only: bool,
        cached: Option<EntryRow>,
    ) -> Result<Value> {
        let fetch_meta = cached.is_some()
            || self.start_stream_for_web(video_id, audio_only)
                != Some(crate::stream_diag::FailureReason::Busy);
        // A scheduler download can finish while stream admission is in flight.
        // Prepare the same completed entry that this response will advertise.
        let playback = if let Some(entry) = self.best_complete_entry(video_id) {
            let playback = if needs_web_compatibility(&entry) {
                self.prepare_local_playback_for_web(&entry.id)?
            } else {
                self.cached_watch_playback(&entry, true)
            };
            let _ = self.video.touch(&entry.id, self.now());
            Some(playback)
        } else {
            None
        };
        if fetch_meta {
            self.ensure_meta_for_web(video_id);
        }
        Ok(self.watch_status_inner(video_id, true, playback))
    }

    pub fn best_complete_entry(&self, video_id: &str) -> Option<EntryRow> {
        self.video
            .entries_for_video(video_id)
            .ok()?
            .into_iter()
            .filter(|e| {
                e.is_complete()
                    && e.file_path
                        .as_deref()
                        .is_some_and(|p| std::path::Path::new(p).exists())
            })
            .max_by_key(|e| {
                e.actual_height.unwrap_or_else(|| {
                    crate::quality::Quality::parse(&e.variant).map_or(0, |q| q.height())
                })
            })
    }

    /// Fetches the watch page in the background when metadata (or comments) are not cached.
    pub fn ensure_meta(self: &Arc<Self>, video_id: &str) {
        if self.is_offline() {
            return;
        }
        // TikTok metadata arrives through the source capture adapter; the
        // YouTube Innertube metadata service cannot resolve TikTok IDs.
        if video_id.starts_with("tt_") {
            return;
        }
        let now = self.now();
        let have_meta = self.content.has(KIND_META, video_id, now);
        let retained_comments = self.content.has(KIND_COMMENTS, video_id, now);
        let have_comments = self.content.is_fresh(KIND_COMMENTS, video_id, now);
        if have_meta && have_comments {
            return;
        }
        {
            let mut f = self.meta_fetches.lock().unwrap_or_else(|e| e.into_inner());
            match f.get(video_id) {
                Some(state) if state.is_empty() => return, // running
                Some(state) if state == "ok" && have_meta && !retained_comments => return,
                _ => {}
            }
            f.insert(video_id.to_string(), String::new());
        }
        let core = self.clone();
        let id = video_id.to_string();
        let spawned = std::thread::Builder::new()
            .name(format!("muninn-meta-{id}"))
            .spawn(move || {
                let result = core.fetch_watch_with_confirmed_comments(&id);
                let state = match result {
                    Ok(_) => "ok".to_string(),
                    Err(e) => e.to_string(),
                };
                core.meta_fetches
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, state);
            });
        if spawned.is_err() {
            self.meta_fetches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    video_id.to_string(),
                    "could not start the fetch thread".into(),
                );
        }
    }

    /// Desktop sidebar backfill uses the same worker limit as web metadata prep.
    pub fn start_title_backfill(self: &Arc<Self>, video_id: &str) -> bool {
        if self.is_offline() || !valid_video_id(video_id) || video_id.starts_with("tt_") {
            return false;
        }
        self.start_bounded_metadata(video_id, false, true, false)
    }

    pub fn title_backfill_running(&self, video_id: &str) -> bool {
        matches!(
            self.web_meta_fetches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&format!("title:{video_id}")),
            Some(MetaFetch::Running)
        )
    }

    pub fn title_backfill_retryable(&self, video_id: &str) -> bool {
        matches!(
            self.web_meta_fetches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&format!("title:{video_id}")),
            Some(
                MetaFetch::Running
                    | MetaFetch::Deferred { .. }
                    | MetaFetch::Busy { .. }
                    | MetaFetch::Finished { error: Some(_), .. }
            )
        )
    }

    pub fn title_backfill_deferred(&self, video_id: &str) -> bool {
        let fetches = self
            .web_meta_fetches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let fetch = fetches.get(&format!("title:{video_id}"));
        matches!(fetch, Some(MetaFetch::Deferred { .. }))
    }

    fn fetch_watch_with_confirmed_comments(&self, id: &str) -> Result<WatchFetch> {
        let fetched = self.fetch_watch(id)?;
        let now = self.now();
        let confirmed = self.content.is_fresh(KIND_COMMENTS, id, now);
        if confirmed {
            Ok(fetched)
        } else {
            Err(Error::other("Watch comments could not be confirmed"))
        }
    }

    /// Re-admit metadata work from an explicit PWA retry without opening playback.
    pub fn retry_watch_comments_for_web(self: &Arc<Self>, video_id: &str) -> Result<Value> {
        if !valid_video_id(video_id) {
            return Err(Error::bad("invalid video id"));
        }
        if self.is_offline() {
            return Err(Error::Conflict(crate::offline::OFFLINE_MESSAGE.into()));
        }
        if self
            .content
            .is_fresh(crate::content::KIND_COMMENTS, video_id, self.now())
        {
            return Ok(self.watch_status_for_web(video_id));
        }
        if !video_id.starts_with("tt_")
            && !self.start_bounded_metadata(video_id, false, false, true)
        {
            return Err(Error::Conflict(META_BUSY.into()));
        }
        Ok(self.watch_status_for_web(video_id))
    }

    /// Bounded metadata admission for web Watch preparation.
    /// False means no metadata worker is available; the caller can retry.
    fn ensure_meta_for_web(self: &Arc<Self>, video_id: &str) -> bool {
        // TikTok metadata arrives through the source capture adapter.
        if self.is_offline() || video_id.starts_with("tt_") {
            return true;
        }
        let now = self.now();
        let have_meta = self.content.has(KIND_META, video_id, now);
        let have_comments = self.content.is_fresh(KIND_COMMENTS, video_id, now);
        if have_meta && have_comments {
            return true;
        }
        let already_tried_without_comments = have_meta
            && !self
                .content
                .has(crate::content::KIND_COMMENTS, video_id, now);
        self.start_bounded_metadata(video_id, already_tried_without_comments, false, false)
    }

    fn start_bounded_metadata(
        self: &Arc<Self>,
        video_id: &str,
        have_meta: bool,
        title_only: bool,
        explicit_retry: bool,
    ) -> bool {
        let key = if title_only {
            format!("title:{video_id}")
        } else {
            video_id.to_owned()
        };
        {
            let mut fetches = self
                .web_meta_fetches
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match reserve_meta(&mut fetches, &key, have_meta) {
                MetaAdmission::Start => (),
                MetaAdmission::Join | MetaAdmission::Cached => return true,
                MetaAdmission::CoolingDown => return !explicit_retry,
                MetaAdmission::Busy => return false,
            }
        }
        let core = self.clone();
        let id = video_id.to_string();
        let slot_id = key.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("muninn-meta-{id}"))
            .spawn(move || {
                let mut slot = MetaReservation {
                    core: &core,
                    id: slot_id,
                    error: Some(META_WORKER_FAILED.into()),
                    deferred: title_only && core.is_offline(),
                };
                if slot.deferred {
                    return;
                }
                let result = if title_only {
                    core.fetch_watch_metadata(&id)
                } else {
                    core.fetch_watch_with_confirmed_comments(&id)
                };
                slot.deferred = title_only
                    && matches!(&result, Err(crate::Error::Conflict(message)) if message == crate::offline::OFFLINE_MESSAGE);
                slot.error = result.err().map(|e| e.to_string());
            });
        if spawned.is_err() {
            self.web_meta_fetches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, MetaFetch::Busy { at: Instant::now() });
            return false;
        }
        true
    }

    pub fn watch_status(&self, video_id: &str) -> Value {
        self.watch_status_inner(video_id, false, None)
    }

    /// Includes web-only idle/retry hints for projection by the server adapter.
    pub fn watch_status_for_web(&self, video_id: &str) -> Value {
        self.watch_status_inner(video_id, true, None)
    }

    fn cached_watch_playback(&self, entry: &EntryRow, web: bool) -> Value {
        let local = if web {
            self.local_playback_status_for_web(&entry.id)
        } else {
            None
        };
        local.unwrap_or_else(|| {
            if web && needs_web_compatibility(entry) {
                // Polling is read-only. Ask the client to reopen rather than
                // hand it a raw URL or wait for a job that was never started.
                return json!({"state": "error", "reason": "preparation_required", "retryable": true, "ready": false,
                    "entry_id": entry.id, "variant": entry.variant, "height": entry.actual_height});
            }
            Self::cached_file(entry)
        })
    }

    fn cached_file(entry: &EntryRow) -> Value {
        json!({
            "state": "cached", "kind": "file", "entry_id": entry.id, "variant": entry.variant, "height": entry.actual_height, "ready": true,
            "url_path": format!("/media/{}", entry.id), "progress": 1.0,
        })
    }

    fn watch_status_inner(&self, video_id: &str, web: bool, playback: Option<Value>) -> Value {
        let now = if self.is_offline() { 0 } else { self.now() };
        let have_meta = self.content.has(KIND_META, video_id, now);
        let comments_now = self.now();
        let comments_fresh = self.content.is_fresh(KIND_COMMENTS, video_id, comments_now);
        let (meta_state, meta_error, comments_loading, meta_retryable, comments_failed) = if web {
            let fetch = self
                .web_meta_fetches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(video_id)
                .cloned();
            let loading = matches!(fetch, Some(MetaFetch::Running));
            let retryable = matches!(
                fetch,
                Some(MetaFetch::Busy { .. } | MetaFetch::Finished { error: Some(_), .. })
            );
            let failed = matches!(
                &fetch,
                Some(MetaFetch::Busy { .. } | MetaFetch::Finished { error: Some(_), .. })
            );
            let (state, error) = match (have_meta, fetch) {
                (true, _) => ("ready", None),
                (false, Some(MetaFetch::Running)) => ("loading", None),
                (false, Some(MetaFetch::Busy { .. })) => ("error", Some(META_BUSY.into())),
                (
                    false,
                    Some(MetaFetch::Finished {
                        error: Some(error), ..
                    }),
                ) => ("error", Some(error)),
                (false, _) => ("idle", None),
            };
            (state, error, loading, retryable, failed)
        } else {
            let fetch = self
                .meta_fetches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(video_id)
                .cloned();
            let (state, error) = match (have_meta, fetch.as_deref()) {
                (true, _) => ("ready", None),
                (false, Some("" | "ok") | None) => ("loading", None),
                (false, Some(err)) => ("error", Some(err.to_string())),
            };
            let failed = fetch
                .as_deref()
                .is_some_and(|state| !state.is_empty() && state != "ok");
            (state, error, fetch.as_deref() == Some(""), false, failed)
        };
        let playback = if let Some(playback) = playback {
            playback
        } else if let Some(entry) = self.best_complete_entry(video_id) {
            self.cached_watch_playback(&entry, web)
        } else {
            let stream = self.stream_job(video_id).map(|job| {
                let state = job.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
                (job, state)
            });
            let admission_error = if web {
                self.web_start_error(video_id, stream.as_ref().map(|(_, state)| state))
            } else if stream.is_none() {
                self.streams
                    .errors
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(video_id)
                    .cloned()
            } else {
                None
            };
            if let Some(err) = admission_error {
                json!({"state": "error", "ready": false, "error": err.message, "reason": err.reason.as_str(), "retryable": err.reason.retryable()})
            } else if let Some((job, s)) = stream {
                let (segments, finished) = if web {
                    playlist_progress_for_web(&job.hls_dir)
                } else {
                    playlist_progress(&job.hls_dir)
                };
                let ready =
                    (segments >= 2 || finished) && matches!(s.phase.as_str(), "caching" | "done");
                let dir = format!("{}.{}", video_id, s.variant);
                json!({
                    "state": match s.phase.as_str() { "failed" | "canceled" => "error", "resolving" | "starting" => "resolving", _ => "streaming" },
                    "phase": s.phase, "kind": "hls", "entry_id": s.entry_id, "variant": s.variant, "height": s.height, "ready": ready,
                    "progress": s.progress, "error": s.error, "reason": s.reason, "retryable": s.retryable, "attempt": s.attempt, "segments": segments, "duration_seconds": s.duration_seconds, "audio_only": s.audio_only,
                    "url_path": format!("/h/{}/{}/index.m3u8", self.token(), dir),
                    "started_ms": s.started_ms, "start_budget_ms": self.streams.tuning.lock().unwrap_or_else(|e| e.into_inner()).worst_case_start().as_millis() as u64, "first_segment_ms": s.first_segment_ms,
                    "time_to_first_segment_ms": s.first_segment_ms.map(|f| f - s.started_ms),
                })
            } else {
                json!({"state": "none", "ready": false})
            }
        };
        let comments = self
            .content
            .get_json(crate::content::KIND_COMMENTS, video_id, now)
            .ok()
            .flatten();
        let comments_count = comments
            .as_ref()
            .and_then(|v| v["comments"].as_array())
            .map_or(0, Vec::len);
        let comments_revision = comments.as_ref().map(|value| {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            value.to_string().hash(&mut hasher);
            format!("{:016x}", hasher.finish())
        });
        let mut status = json!({"video_id": video_id, "meta_state": meta_state, "meta_error": meta_error, "comments_loading":comments_loading,"comments_failed":comments_failed && !comments_fresh,"comments_cached":comments_fresh,"comments_count":comments_count,"comments_revision":comments_revision,"has_more_comments": self.has_more_comments(video_id), "playback": playback, "completion_policy": self.completion_policy(video_id)});
        if web {
            status["meta_retryable"] = json!(meta_retryable);
            status["comments_server_offline"] = json!(self.is_offline());
        }
        status
    }
}

fn needs_web_compatibility(entry: &EntryRow) -> bool {
    matches!(entry.ext.as_deref(), Some("mkv" | "webm"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::testutil::test_core;
    use crate::videodb::STATUS_COMPLETE;
    use crate::ytdlp::{Fetcher, HttpResponse};

    struct PanickingFetch;
    impl Fetcher for PanickingFetch {
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            panic!("fixture metadata panic")
        }
        fn request(
            &self,
            _: &str,
            _: &str,
            _: &[(&str, String)],
            _: Option<&[u8]>,
            _: u64,
        ) -> Result<HttpResponse> {
            panic!("fixture metadata panic")
        }
    }

    fn wait_for_meta_error(core: &Core, id: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = core.watch_status_for_web(id);
            if status["meta_state"] == "error" && status["meta_error"] != META_BUSY {
                assert_eq!(status["meta_error"], META_WORKER_FAILED);
                assert_eq!(status["comments_loading"], false);
                assert_eq!(status["meta_retryable"], true);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "metadata worker did not release its slot"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn metadata_worker_panics_release_slots() {
        let (_dir, core) = test_core(None, Some(Arc::new(PanickingFetch)));
        for n in 0..MAX_META_WORKERS + 1 {
            let id = format!("worker{n:05}");
            assert!(core.ensure_meta_for_web(&id));
            wait_for_meta_error(&core, &id);
        }
    }

    #[test]
    fn saturated_metadata_status_is_retryable_on_open_and_poll() {
        let (_dir, core) = test_core(None, Some(Arc::new(PanickingFetch)));
        for n in 0..MAX_META_WORKERS {
            core.web_meta_fetches
                .lock()
                .unwrap()
                .insert(format!("worker{n:05}"), MetaFetch::Running);
        }
        let id = "aaaaaaaaaaa";
        let opened = core.watch_open_for_web(id, false).unwrap();
        let polled = core.watch_status_for_web(id);
        for status in [opened, polled] {
            assert_eq!(status["meta_state"], "error");
            assert_eq!(status["meta_error"], META_BUSY);
            assert_eq!(status["meta_retryable"], true);
            assert_eq!(status["comments_loading"], false);
        }
        core.web_meta_fetches.lock().unwrap().remove("worker00000");
        assert!(
            core.ensure_meta_for_web(id),
            "an explicit retry can use the next available slot"
        );
        wait_for_meta_error(&core, id);
    }

    #[test]
    fn native_media_import_enriches_even_when_web_metadata_slots_are_full() {
        let (dir, core) = test_core(None, Some(Arc::new(FailingFetch::default())));
        for n in 0..MAX_META_WORKERS {
            core.web_meta_fetches
                .lock()
                .unwrap()
                .insert(format!("worker{n:05}"), MetaFetch::Running);
        }
        let id = "aaaaaaaaaaa";
        assert!(!core.ensure_meta_for_web(id));
        let source = dir.path().join("fixture.mp4");
        std::fs::write(&source, b"import fixture").unwrap();
        let result = core
            .import_media(crate::imports::MediaImport {
                path: source,
                video_id: Some(id.into()),
                metadata: None,
                move_file: false,
                enrich: true,
                dry_run: false,
            })
            .unwrap();
        assert_eq!(result["ok"], true);
        assert!(
            result.get("enrichment").is_none(),
            "native import response has no web admission field"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !core
            .meta_fetches
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|s| s.contains("metadata fixture"))
        {
            assert!(
                Instant::now() < deadline,
                "native import never requested enrichment"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let entry = core.best_complete_entry(id).unwrap();
        assert!(entry.protected);
        assert_eq!(
            std::fs::read(entry.file_path.unwrap()).unwrap().as_slice(),
            b"import fixture"
        );
        let status = core.watch_status_for_web(id);
        assert_eq!(
            status["meta_state"], "ready",
            "imported metadata is still available"
        );
        assert_eq!(status["meta_retryable"], true);
        assert_eq!(status["comments_loading"], false);
        assert_eq!(core.watch_status(id)["meta_state"], "ready");
        assert_eq!(core.watch_status(id)["comments_failed"], true);
        assert!(core.watch_status(id).get("meta_retryable").is_none());
    }

    #[derive(Default)]
    struct FailingFetch(std::sync::atomic::AtomicUsize);
    impl Fetcher for FailingFetch {
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            Err(Error::other("metadata fixture"))
        }
        fn request(
            &self,
            _: &str,
            _: &str,
            _: &[(&str, String)],
            _: Option<&[u8]>,
            _: u64,
        ) -> Result<HttpResponse> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(Error::other("metadata fixture"))
        }
    }

    #[test]
    fn native_watch_enriches_before_preparation_failure_and_retries_without_web_cooldown() {
        let fetcher = Arc::new(FailingFetch::default());
        let (_dir, core) = test_core(None, Some(fetcher.clone()));
        let id = "aaaaaaaaaaa";
        let path = core.paths.video_dir.join("fixture.mkv");
        std::fs::write(&path, b"fixture").unwrap();
        let mut entry = EntryRow::new(id, "360", "360", "manual", 1);
        entry.file_path = Some(path.display().to_string());
        entry.ext = Some("mkv".into());
        entry.status = STATUS_COMPLETE.into();
        core.video.insert_entry(&entry).unwrap();
        core.tools.write().unwrap().ffmpeg.path = None;

        for attempt in 1..=2 {
            assert!(core.watch_open(id, false).is_err());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let status = core.watch_status(id);
                assert!(status.get("meta_retryable").is_none());
                if status["meta_state"] == "error" {
                    assert!(status["meta_error"]
                        .as_str()
                        .unwrap()
                        .contains("metadata fixture"));
                    assert_eq!(status["comments_loading"], false);
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "native metadata did not start before failing preparation"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(fetcher.0.load(std::sync::atomic::Ordering::SeqCst), attempt);
        }
        assert!(core.watch_open_for_web(id, false).is_err());
        assert_eq!(core.watch_status_for_web(id)["meta_state"], "idle");
    }

    #[test]
    fn saturated_stream_admission_does_not_reserve_metadata() {
        use crate::stream::{StreamJob, StreamState};
        use std::sync::Mutex;

        let (_dir, core) = test_core(None, None);
        assert!(!core.is_offline());
        for n in 0..4 {
            let id = format!("active{n:05}");
            core.streams.jobs.lock().unwrap().insert(
                id.clone(),
                Arc::new(StreamJob {
                    video_id: id,
                    hls_dir: core.paths.cache_dir.join("fixture"),
                    state: Mutex::new(StreamState {
                        phase: "caching".into(),
                        ..Default::default()
                    }),
                }),
            );
        }
        for n in 0..150 {
            let id = format!("denied{n:05}");
            let status = core.watch_open_for_web(&id, false).unwrap();
            assert_eq!(status["playback"]["reason"], "busy");
            assert_eq!(status["playback"]["retryable"], true);
        }
        assert!(core.web_meta_fetches.lock().unwrap().is_empty());
        assert_eq!(core.web_start_error_count(), 128);
    }

    #[test]
    fn web_watch_row_write_failure_leaves_no_job_to_join() {
        // TikTok watch metadata is supplied by capture; these opens use no network.
        let id = "tt_123456789012345";
        for (operation, row, with_incumbent) in [
            ("DELETE", "OLD", true),
            ("INSERT", "NEW", false),
            ("INSERT", "NEW", true),
        ] {
            let (_dir, core) = test_core(None, None);
            let mut settings = core.video.settings();
            settings.min_free_bytes = 0;
            core.video.put_settings(&settings).unwrap();
            {
                // Bypass tool admission only; a database refusal must never launch a helper.
                let mut tools = core.tools.write().unwrap();
                tools.ytdlp.installed = true;
                tools.ffmpeg.path = Some("unused-ffmpeg-fixture".into());
            }
            let entry_id = crate::videodb::entry_id(id, "audio");
            let incumbent = with_incumbent.then(|| {
                let mut old = crate::videodb::EntryRow::new(id, "audio", "audio", "manual", 1);
                old.status = crate::videodb::STATUS_FAILED.into();
                old.protected = operation == "INSERT";
                core.video.insert_entry(&old).unwrap();
                old
            });
            let db = rusqlite::Connection::open(core.paths.db_dir.join("video.sqlite")).unwrap();
            db.execute_batch(&format!(
                "CREATE TRIGGER reject_watch_write BEFORE {operation} ON entries
                 WHEN {row}.video_id = '{id}' BEGIN SELECT RAISE(ABORT, 'entry write blocked'); END;"
            )).unwrap();

            for attempt in 1..=2 {
                let opened = core.watch_open_for_web(id, true).unwrap();
                let polled = core.watch_status_for_web(id);
                for status in [opened, polled] {
                    assert_eq!(
                        status["playback"]["state"], "error",
                        "{operation} attempt {attempt}"
                    );
                    assert!(status["playback"]["error"]
                        .as_str()
                        .is_some_and(|s| s.contains("entry write blocked")));
                    assert_eq!(status["playback"]["retryable"], true);
                }
                assert!(
                    core.stream_job(id).is_none(),
                    "refused {operation} published a job"
                );
                assert_eq!(core.running_count(), 0);
                assert_eq!(core.video.get_entry(&entry_id).unwrap(), incumbent,
                    "refused {operation} changed the entry on attempt {attempt} (incumbent: {with_incumbent})");
            }
        }
    }

    struct NoCommentsToken;

    impl Fetcher for NoCommentsToken {
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            unreachable!("watch pages are loaded through request")
        }

        fn request(
            &self,
            _: &str,
            _: &str,
            _: &[(&str, String)],
            _: Option<&[u8]>,
            _: u64,
        ) -> Result<HttpResponse> {
            Ok(HttpResponse {
                status: 200,
                content_encoding: None,
                body: br#"<script>var ytInitialData = {};</script>"INNERTUBE_CONTEXT_CLIENT_VERSION":"2.20261015.01.00""#
                    .to_vec(),
            })
        }
    }

    #[test]
    fn titled_watch_without_a_comment_token_reports_failure_on_both_clients() {
        let (_dir, core) = test_core(None, Some(Arc::new(NoCommentsToken)));
        let id = "aaaaaaaaaaa";
        core.content
            .put_json(
                KIND_META,
                id,
                &json!({"title": "Fixture"}),
                Some(60_000),
                core.now(),
            )
            .unwrap();
        assert_eq!(core.fetch_watch(id).unwrap().title, "Fixture");
        core.ensure_meta(id);
        let wait_for_failure = |web: bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let status = if web {
                    core.watch_status_for_web(id)
                } else {
                    core.watch_status(id)
                };
                if status["comments_failed"] == true {
                    assert_eq!(status["meta_state"], "ready");
                    assert_eq!(status["comments_loading"], false);
                    break;
                }
                assert!(Instant::now() < deadline, "worker never reported failure");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for_failure(false);
        let _ = core.retry_watch_comments_for_web(id);
        wait_for_failure(true);
        assert!(matches!(
            core.retry_watch_comments_for_web(id),
            Err(Error::Conflict(_))
        ));
        if let Some(MetaFetch::Finished { at, .. }) =
            core.web_meta_fetches.lock().unwrap().get_mut(id)
        {
            *at -= META_RETRY_DELAY;
        }
        // Admission succeeds even if the deterministic worker finishes before status is read.
        assert!(core.retry_watch_comments_for_web(id).is_ok());
        wait_for_failure(true);
        assert!(core.stream_job(id).is_none());
    }

    #[test]
    fn explicit_web_comments_retry_reports_cooldown_and_prefers_fresh_cache() {
        let (_dir, core) = test_core(None, None);
        let id = "aaaaaaaaaaa";
        core.web_meta_fetches.lock().unwrap().insert(
            id.into(),
            MetaFetch::Finished {
                error: Some("fixture upstream failure".into()),
                at: Instant::now(),
            },
        );
        assert_eq!(core.watch_status_for_web(id)["comments_failed"], true);
        assert!(matches!(
            core.retry_watch_comments_for_web(id),
            Err(Error::Conflict(_))
        ));
        for n in 0..MAX_META_WORKERS {
            core.web_meta_fetches
                .lock()
                .unwrap()
                .insert(n.to_string(), MetaFetch::Running);
        }
        core.content
            .put_json(
                crate::content::KIND_COMMENTS,
                id,
                &json!({"comments": []}),
                Some(60_000),
                core.now(),
            )
            .unwrap();
        let status = core.retry_watch_comments_for_web(id).unwrap();
        assert_eq!(status["comments_failed"], false);
        assert_eq!(status["comments_loading"], false);
        assert!(core.stream_job(id).is_none());
    }

    #[test]
    fn metadata_reservations_bound_workers_and_retained_results() {
        let mut fetches = HashMap::new();
        for n in 0..MAX_META_WORKERS {
            assert_eq!(
                reserve_meta(&mut fetches, &n.to_string(), false),
                MetaAdmission::Start
            );
        }
        assert_eq!(reserve_meta(&mut fetches, "0", false), MetaAdmission::Join);
        assert_eq!(
            reserve_meta(&mut fetches, "overflow", false),
            MetaAdmission::Busy
        );
        fetches.insert(
            "0".into(),
            MetaFetch::Finished {
                error: None,
                at: Instant::now(),
            },
        );
        for n in MAX_META_WORKERS..MAX_META_RECORDS * 2 {
            let id = n.to_string();
            assert_eq!(reserve_meta(&mut fetches, &id, false), MetaAdmission::Start);
            let result = MetaFetch::Finished {
                error: Some("fixture".into()),
                at: Instant::now(),
            };
            fetches.insert(id, result);
        }
        assert_eq!(fetches.len(), MAX_META_RECORDS);
        for id in ["1", "2", "3"] {
            assert!(matches!(fetches.get(id), Some(MetaFetch::Running)));
        }
    }

    #[test]
    fn tab_media_status_checks_the_disk_and_tracks_partial_work() {
        let (dir, core) = test_core(None, None);
        let video = "aaaaaaaaaaa".to_string();
        assert_eq!(
            core.tab_media_caches(&[video.clone()]).unwrap()[&video].state,
            "missing"
        );
        let mut cached = EntryRow::new(&video, "360", "360", "test", 1);
        cached.status = STATUS_COMPLETE.into();
        cached.file_path = Some(
            dir.path()
                .join("not-present.mp4")
                .to_string_lossy()
                .into_owned(),
        );
        core.video.insert_entry(&cached).unwrap();
        assert_eq!(
            core.tab_media_caches(&[video.clone()]).unwrap()[&video].state,
            "missing",
            "a completed DB row without a file is not cached media"
        );
        std::fs::write(cached.file_path.as_ref().unwrap(), b"downloaded").unwrap();
        let state = &core.tab_media_caches(&[video.clone()]).unwrap()[&video];
        assert_eq!(
            (state.state, state.variant.as_deref()),
            ("cached", Some("360"))
        );
        let mut queued = EntryRow::new("bbbbbbbbbbb", "720", "720", "test", 1);
        core.video.insert_entry(&queued).unwrap();
        assert_eq!(
            core.tab_media_caches(&["bbbbbbbbbbb".into()]).unwrap()["bbbbbbbbbbb"].state,
            "queued"
        );
        queued.status = "downloading".into();
        queued.progress = 0.47;
        core.video
            .set_status(&queued.id, "downloading", None, 2)
            .unwrap();
        core.video
            .set_progress(&queued.id, 47, Some(100), 0.47, None)
            .unwrap();
        let status = core.tab_media_caches(&["bbbbbbbbbbb".into()]).unwrap();
        assert_eq!(status["bbbbbbbbbbb"].state, "downloading");
        assert_eq!(status["bbbbbbbbbbb"].progress_percent, Some(47));
    }

    #[test]
    fn background_intents_are_durable_beyond_four_tabs_and_never_report_playback() {
        let (dir, core) = test_core(None, None);
        let mut settings = core.video.settings();
        settings.auto_prefetch = false;
        settings.offline_mode = true;
        core.apply_settings(&settings).unwrap();
        core.tools.write().unwrap().ffmpeg.found = true;
        let ids: Vec<String> = (0..8).map(|index| format!("video{index:06}")).collect();
        for id in &ids {
            assert_eq!(
                core.prepare_background_watch(id, false).unwrap()["playback"]["ready"],
                false
            );
        }
        let repeats: Vec<_> = (0..8)
            .map(|_| {
                let core = core.clone();
                let id = ids[0].clone();
                std::thread::spawn(move || core.prepare_background_watch(&id, false).unwrap())
            })
            .collect();
        for thread in repeats {
            thread.join().unwrap();
        }
        let entries = core.video.list_entries().unwrap();
        assert_eq!(entries.len(), 8);
        assert!(entries.iter().all(|entry| entry.status == "queued"
            && entry.origin == "background-tab"
            && entry.variant == "720"));
        core.start_queued();
        assert_eq!(
            core.running_count(),
            0,
            "offline intent stays pending without network"
        );
        assert!(core.streams.jobs.lock().unwrap().is_empty());
        assert!(core.meta_fetches.lock().unwrap().is_empty());
        assert!(
            core.pending_opens(0).1.is_empty(),
            "background intent must not request focus"
        );
        for id in &ids {
            assert!(core.content.get_progress(id).unwrap().is_none());
        }
        drop(core);
        let reopened = Core::open(crate::CoreConfig {
            data_dir: dir.path().to_path_buf(),
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            reopened.video.entries_with_status("queued").unwrap().len(),
            8
        );
        assert!(reopened.pending_opens(0).1.is_empty());
        assert_eq!(reopened.running_count(), 0);
    }

    #[test]
    fn background_intent_reuses_kept_cache_without_new_work_or_progress() {
        let (_dir, core) = test_core(None, None);
        let mut settings = core.video.settings();
        settings.offline_mode = true;
        core.apply_settings(&settings).unwrap();
        let path = core.paths.library_dir.join("aaaaaaaaaaa.360.mp4");
        std::fs::write(&path, b"synthetic cache").unwrap();
        let mut entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", 1);
        entry.status = STATUS_COMPLETE.into();
        entry.protected = true;
        entry.file_path = Some(path.display().to_string());
        entry.ext = Some("mp4".into());
        core.video.insert_entry(&entry).unwrap();
        let status = core.prepare_background_watch("aaaaaaaaaaa", false).unwrap();
        assert_eq!(status["playback"]["url_path"], "/media/aaaaaaaaaaa.360");
        let entries = core.video.entries_for_video("aaaaaaaaaaa").unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].protected && path.exists());
        assert!(core.stream_job("aaaaaaaaaaa").is_none());
        assert!(core.content.get_progress("aaaaaaaaaaa").unwrap().is_none());
        assert!(core.pending_opens(0).1.is_empty());
    }

    #[test]
    fn background_intent_reuses_existing_queue_and_retags_only_a_stopped_retry() {
        let (_dir, core) = test_core(None, None);
        core.tools.write().unwrap().ffmpeg.found = true;
        let mut entry = EntryRow::new("aaaaaaaaaaa", "720", "720", "manual", 1);
        entry.protected = true;
        core.video.insert_entry(&entry).unwrap();
        core.prepare_background_watch("aaaaaaaaaaa", false).unwrap();
        assert_eq!(
            core.video.get_entry(&entry.id).unwrap().unwrap().origin,
            "manual"
        );
        core.video
            .set_status(&entry.id, "canceled", None, core.now())
            .unwrap();
        core.prepare_background_watch("aaaaaaaaaaa", false).unwrap();
        let revived = core.video.get_entry(&entry.id).unwrap().unwrap();
        assert_eq!(
            (revived.origin.as_str(), revived.status.as_str()),
            ("background-tab", "queued")
        );
        assert!(revived.protected);
        assert_eq!(
            core.video.entries_for_video("aaaaaaaaaaa").unwrap().len(),
            1
        );
        assert!(core.content.get_progress("aaaaaaaaaaa").unwrap().is_none());
        assert!(core.prepare_background_watch("../invalid", false).is_err());
    }

    #[test]
    fn player_completion_policy_uses_current_settings_and_matching_rules() {
        use crate::automation::{Automation, CompletionAction, CompletionRule};
        let (_d, core) = test_core(None, None);
        let mut config = Automation {
            completion_percent: 80,
            cleanup_delay_seconds: 7200,
            ..Default::default()
        };
        core.put_automation(&config).unwrap();
        let policy = core.watch_status("aaaaaaaaaaa")["completion_policy"].clone();
        assert_eq!(
            policy,
            json!({"completion_percent":80,"cleanup_delay_seconds":7200,"action":"delete"})
        );
        config.cleanup_completed = false;
        core.put_automation(&config).unwrap();
        assert!(core.watch_status("aaaaaaaaaaa")["completion_policy"]["action"].is_null());
        config.completion_rules.push(CompletionRule {
            name: "Keep these videos".into(),
            matcher: Default::default(),
            action: CompletionAction::Keep,
        });
        core.put_automation(&config).unwrap();
        assert_eq!(
            core.watch_status("aaaaaaaaaaa")["completion_policy"]["action"],
            "keep"
        );
    }

    #[test]
    fn a_complete_cache_entry_wins_and_is_served_from_disk() {
        let (_d, core) = test_core(None, None);
        let path = core.paths.video_dir.join("aaaaaaaaaaa.480.mp4");
        std::fs::write(&path, vec![0u8; 100]).unwrap();
        let mut e = EntryRow::new("aaaaaaaaaaa", "480", "480", "play", 1);
        e.status = STATUS_COMPLETE.into();
        e.file_path = Some(path.display().to_string());
        e.ext = Some("mp4".into());
        e.size_bytes = 100;
        e.actual_height = Some(480);
        core.video.insert_entry(&e).unwrap();
        let s = core.watch_status("aaaaaaaaaaa");
        assert_eq!(s["playback"]["state"], "cached");
        assert_eq!(s["playback"]["url_path"], "/media/aaaaaaaaaaa.480");
        assert_eq!(s["meta_state"], "loading");
        assert_eq!(
            core.watch_status_for_web("aaaaaaaaaaa")["meta_state"],
            "idle"
        );
        // Opening it never starts a stream.
        let (_d2, core2) = test_core(None, None);
        assert!(core2.stream_job("aaaaaaaaaaa").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn web_watch_prepares_webm_completed_after_its_first_cache_lookup() {
        use std::os::unix::fs::PermissionsExt;

        let (dir, core) = test_core(None, None);
        let mut settings = core.video.settings();
        settings.offline_mode = true; // No stream or metadata fetches, only local preparation.
        settings.min_free_bytes = 0;
        core.apply_settings(&settings).unwrap();
        let ffmpeg = dir.path().join("ffmpeg-fixture");
        std::fs::write(
            &ffmpeg,
            r#"#!/bin/sh
for last do :; done
case "$last" in
    */index.m3u8)
        printf '%s' 'segment fixture' > "${last%/*}/seg_00000.m4s"
        printf '%s' 'init fixture' > "${last%/*}/init.mp4"
        cat > "$last" <<'EOF'
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MAP:URI="init.mp4"
#EXTINF:3.0,
seg_00000.m4s
#EXT-X-ENDLIST
EOF
        ;;
    *) echo 'Stream #0:0: Video: h264 (High), yuv420p(progressive), 160x90' >&2;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
        core.tools.write().unwrap().ffmpeg.path = Some(ffmpeg.display().to_string());

        let id = "aaaaaaaaaaa";
        let mut entry = EntryRow::new(id, "360", "360", "manual", core.now());
        entry.status = crate::videodb::STATUS_DOWNLOADING.into();
        core.video.insert_entry(&entry).unwrap();
        let initial_cache_lookup = core.best_complete_entry(id);
        assert!(initial_cache_lookup.is_none());
        let path = core.paths.video_dir.join(format!("{}.webm", entry.id));
        std::fs::write(&path, b"webm fixture").unwrap();
        core.video
            .set_file(
                &entry.id,
                path.to_str().unwrap(),
                "webm",
                Some(12),
                None,
                true,
            )
            .unwrap();
        core.video.complete_entry(&entry.id, 12, None).unwrap();

        let polled = core.watch_status_for_web(id);
        assert_eq!(polled["playback"]["ready"], false);
        assert_eq!(polled["playback"]["retryable"], true);
        assert_eq!(polled["playback"]["reason"], "preparation_required");
        assert!(polled["playback"].get("url_path").is_none());
        assert!(core.local_playback_status_for_web(&entry.id).is_none());
        let native = core.watch_status(id);
        assert_eq!(native["playback"]["ready"], true);
        assert!(native["playback"]["url_path"] == "/media/aaaaaaaaaaa.360");

        let opened = core
            .finish_web_watch_open(id, false, initial_cache_lookup)
            .unwrap();
        assert_eq!(opened["playback"]["local"], true);
        assert_eq!(opened["playback"]["kind"], "hls");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = core.watch_status_for_web(id);
            let playback = &status["playback"];
            assert_ne!(playback["state"], "error");
            if playback["ready"] == true {
                assert_eq!(playback["local"], true);
                assert_eq!(playback["job_id"], opened["playback"]["job_id"]);
                assert!(playback["url_path"]
                    .as_str()
                    .is_some_and(|url| url.ends_with("/index.m3u8")));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "compatibility playback was not ready"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn nothing_cached_and_no_job_reports_none_and_a_bad_id_is_refused() {
        let (_d, core) = test_core(None, None);
        assert_eq!(
            core.watch_status("aaaaaaaaaaa")["playback"]["state"],
            "none"
        );
        let core = std::sync::Arc::new(core);
        assert!(core.watch_open("nope", false).is_err());
    }
}
