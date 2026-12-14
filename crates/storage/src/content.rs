//! (b) The content cache: SQLite with zlib-compressed JSON and per-kind TTLs.
//!
//! Holds video metadata (with related videos), comments, search results,
//! thumbnails, transcripts, feed snapshots and watch progress. Video metadata
//! (including thumbnail URLs) and comments remain readable after their freshness
//! deadline. Search results and cached image bytes can expire; feed snapshots
//! are pruned by age/count.

use crate::bridge::{lookup_or_missing, page_interrupted};
use crate::migrations::{open_db, open_memory, CONTENT_MIGRATIONS};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use muninn_domain::error::{Error, Result};
use muninn_domain::model::Item;
use muninn_domain::settings::Settings;
use muninn_domain::util::{DAY_MS, HOUR_MS, MINUTE_MS};
use rusqlite::{blob::Blob, params, Connection, DatabaseName, OptionalExtension, Statement};
use serde::{
    de::{DeserializeSeed, IgnoredAny, SeqAccess, Visitor},
    Deserializer, Serialize,
};
use serde_json::Value;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::Mutex;

pub const KIND_META: &str = "meta";
pub const KIND_ITEM: &str = "item";
pub const KIND_COMMENTS: &str = "comments";
pub const KIND_SEARCH: &str = "search";
pub const KIND_TRANSCRIPT: &str = "transcript";
pub const KIND_THUMB: &str = "thumb";

/// How long a kind of content stays fresh. `None` = persistent.
pub fn ttl_ms(kind: &str, settings: &Settings) -> Option<i64> {
    match kind {
        KIND_META | KIND_ITEM | KIND_THUMB => Some(settings.metadata_ttl_days as i64 * DAY_MS),
        KIND_COMMENTS => Some(settings.comments_ttl_hours as i64 * HOUR_MS),
        KIND_SEARCH => Some(settings.search_ttl_hours as i64 * HOUR_MS),
        KIND_TRANSCRIPT => None,
        _ => Some(DAY_MS),
    }
}

const SNAPSHOT_MAX_AGE_MS: i64 = 30 * DAY_MS;
const SNAPSHOT_MAX_PER_KIND: i64 = 500;
// Bridge-only ceilings. Check the actual BLOB size without loading its payload.
const PAGE_SNAPSHOT_MAX_COMPRESSED: usize = 8 * 1024 * 1024;
// Incremental BLOB reads start within the original row. Bound the text before
// data too, so no chunk read has to seek past an arbitrarily large prefix.
const PAGE_SNAPSHOT_MAX_HEADER_BYTES: i64 = 64 * 1024;
const PAGE_ITEM_MAX_COMPRESSED: usize = 1024 * 1024;
const PAGE_ITEM_MAX_DECOMPRESSED: u64 = 4 * 1024 * 1024;
const PAGE_CHUNK: usize = 8 * 1024;

// octet_length can get a TEXT or BLOB length from its SQLite record type
// without loading the value. Store only the integer sizes and keep the
// lookup expression identical to the index definition.
macro_rules! snapshot_prefix_bytes {
    () => {
        "coalesce(octet_length(source_url), 0) + coalesce(octet_length(query), 0)"
    };
}

pub(crate) const BRIDGE_SNAPSHOT_INDEXES: &str = concat!(
    "CREATE INDEX IF NOT EXISTS bridge_feed_time ON feed_snapshots(captured_at DESC, id DESC, kind, count);
     CREATE INDEX IF NOT EXISTS bridge_feed_id ON feed_snapshots(id, kind, captured_at, count, octet_length(data), ",
    snapshot_prefix_bytes!(), ");",
);

const BRIDGE_SNAPSHOT_LIST: &str =
    "SELECT id, kind, captured_at, count FROM feed_snapshots INDEXED BY bridge_feed_time
     WHERE (?1 IS NULL OR kind = ?1) ORDER BY captured_at DESC, id DESC LIMIT ?2 OFFSET ?3";
// The existing kind/time index also covers id (the implicit rowid suffix).
const BRIDGE_LATEST_SNAPSHOT: &str =
    "SELECT id, captured_at FROM feed_snapshots INDEXED BY feed_kind_time
     WHERE kind = ?1 ORDER BY captured_at DESC, id DESC LIMIT 1";
const BRIDGE_SNAPSHOT_BY_ID: &str = concat!(
    "SELECT id, kind, captured_at, count, octet_length(data), ",
    snapshot_prefix_bytes!(),
    " FROM feed_snapshots INDEXED BY bridge_feed_id WHERE id = ?1",
);

pub struct ContentCache {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SnapshotMeta {
    pub id: i64,
    pub kind: String,
    pub captured_at: i64,
    pub count: i64,
    pub source_url: Option<String>,
    pub query: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub meta: SnapshotMeta,
    pub items: Vec<Item>,
}

/// Owned data so bridge pages can decode without holding the reader guard.
pub(crate) struct SnapshotBlob {
    meta: SnapshotMeta,
    data: Vec<u8>,
}

/// Owned captured metadata; bridge callers decode it after releasing the reader.
pub struct PageItemBlob {
    data: Vec<u8>,
    compressed: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Progress {
    pub video_id: String,
    pub position_seconds: f64,
    pub duration_seconds: Option<f64>,
    pub watch_height: Option<u32>,
    pub first_played_at: i64,
    pub updated_at: i64,
}

impl Progress {
    /// Display/resume fraction, which may be based on unverified playlist timing.
    pub fn fraction(&self) -> Option<f64> {
        progress_fraction(self.position_seconds, self.duration_seconds)
    }
}

fn progress_fraction(position: f64, duration: Option<f64>) -> Option<f64> {
    let duration = duration?;
    (duration > 0.0).then(|| (position / duration).clamp(0.0, 1.0))
}

fn compress(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    let _ = enc.write_all(data);
    enc.finish().unwrap_or_default()
}

fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    ZlibDecoder::new(data).read_to_end(&mut out)?;
    Ok(out)
}

impl ContentCache {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(ContentCache {
            conn: Mutex::new(open_db(path, CONTENT_MIGRATIONS)?),
        })
    }

    pub fn in_memory() -> Result<Self> {
        Ok(ContentCache {
            conn: Mutex::new(open_memory(CONTENT_MIGRATIONS)?),
        })
    }

    pub(crate) fn from_connection(conn: Connection) -> Self {
        Self {
            conn: Mutex::new(conn),
        }
    }

    pub(crate) fn connection_mut(&mut self) -> &mut Connection {
        self.conn.get_mut().unwrap_or_else(|e| e.into_inner())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // --- key/value content with TTL -------------------------------------------------

    pub fn put_json(
        &self,
        kind: &str,
        key: &str,
        value: &Value,
        ttl: Option<i64>,
        now: i64,
    ) -> Result<()> {
        let raw = serde_json::to_vec(value)?;
        let data = compress(&raw);
        self.put_blob(kind, key, &data, true, ttl, now, raw.len() as i64)
    }

    /// Atomically updates a durable JSON record without losing concurrent partial writes.
    /// A non-refreshing update preserves the existing record’s freshness deadline.
    pub fn update_json(
        &self,
        kind: &str,
        key: &str,
        ttl: Option<i64>,
        now: i64,
        refresh: bool,
        update: impl FnOnce(Option<Value>) -> Result<Value>,
    ) -> Result<Value> {
        let conn = self.lock();
        let tx =
            rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)?;
        let old: Option<(Vec<u8>, bool)> = tx
            .query_row(
                "SELECT data, compressed FROM content WHERE kind = ?1 AND key = ?2",
                params![kind, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let old = match old {
            Some((data, compressed)) => {
                let raw = if compressed { decompress(&data)? } else { data };
                Some(serde_json::from_slice(&raw)?)
            }
            None => None,
        };
        let value = update(old)?;
        let data = compress(&serde_json::to_vec(&value)?);
        let deadline = if refresh {
            ttl.map(|t| now + t)
        } else {
            Some(now)
        };
        tx.execute(
            "INSERT INTO content (kind, key, data, compressed, fetched_at, expires_at, size)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6)
             ON CONFLICT(kind, key) DO UPDATE SET data = excluded.data, compressed = 1,
               fetched_at = CASE WHEN ?7 THEN excluded.fetched_at ELSE content.fetched_at END,
               expires_at = CASE WHEN ?7 THEN excluded.expires_at ELSE content.expires_at END,
               size = excluded.size",
            params![kind, key, data, now, deadline, data.len() as i64, refresh],
        )?;
        tx.commit()?;
        Ok(value)
    }

    pub fn is_fresh(&self, kind: &str, key: &str, now: i64) -> bool {
        self.lock()
            .query_row(
                "SELECT 1 FROM content WHERE kind = ?1 AND key = ?2
                 AND (expires_at IS NULL OR expires_at > ?3)",
                params![kind, key, now],
                |_| Ok(()),
            )
            .is_ok()
    }

    pub fn put_raw(
        &self,
        kind: &str,
        key: &str,
        bytes: &[u8],
        ttl: Option<i64>,
        now: i64,
    ) -> Result<()> {
        self.put_blob(kind, key, bytes, false, ttl, now, bytes.len() as i64)
    }

    #[allow(clippy::too_many_arguments)]
    fn put_blob(
        &self,
        kind: &str,
        key: &str,
        data: &[u8],
        compressed: bool,
        ttl: Option<i64>,
        now: i64,
        _raw: i64,
    ) -> Result<()> {
        self.lock().execute(
            "INSERT INTO content (kind, key, data, compressed, fetched_at, expires_at, size)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(kind, key) DO UPDATE SET data = excluded.data, compressed = excluded.compressed,
               fetched_at = excluded.fetched_at, expires_at = excluded.expires_at, size = excluded.size",
            params![kind, key, data, compressed as i64, now, ttl.map(|t| now + t), data.len() as i64],
        )?;
        Ok(())
    }

    fn get_blob(&self, kind: &str, key: &str, now: i64) -> Result<Option<(Vec<u8>, bool, i64)>> {
        Ok(self
            .lock()
            .query_row(
                "SELECT data, compressed, fetched_at FROM content
                 WHERE kind = ?1 AND key = ?2
                   AND (kind IN (?4, ?5) OR expires_at IS NULL OR expires_at > ?3)",
                params![kind, key, now, KIND_META, KIND_COMMENTS],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?)
    }

    pub(crate) fn page_item_blob(
        &self,
        key: &str,
        now: i64,
        remaining: usize,
        check_budget: impl Fn() -> Result<()>,
    ) -> Result<Option<PageItemBlob>> {
        check_budget()?;
        let conn = self.lock();
        // Keep the lookup and incremental open on the same WAL snapshot,
        // even if the desktop updates or deletes this row in between.
        let tx = conn.unchecked_transaction()?;
        let id = tx
            .query_row(
                "SELECT rowid FROM content WHERE kind = ?1 AND key = ?2",
                params![KIND_ITEM, key],
                |r| r.get(0),
            )
            .optional()?;
        let Some(id) = id else {
            return Ok(None);
        };
        // The expiry and compression fields follow the BLOB in the row.
        // Bound its size before SQLite needs to seek to these fields.
        check_budget()?;
        let blob = tx.blob_open(DatabaseName::Main, "content", "data", id, true)?;
        if blob.len() > PAGE_ITEM_MAX_COMPRESSED.min(remaining) {
            // Preserve expiry semantics without seeking past an oversized BLOB.
            let expired: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM content INDEXED BY content_expiry WHERE expires_at <= ?1 AND rowid = ?2)",
                params![now, id], |r| r.get(0),
            )?;
            return if expired {
                Ok(None)
            } else {
                Err(page_interrupted())
            };
        }
        let compressed = tx.query_row(
            "SELECT compressed != 0 FROM content WHERE rowid = ?1 AND (expires_at IS NULL OR expires_at > ?2)",
            params![id, now], |r| r.get(0),
        ).optional()?;
        let Some(compressed) = compressed else {
            return Ok(None);
        };
        let data = read_page_blob(&blob, &check_budget)?;
        Ok(Some(PageItemBlob { data, compressed }))
    }

    /// Fresh JSON only: an expired row reads as absent.
    pub fn get_json(&self, kind: &str, key: &str, now: i64) -> Result<Option<Value>> {
        match self.get_blob(kind, key, now)? {
            None => Ok(None),
            Some((data, compressed, _)) => {
                let raw = if compressed { decompress(&data)? } else { data };
                Ok(Some(serde_json::from_slice(&raw)?))
            }
        }
    }

    pub fn get_raw(&self, kind: &str, key: &str, now: i64) -> Result<Option<Vec<u8>>> {
        Ok(self.get_blob(kind, key, now)?.map(|(d, c, _)| {
            if c {
                decompress(&d).unwrap_or_default()
            } else {
                d
            }
        }))
    }

    pub fn has(&self, kind: &str, key: &str, now: i64) -> bool {
        self.get_blob(kind, key, now).ok().flatten().is_some()
    }

    /// Deletes expired cache rows and old feed snapshots, not saved video metadata. Returns the rows removed.
    pub fn purge_expired(&self, now: i64) -> Result<usize> {
        let conn = self.lock();
        let mut removed = conn.execute(
            "DELETE FROM content WHERE expires_at IS NOT NULL AND expires_at <= ?1
             AND kind NOT IN (?2, ?3)",
            params![now, KIND_META, KIND_COMMENTS],
        )?;
        removed += conn.execute(
            "DELETE FROM feed_snapshots WHERE captured_at < ?1",
            [now - SNAPSHOT_MAX_AGE_MS],
        )?;
        Ok(removed)
    }

    pub fn stored_bytes(&self) -> i64 {
        self.lock()
            .query_row("SELECT COALESCE(SUM(size), 0) FROM content", [], |r| {
                r.get(0)
            })
            .unwrap_or(0)
    }

    // --- feed snapshots --------------------------------------------------------------

    /// Every snapshot is kept (up to the age/count limits); nothing overwrites an old one.
    pub fn add_snapshot(
        &self,
        kind: &str,
        source_url: Option<&str>,
        query: Option<&str>,
        captured_at: i64,
        items: &[Item],
    ) -> Result<i64> {
        let data = compress(&serde_json::to_vec(items)?);
        let conn = self.lock();
        conn.execute(
            "INSERT INTO feed_snapshots (kind, source_url, query, captured_at, count, data) VALUES (?1,?2,?3,?4,?5,?6)",
            params![kind, source_url, query, captured_at, items.len() as i64, data],
        )?;
        let id = conn.last_insert_rowid();
        conn.execute(
            "DELETE FROM feed_snapshots WHERE kind = ?1 AND id NOT IN
             (SELECT id FROM feed_snapshots WHERE kind = ?1 ORDER BY captured_at DESC, id DESC LIMIT ?2)",
            params![kind, SNAPSHOT_MAX_PER_KIND],
        )?;
        Ok(id)
    }

    pub fn list_snapshots(&self, kind: Option<&str>, limit: i64) -> Result<Vec<SnapshotMeta>> {
        self.list_snapshots_page(kind, limit, 0)
    }

    pub fn list_snapshots_page(
        &self,
        kind: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<SnapshotMeta>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, kind, captured_at, count, source_url, query FROM feed_snapshots
             WHERE (?1 IS NULL OR kind = ?1) ORDER BY captured_at DESC, id DESC LIMIT ?2 OFFSET ?3",
        )?;
        let rows = stmt.query_map(params![kind, limit, offset], snapshot_meta)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn bridge_snapshots_page(
        &self,
        kind: Option<&str>,
        limit: i64,
        offset: i64,
        check_budget: impl Fn() -> Result<()>,
    ) -> Result<Vec<SnapshotMeta>> {
        check_budget()?;
        let conn = self.lock();
        let mut stmt = prepare_bridge_snapshot(&conn, BRIDGE_SNAPSHOT_LIST, "bridge_feed_time")?;
        let rows = stmt.query_map(params![kind, limit, offset], bridge_snapshot_meta)?;
        let mut page = Vec::new();
        for row in rows {
            check_budget()?;
            page.push(row?);
        }
        Ok(page)
    }

    pub fn get_snapshot(&self, id: i64) -> Result<Option<Snapshot>> {
        self.read_snapshot("WHERE id = ?1", params![id])
    }

    pub fn latest_snapshot(&self, kind: &str) -> Result<Option<Snapshot>> {
        self.read_snapshot(
            "WHERE kind = ?1 ORDER BY captured_at DESC, id DESC LIMIT 1",
            params![kind],
        )
    }

    fn read_snapshot(&self, clause: &str, args: impl rusqlite::Params) -> Result<Option<Snapshot>> {
        let conn = self.lock();
        let sql = format!("SELECT id, kind, captured_at, count, source_url, query, data FROM feed_snapshots {clause}");
        let row = conn
            .query_row(&sql, args, |r| {
                Ok((snapshot_meta(r)?, r.get::<_, Vec<u8>>(6)?))
            })
            .optional()?;
        match row {
            None => Ok(None),
            Some((meta, data)) => {
                let items: Vec<Item> = serde_json::from_slice(&decompress(&data)?)?;
                Ok(Some(Snapshot { meta, items }))
            }
        }
    }

    pub(crate) fn snapshot_blob(
        &self,
        id: i64,
        check_budget: impl Fn() -> Result<()>,
    ) -> Result<Option<SnapshotBlob>> {
        check_budget()?;
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        Self::read_snapshot_blob(&tx, id, check_budget)
    }

    pub(crate) fn latest_snapshot_blob(
        &self,
        kind: &str,
        check_budget: impl Fn() -> Result<()>,
    ) -> Result<Option<SnapshotBlob>> {
        check_budget()?;
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        let id = tx
            .query_row(BRIDGE_LATEST_SNAPSHOT, [kind], |r| r.get(0))
            .optional()?;
        match id {
            Some(id) => Self::read_snapshot_blob(&tx, id, check_budget),
            None => Ok(None),
        }
    }

    fn read_snapshot_blob(
        conn: &Connection,
        id: i64,
        check_budget: impl Fn() -> Result<()>,
    ) -> Result<Option<SnapshotBlob>> {
        check_budget()?;
        // The caller pins a WAL version across the indexed size check and
        // the BLOB open. Only the chosen snapshot's payload touches its row.
        let mut stmt = prepare_bridge_snapshot(conn, BRIDGE_SNAPSHOT_BY_ID, "bridge_feed_id")?;
        let row = stmt
            .query_row([id], |r| {
                Ok((
                    bridge_snapshot_meta(r)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .optional()?;
        let Some((meta, size, header_bytes)) = row else {
            return Ok(None);
        };
        if size > PAGE_SNAPSHOT_MAX_COMPRESSED as i64
            || header_bytes > PAGE_SNAPSHOT_MAX_HEADER_BYTES
        {
            return Err(page_interrupted());
        }
        check_budget()?;
        let blob = conn.blob_open(DatabaseName::Main, "feed_snapshots", "data", id, true)?;
        if blob.len() > PAGE_SNAPSHOT_MAX_COMPRESSED {
            return Err(page_interrupted());
        }
        let data = read_page_blob(&blob, &check_budget)?;
        Ok(Some(SnapshotBlob { meta, data }))
    }

    /// The feed wants a refresh when its newest snapshot is older than the interval.
    pub fn feed_is_stale(&self, kind: &str, now: i64, refresh_minutes: u32) -> bool {
        match self
            .list_snapshots(Some(kind), 1)
            .ok()
            .and_then(|v| v.into_iter().next())
        {
            None => true,
            Some(latest) => now - latest.captured_at >= refresh_minutes as i64 * MINUTE_MS,
        }
    }

    pub fn bridge_feed_is_stale(&self, kind: &str, now: i64, refresh_minutes: u32) -> Result<bool> {
        let latest = self
            .lock()
            .query_row(BRIDGE_LATEST_SNAPSHOT, [kind], |r| r.get::<_, i64>(1))
            .optional()
            .map_err(Into::into);
        Ok(lookup_or_missing(latest, true)?
            .map_or(true, |at| now - at >= refresh_minutes as i64 * MINUTE_MS))
    }

    // --- watch progress --------------------------------------------------------------

    /// Records playback position. Returns true when this is the first time the
    /// video has been played (the "first play" encounter).
    pub fn record_progress(
        &self,
        video_id: &str,
        position: f64,
        duration: Option<f64>,
        height: Option<u32>,
        now: i64,
    ) -> Result<bool> {
        self.store_progress(
            "INSERT INTO progress (video_id, position_seconds, duration_seconds, watch_height, first_played_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(video_id) DO UPDATE SET position_seconds = excluded.position_seconds,
               duration_seconds = COALESCE(excluded.duration_seconds, duration_seconds),
               resume_position_seconds = NULL,
               resume_duration_seconds = CASE WHEN excluded.duration_seconds IS NULL THEN resume_duration_seconds END,
               watch_height = COALESCE(excluded.watch_height, watch_height),
               updated_at = excluded.updated_at",
            video_id, position, duration, height, now,
        )
    }

    /// Records a resume point without changing the position or duration used for eviction.
    /// Returns true on first play, like `record_progress`.
    pub fn record_resume_progress(
        &self,
        video_id: &str,
        position: f64,
        duration: Option<f64>,
        height: Option<u32>,
        now: i64,
    ) -> Result<bool> {
        self.store_progress(
            "INSERT INTO progress (video_id, position_seconds, resume_position_seconds, resume_duration_seconds,
                                   watch_height, first_played_at, updated_at)
             VALUES (?1, 0, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(video_id) DO UPDATE SET resume_position_seconds = excluded.resume_position_seconds,
               resume_duration_seconds = COALESCE(excluded.resume_duration_seconds, resume_duration_seconds),
               watch_height = COALESCE(excluded.watch_height, watch_height),
               updated_at = excluded.updated_at",
            video_id, position, duration, height, now,
        )
    }

    fn store_progress(
        &self,
        sql: &str,
        video_id: &str,
        position: f64,
        duration: Option<f64>,
        height: Option<u32>,
        now: i64,
    ) -> Result<bool> {
        let conn = self.lock();
        let existing: Option<i64> = conn
            .query_row(
                "SELECT first_played_at FROM progress WHERE video_id = ?1",
                [video_id],
                |r| r.get(0),
            )
            .optional()?;
        conn.execute(
            sql,
            params![video_id, position.max(0.0), duration, height, now],
        )?;
        Ok(existing.is_none())
    }

    pub fn has_progress(&self, video_id: &str) -> Result<bool> {
        Ok(self.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM progress WHERE video_id = ?1)",
            [video_id],
            |r| r.get(0),
        )?)
    }

    /// `None` means never played. Without trusted duration, keep the same
    /// partial-watch fallback as playback with an unknown duration.
    pub fn eviction_watch_fraction(&self, video_id: &str) -> Result<Option<f64>> {
        Ok(self
            .lock()
            .query_row(
                "SELECT position_seconds, duration_seconds FROM progress WHERE video_id = ?1",
                [video_id],
                |r| Ok(progress_fraction(r.get(0)?, r.get(1)?).unwrap_or(0.5)),
            )
            .optional()?)
    }

    pub fn get_progress(&self, video_id: &str) -> Result<Option<Progress>> {
        Ok(self
            .lock()
            .query_row(
                "SELECT video_id, COALESCE(resume_position_seconds, position_seconds),
                        COALESCE(resume_duration_seconds, duration_seconds), watch_height, first_played_at, updated_at
                 FROM progress WHERE video_id = ?1",
                [video_id],
                |r| {
                    Ok(Progress {
                        video_id: r.get(0)?,
                        position_seconds: r.get(1)?,
                        duration_seconds: r.get(2)?,
                        watch_height: r.get::<_, Option<i64>>(3)?.map(|h| h as u32),
                        first_played_at: r.get(4)?,
                        updated_at: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    // --- seen videos (new-upload detection) -------------------------------------------

    /// Marks ids as seen; returns those that were not seen before, in input order.
    pub fn mark_seen(&self, ids: &[String], now: i64) -> Result<Vec<String>> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let mut fresh = Vec::new();
        for id in ids {
            let n = tx.execute(
                "INSERT OR IGNORE INTO seen_videos (video_id, first_seen_at) VALUES (?1, ?2)",
                params![id, now],
            )?;
            if n == 1 {
                fresh.push(id.clone());
            }
        }
        tx.commit()?;
        Ok(fresh)
    }
}

fn read_page_blob(blob: &Blob<'_>, check_budget: &impl Fn() -> Result<()>) -> Result<Vec<u8>> {
    let len = blob.len();
    let mut data = Vec::with_capacity(len);
    let mut chunk = [0; PAGE_CHUNK];
    while data.len() < len {
        check_budget()?;
        let count = (len - data.len()).min(chunk.len());
        blob.read_at_exact(&mut chunk[..count], data.len())?;
        data.extend_from_slice(&chunk[..count]);
    }
    check_budget()?;
    Ok(data)
}

impl PageItemBlob {
    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    pub(crate) fn decode(self, check_budget: impl Fn() -> Result<()>) -> Result<Value> {
        let input = BudgetedChunks {
            inner: self.data.as_slice(),
            check_budget: &check_budget,
        };
        if self.compressed {
            let output = BudgetedChunks {
                inner: ZlibDecoder::new(input),
                check_budget: &check_budget,
            };
            decode_page_json(output, &check_budget)
        } else {
            decode_page_json(input, &check_budget)
        }
    }
}

fn decode_page_json(reader: impl Read, check_budget: &impl Fn() -> Result<()>) -> Result<Value> {
    let mut reader = reader.take(PAGE_ITEM_MAX_DECOMPRESSED + 1);
    let result = serde_json::from_reader(BufReader::new(&mut reader));
    // Recover the typed retryable error if a read stopped on deadline, or
    // if the decompressed bytes hit the ceiling (rather than a JSON EOF).
    check_budget()?;
    if reader.limit() == 0 {
        return Err(page_interrupted());
    }
    Ok(result?)
}

impl SnapshotBlob {
    pub(crate) fn decode_page(
        self,
        limit: usize,
        offset: usize,
        check_budget: impl Fn() -> Result<()>,
    ) -> Result<Snapshot> {
        const MAX_DECOMPRESSED: u64 = 80 * 1024 * 1024;
        // Check both sides of the inflater: consuming compressed input need
        // not produce output, and a single JSON item can span many chunks.
        let input = BudgetedChunks {
            inner: self.data.as_slice(),
            check_budget: &check_budget,
        };
        let output = BudgetedChunks {
            inner: ZlibDecoder::new(input),
            check_budget: &check_budget,
        };
        let mut reader = output.take(MAX_DECOMPRESSED + 1);
        let mut window = SnapshotWindow {
            offset,
            limit,
            items: Vec::new(),
            complete: false,
        };
        let parsed = {
            let mut de = serde_json::Deserializer::from_reader(BufReader::new(&mut reader));
            let result = (&mut window).deserialize(&mut de);
            if window.complete {
                Ok(())
            } else {
                result.and_then(|()| de.end())
            }
        };
        // If a chunk read aborted, restore the typed SQLite interruption
        // instead of returning the serde/IO wrapper as a permanent failure.
        check_budget()?;
        if reader.limit() == 0 {
            return Err(Error::other("feed snapshot too large"));
        }
        parsed?;
        Ok(Snapshot {
            meta: self.meta,
            items: window.items,
        })
    }
}

struct BudgetedChunks<'a, R, F> {
    inner: R,
    check_budget: &'a F,
}

impl<R: Read, F: Fn() -> Result<()>> Read for BudgetedChunks<'_, R, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Do not return ErrorKind::Interrupted: readers may retry it.
        (self.check_budget)().map_err(|_| io::Error::other("bridge page deadline expired"))?;
        let len = buf.len().min(PAGE_CHUNK);
        self.inner.read(&mut buf[..len])
    }
}

struct SnapshotWindow {
    offset: usize,
    limit: usize,
    items: Vec<Item>,
    complete: bool,
}

impl<'de> DeserializeSeed<'de> for &mut SnapshotWindow {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for &mut SnapshotWindow {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a feed item array")
    }

    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        for _ in 0..self.offset {
            if seq.next_element::<IgnoredAny>()?.is_none() {
                return Ok(());
            }
        }
        while self.items.len() < self.limit {
            let Some(item) = seq.next_element()? else {
                return Ok(());
            };
            self.items.push(item);
        }
        // serde_json expects a closing bracket after a successful visitor.
        // Signal intentional early termination separately from parse errors;
        // the page is full and does not need the rest of the array.
        self.complete = true;
        Err(serde::de::Error::custom("feed snapshot window complete"))
    }
}

fn snapshot_meta(r: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotMeta> {
    Ok(SnapshotMeta {
        id: r.get(0)?,
        kind: r.get(1)?,
        captured_at: r.get(2)?,
        count: r.get(3)?,
        source_url: r.get(4)?,
        query: r.get(5)?,
    })
}

fn prepare_bridge_snapshot<'a>(
    conn: &'a Connection,
    sql: &str,
    index: &str,
) -> Result<Statement<'a>> {
    match conn.prepare(sql) {
        Ok(stmt) => Ok(stmt),
        Err(err) => {
            // Bridge init can leave this index uninstalled (e.g. a busy
            // writer). Return a retryable failure, never a table fallback.
            let installed: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = ?1)",
                [index],
                |r| r.get(0),
            )?;
            if installed {
                Err(err.into())
            } else {
                Err(page_interrupted())
            }
        }
    }
}

fn bridge_snapshot_meta(r: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotMeta> {
    // The PWA already has a kind-based title and capture time as a fallback.
    Ok(SnapshotMeta {
        id: r.get(0)?,
        kind: r.get(1)?,
        captured_at: r.get(2)?,
        count: r.get(3)?,
        source_url: None,
        query: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bridge::{is_retryable, BridgeReads},
        videodb::{EntryRow, VideoDb},
    };
    use serde_json::json;

    fn item(id: &str) -> Item {
        Item {
            video_id: id.into(),
            title: format!("title {id}"),
            ..Item::default()
        }
    }

    #[test]
    fn ttl_table_matches_the_design() {
        let s = Settings::default();
        assert_eq!(ttl_ms(KIND_COMMENTS, &s), Some(24 * HOUR_MS));
        assert_eq!(ttl_ms(KIND_SEARCH, &s), Some(2 * HOUR_MS));
        assert_eq!(ttl_ms(KIND_META, &s), Some(21 * DAY_MS));
        assert_eq!(ttl_ms(KIND_THUMB, &s), Some(21 * DAY_MS));
        assert_eq!(ttl_ms(KIND_TRANSCRIPT, &s), None);
    }

    #[test]
    fn entries_expire_at_their_ttl() {
        let c = ContentCache::in_memory().unwrap();
        let t0 = 1_000_000;
        c.put_json(
            KIND_COMMENTS,
            "vid",
            &json!({"a": [1, 2, 3]}),
            Some(24 * HOUR_MS),
            t0,
        )
        .unwrap();
        c.put_json(KIND_SEARCH, "q", &json!({"r": 1}), Some(2 * HOUR_MS), t0)
            .unwrap();
        c.put_json(KIND_TRANSCRIPT, "vid", &json!({"t": "hello"}), None, t0)
            .unwrap();
        // Fresh just before expiry.
        assert!(c
            .get_json(KIND_SEARCH, "q", t0 + 2 * HOUR_MS - 1)
            .unwrap()
            .is_some());
        // Gone at expiry, while comments still live.
        assert!(c
            .get_json(KIND_SEARCH, "q", t0 + 2 * HOUR_MS)
            .unwrap()
            .is_none());
        assert!(c
            .get_json(KIND_COMMENTS, "vid", t0 + 2 * HOUR_MS)
            .unwrap()
            .is_some());
        assert!(c
            .get_json(KIND_COMMENTS, "vid", t0 + 24 * HOUR_MS)
            .unwrap()
            .is_some());
        // Transcripts never expire.
        assert!(c
            .get_json(KIND_TRANSCRIPT, "vid", t0 + 3650 * DAY_MS)
            .unwrap()
            .is_some());
        assert!(!c.is_fresh(KIND_COMMENTS, "vid", t0 + 24 * HOUR_MS));
        // Purge removes exactly the expired rows.
        let removed = c.purge_expired(t0 + 25 * HOUR_MS).unwrap();
        assert_eq!(removed, 1);
        assert!(c
            .get_json(KIND_TRANSCRIPT, "vid", t0 + 25 * HOUR_MS)
            .unwrap()
            .is_some());
    }

    #[test]
    fn json_is_compressed_and_roundtrips() {
        let c = ContentCache::in_memory().unwrap();
        let big = json!({"text": "abc".repeat(20_000)});
        c.put_json(KIND_META, "v", &big, Some(DAY_MS), 0).unwrap();
        assert!(
            c.stored_bytes() < 5_000,
            "60 kB of repetitive JSON should compress to a few kB"
        );
        assert_eq!(c.get_json(KIND_META, "v", 1).unwrap().unwrap(), big);
    }

    #[test]
    fn raw_blobs_such_as_thumbnails() {
        let c = ContentCache::in_memory().unwrap();
        c.put_raw(KIND_THUMB, "v", &[0xff, 0xd8, 0xff], Some(DAY_MS), 0)
            .unwrap();
        assert_eq!(
            c.get_raw(KIND_THUMB, "v", 1).unwrap().unwrap(),
            vec![0xff, 0xd8, 0xff]
        );
        assert!(c.has(KIND_THUMB, "v", 1));
        assert!(!c.has(KIND_THUMB, "v", DAY_MS + 1));
    }

    #[test]
    fn every_feed_snapshot_is_kept_and_staleness_follows_the_interval() {
        let c = ContentCache::in_memory().unwrap();
        assert!(c.feed_is_stale("home", 0, 45));
        let t0 = 10 * DAY_MS;
        let a = c
            .add_snapshot(
                "home",
                Some("https://www.youtube.com/"),
                None,
                t0,
                &[item("aaaaaaaaaaa")],
            )
            .unwrap();
        let b = c
            .add_snapshot(
                "home",
                None,
                None,
                t0 + 10 * MINUTE_MS,
                &[item("bbbbbbbbbbb"), item("ccccccccccc")],
            )
            .unwrap();
        assert_ne!(a, b);
        let list = c.list_snapshots(Some("home"), 10).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, b, "newest first");
        assert_eq!(
            c.get_snapshot(a).unwrap().unwrap().items[0].video_id,
            "aaaaaaaaaaa"
        );
        assert_eq!(c.latest_snapshot("home").unwrap().unwrap().items.len(), 2);
        assert!(!c.feed_is_stale("home", t0 + 10 * MINUTE_MS + 44 * MINUTE_MS, 45));
        assert!(c.feed_is_stale("home", t0 + 10 * MINUTE_MS + 45 * MINUTE_MS, 45));
        // Other kinds are independent; old snapshots age out.
        assert!(c.feed_is_stale("subscriptions", t0, 45));
        c.purge_expired(t0 + 40 * DAY_MS).unwrap();
        assert!(c.list_snapshots(None, 10).unwrap().is_empty());
    }

    #[test]
    fn bridge_snapshot_headers_bound_text_without_changing_local_reads() {
        let c = ContentCache::in_memory().unwrap();
        c.lock().execute_batch(BRIDGE_SNAPSHOT_INDEXES).unwrap();
        let prefix = "🦀".repeat(256);
        let query = format!("{prefix}{}", "long query ".repeat(100_000));
        let source = format!("https://example.test/{}", "x".repeat(1024 * 1024));
        let at = 100 * MINUTE_MS;
        let older = c.add_snapshot("search", None, None, at - 2, &[]).unwrap();
        let empty = c
            .add_snapshot("search", None, Some(""), at - 1, &[])
            .unwrap();
        let items = [item("aaaaaaaaaaa")];
        let id = c
            .add_snapshot("search", Some(&source), Some(&query), at, &items)
            .unwrap();
        let headers = c
            .bridge_snapshots_page(Some("search"), 3, 0, || Ok(()))
            .unwrap();
        assert_eq!(headers.len(), 3);
        assert_eq!(
            (headers[0].id, headers[0].captured_at, headers[0].count),
            (id, at, 1)
        );
        assert_eq!(headers[0].kind, "search");
        assert!(headers[0].query.is_none());
        assert!(headers[0].source_url.is_none());
        assert_eq!(headers[1].id, empty);
        assert!(headers[1].query.is_none());
        assert_eq!(headers[2].id, older);
        assert!(headers[2].query.is_none());

        for result in [
            c.snapshot_blob(id, || Ok(())),
            c.latest_snapshot_blob("search", || Ok(())),
        ] {
            assert!(matches!(result, Err(ref err) if is_retryable(err)));
        }
        let local = c.get_snapshot(id).unwrap().unwrap().meta;
        assert_eq!(local.source_url.as_deref(), Some(source.as_str()));
        assert_eq!(local.query.as_deref(), Some(query.as_str()));
        assert_eq!(c.list_snapshots(Some("search"), 1).unwrap(), vec![local]);

        // Bounded text can still span overflow pages, but decoding uses only
        // the selected row's compressed data, not either text field.
        let short_query = &query[..prefix.len() + 8 * 1024];
        let short_id = c
            .add_snapshot(
                "search",
                Some(&source[..8 * 1024]),
                Some(short_query),
                at,
                &items,
            )
            .unwrap();
        let header = c
            .bridge_snapshots_page(Some("search"), 1, 0, || Ok(()))
            .unwrap()
            .remove(0);
        assert_eq!(header.id, short_id);
        assert!(header.query.is_none() && header.source_url.is_none());
        for blob in [
            c.snapshot_blob(short_id, || Ok(())),
            c.latest_snapshot_blob("search", || Ok(())),
        ] {
            let page = blob.unwrap().unwrap().decode_page(1, 0, || Ok(())).unwrap();
            assert_eq!(page.meta, header);
            assert_eq!(page.items.as_slice(), items.as_slice());
        }
        assert!(!c
            .bridge_feed_is_stale("search", at + MINUTE_MS - 1, 1)
            .unwrap());
        assert!(c.bridge_feed_is_stale("search", at + MINUTE_MS, 1).unwrap());
        assert!(c.bridge_feed_is_stale("home", at, 1).unwrap());
    }

    #[test]
    fn bridge_snapshot_overflow_headers_do_not_block_the_reader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("content.sqlite");
        let c = ContentCache::open(&path).unwrap();
        let video = VideoDb::open(&dir.path().join("video.sqlite")).unwrap();
        let entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", 1);
        video.insert_entry(&entry).unwrap();
        let large = "x".repeat(8 * 1024 * 1024);
        let home = c.add_snapshot("home", None, None, 1, &[]).unwrap();
        let older = c.add_snapshot("search", None, None, 2, &[]).unwrap();
        let huge = c
            .add_snapshot("search", Some(&large), Some(&large), 2, &[])
            .unwrap();
        let bridge = BridgeReads::open(dir.path()).unwrap();

        // Assert the real statements never load table rows under the shared
        // reader lock. Timing an overflow walk would depend on the page cache.
        let conn = c.lock();
        let assert_covering = |sql: &str, args: &[&dyn rusqlite::ToSql], index: &str| {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let plan = stmt
                .query_map(args, |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(plan.len(), 1, "{plan:?}");
            assert!(
                plan[0].contains(&format!("COVERING INDEX {index}")),
                "{plan:?}"
            );
        };
        assert_covering(
            BRIDGE_SNAPSHOT_LIST,
            params![None::<&str>, 10, 0],
            "bridge_feed_time",
        );
        assert_covering(
            BRIDGE_SNAPSHOT_LIST,
            params!["search", 10, 0],
            "bridge_feed_time",
        );
        assert_covering(BRIDGE_LATEST_SNAPSHOT, params!["search"], "feed_kind_time");
        // SQLite does not label expression indexes as covering in all
        // versions. Check that the size lookup has no table Column opcode.
        let table_root: i64 = conn
            .query_row(
                "SELECT rootpage FROM sqlite_schema WHERE name = 'feed_snapshots'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut stmt = conn
            .prepare(&format!("EXPLAIN {BRIDGE_SNAPSHOT_BY_ID}"))
            .unwrap();
        let ops = stmt
            .query_map([huge], |r| {
                Ok((
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        for (_, cursor, _) in ops
            .iter()
            .filter(|(op, _, root)| op == "OpenRead" && *root == table_root)
        {
            assert!(
                !ops.iter()
                    .any(|(op, p1, _)| p1 == cursor && (op == "Column" || op == "SeekRowid")),
                "{ops:?}"
            );
        }
        drop(stmt);
        drop(conn);

        bridge
            .read(|db| {
                for (kind, expected) in [
                    (None, vec![huge, older, home]),
                    (Some("search"), vec![huge, older]),
                ] {
                    let rows = db
                        .content
                        .bridge_snapshots_page(kind, 10, 0, || db.check_budget())?;
                    assert_eq!(
                        rows.into_iter().map(|row| row.id).collect::<Vec<_>>(),
                        expected
                    );
                }
                assert!(!db.content.bridge_feed_is_stale("search", 2, 1)?);
                Ok(())
            })
            .unwrap();
        for latest in [false, true] {
            let page = bridge.page();
            let result = if latest {
                page.latest_snapshot_page("search", 1, 0)
            } else {
                page.snapshot_page(huge, 1, 0)
            };
            assert!(matches!(result, Err(ref err) if is_retryable(err)));
            // Reject the oversized prefix, not merely an expired deadline.
            page.check_budget().unwrap();
        }
        assert_eq!(
            bridge.read(|db| db.video.jobs_page(1, 0)).unwrap(),
            vec![entry]
        );
        assert_eq!(
            bridge
                .page()
                .snapshot_page(home, 1, 0)
                .unwrap()
                .unwrap()
                .meta
                .id,
            home
        );
    }

    #[test]
    fn progress_first_play_and_resume() {
        let c = ContentCache::in_memory().unwrap();
        assert!(c
            .record_progress("dQw4w9WgXcQ", 3.0, Some(200.0), Some(360), 1)
            .unwrap());
        assert!(!c
            .record_progress("dQw4w9WgXcQ", 50.0, None, None, 2)
            .unwrap());
        let p = c.get_progress("dQw4w9WgXcQ").unwrap().unwrap();
        assert_eq!(p.position_seconds, 50.0);
        assert_eq!(
            p.duration_seconds,
            Some(200.0),
            "duration kept when a later update omits it"
        );
        assert_eq!(p.watch_height, Some(360));
        assert!((p.fraction().unwrap() - 0.25).abs() < 1e-9);
        assert!(c.get_progress("zzzzzzzzzzz").unwrap().is_none());
    }

    #[test]
    fn resume_progress_leaves_eviction_fraction_unchanged() {
        let c = ContentCache::in_memory().unwrap();
        let id = "dQw4w9WgXcQ";
        assert_eq!(c.eviction_watch_fraction(id).unwrap(), None);
        assert!(c
            .record_resume_progress(id, 99.0, Some(100.0), Some(360), 1)
            .unwrap());
        assert_eq!(c.get_progress(id).unwrap().unwrap().fraction(), Some(0.99));
        assert_eq!(c.eviction_watch_fraction(id).unwrap(), Some(0.5));

        // Unverified duration must not become the denominator for a legacy
        // report that does not supply its own duration.
        assert!(!c.record_progress(id, 98.0, None, None, 2).unwrap());
        let progress = c.get_progress(id).unwrap().unwrap();
        assert_eq!(progress.position_seconds, 98.0);
        assert_eq!(progress.duration_seconds, Some(100.0));
        assert_eq!(c.eviction_watch_fraction(id).unwrap(), Some(0.5));

        assert!(!c.record_progress(id, 20.0, Some(50.0), None, 3).unwrap());
        assert!(!c
            .record_resume_progress(id, 49.0, Some(49.0), None, 4)
            .unwrap());
        assert_eq!(c.get_progress(id).unwrap().unwrap().fraction(), Some(1.0));
        assert_eq!(c.eviction_watch_fraction(id).unwrap(), Some(0.4));

        assert!(!c.record_progress(id, 49.0, Some(50.0), None, 5).unwrap());
        let progress = c.get_progress(id).unwrap().unwrap();
        assert_eq!(progress.fraction(), Some(0.98));
        assert_eq!(progress.first_played_at, 1);
        assert_eq!(progress.watch_height, Some(360));
        assert_eq!(c.eviction_watch_fraction(id).unwrap(), Some(0.98));
    }

    #[test]
    fn seen_videos_report_only_new_ones() {
        let c = ContentCache::in_memory().unwrap();
        let ids: Vec<String> = vec!["a".into(), "b".into(), "a".into()];
        assert_eq!(c.mark_seen(&ids, 1).unwrap(), vec!["a", "b"]);
        assert_eq!(
            c.mark_seen(&["b".to_string(), "c".to_string()], 2).unwrap(),
            vec!["c"]
        );
    }
}
