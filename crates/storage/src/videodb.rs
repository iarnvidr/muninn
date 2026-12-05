//! (a) The video cache index: which entries exist, where their bytes are, and
//! their state. Also holds rules and settings.
//! The bytes themselves live as files under `cache/` and `library/`.

use crate::migrations::{open_db, open_memory, VIDEO_MIGRATIONS};
use muninn_domain::error::{Error, Result};
use muninn_domain::settings::Settings;
use muninn_policy::rules::{seed_rules, Rule};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq)]
pub struct EntryRow {
    pub id: String,
    pub video_id: String,
    pub variant: String,
    pub requested_quality: String,
    pub actual_height: Option<u32>,
    pub status: String,
    pub error: Option<String>,
    pub protected: bool,
    pub origin: String,
    pub size_bytes: u64,
    pub expected_bytes: Option<u64>,
    pub progress: f64,
    pub speed_bps: Option<u64>,
    pub file_path: Option<String>,
    pub ext: Option<String>,
    pub progressive: bool,
    pub created_at: i64,
    pub last_access_at: i64,
    pub started_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub retention_days: Option<u32>,
    pub rule: Option<String>,
    pub title: Option<String>,
    pub channel: Option<String>,
    pub duration_seconds: Option<u32>,
}

/// Only the fields used to select bridge entries for a state-filtered page.
pub struct EntryCandidate {
    pub id: String,
    pub last_access_at: i64,
    pub video_id: String,
    pub status: String,
    pub protected: bool,
    pub origin: String,
}

pub const STATUS_QUEUED: &str = "queued";
pub const STATUS_DOWNLOADING: &str = "downloading";
pub const STATUS_COMPLETE: &str = "complete";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_CANCELED: &str = "canceled";

impl EntryRow {
    pub fn new(video_id: &str, variant: &str, requested: &str, origin: &str, now: i64) -> EntryRow {
        EntryRow {
            id: entry_id(video_id, variant),
            video_id: video_id.into(),
            variant: variant.into(),
            requested_quality: requested.into(),
            actual_height: None,
            status: STATUS_QUEUED.into(),
            error: None,
            protected: false,
            origin: origin.into(),
            size_bytes: 0,
            expected_bytes: None,
            progress: 0.0,
            speed_bps: None,
            file_path: None,
            ext: None,
            progressive: false,
            created_at: now,
            last_access_at: now,
            started_at: None,
            expires_at: None,
            retention_days: None,
            rule: None,
            title: None,
            channel: None,
            duration_seconds: None,
        }
    }

    pub fn is_complete(&self) -> bool {
        self.status == STATUS_COMPLETE
    }
}

/// `<videoId>.<variant>`; neither part can contain a dot or slash.
pub fn entry_id(video_id: &str, variant: &str) -> String {
    format!("{video_id}.{variant}")
}

/// Splits an entry id. A bare video id yields `(id, None)`.
pub fn split_entry_id(id: &str) -> Option<(&str, Option<&str>)> {
    match id.split_once('.') {
        None => muninn_domain::util::valid_video_id(id).then_some((id, None)),
        Some((video, variant)) => (muninn_domain::util::valid_video_id(video)
            && matches!(variant, "audio" | "360" | "480" | "720" | "1080"))
        .then_some((video, Some(variant))),
    }
}

const ENTRY_COLS: &str = "id, video_id, variant, requested_quality, actual_height, status, error, protected, origin, size_bytes,
    expected_bytes, progress, speed_bps, file_path, ext, progressive, created_at, last_access_at, started_at, expires_at,
    retention_days, rule, title, channel, duration_seconds";

fn entry_from(r: &Row<'_>) -> rusqlite::Result<EntryRow> {
    Ok(EntryRow {
        id: r.get(0)?,
        video_id: r.get(1)?,
        variant: r.get(2)?,
        requested_quality: r.get(3)?,
        actual_height: r.get::<_, Option<i64>>(4)?.map(|v| v as u32),
        status: r.get(5)?,
        error: r.get(6)?,
        protected: r.get::<_, i64>(7)? != 0,
        origin: r.get(8)?,
        size_bytes: r.get::<_, i64>(9)?.max(0) as u64,
        expected_bytes: r.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u64),
        progress: r.get(11)?,
        speed_bps: r.get::<_, Option<i64>>(12)?.map(|v| v.max(0) as u64),
        file_path: r.get(13)?,
        ext: r.get(14)?,
        progressive: r.get::<_, i64>(15)? != 0,
        created_at: r.get(16)?,
        last_access_at: r.get(17)?,
        started_at: r.get(18)?,
        expires_at: r.get(19)?,
        retention_days: r.get::<_, Option<i64>>(20)?.map(|v| v as u32),
        rule: r.get(21)?,
        title: r.get(22)?,
        channel: r.get(23)?,
        duration_seconds: r.get::<_, Option<i64>>(24)?.map(|v| v as u32),
    })
}

pub struct VideoDb {
    conn: Mutex<Connection>,
}

fn read_selected_entries(
    conn: &Connection,
    mut ids: Vec<String>,
    limit: usize,
) -> Result<(Vec<EntryRow>, bool)> {
    let has_more = ids.len() > limit;
    ids.truncate(limit);
    let mut stmt = conn.prepare(&format!("SELECT {ENTRY_COLS} FROM entries WHERE id = ?1"))?;
    let rows = ids
        .into_iter()
        .map(|id| stmt.query_row([id], entry_from))
        .collect::<rusqlite::Result<_>>()?;
    Ok((rows, has_more))
}

fn entry_candidates_after(
    conn: &Connection,
    after: Option<(i64, &str)>,
) -> Result<Vec<EntryCandidate>> {
    let filter = if after.is_some() {
        "WHERE last_access_at <= ?1 AND (last_access_at < ?1 OR id > ?2)"
    } else {
        ""
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT id, last_access_at, video_id, status, protected, origin
         FROM entries {filter} ORDER BY last_access_at DESC, id LIMIT 200"
    ))?;
    let candidate = |r: &Row<'_>| {
        Ok(EntryCandidate {
            id: r.get(0)?,
            last_access_at: r.get(1)?,
            video_id: r.get(2)?,
            status: r.get(3)?,
            protected: r.get::<_, i64>(4)? != 0,
            origin: r.get(5)?,
        })
    };
    let rows = match after {
        Some((time, id)) => stmt.query_map(params![time, id], candidate)?,
        None => stmt.query_map([], candidate)?,
    };
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl VideoDb {
    pub fn open(path: &Path) -> Result<Self> {
        let db = VideoDb {
            conn: Mutex::new(open_db(path, VIDEO_MIGRATIONS)?),
        };
        db.seed()?;
        Ok(db)
    }

    pub fn in_memory() -> Result<Self> {
        let db = VideoDb {
            conn: Mutex::new(open_memory(VIDEO_MIGRATIONS)?),
        };
        db.seed()?;
        Ok(db)
    }

    pub(crate) fn from_connection(conn: Connection) -> Self {
        Self {
            conn: Mutex::new(conn),
        }
    }

    pub(crate) fn connection_mut(&mut self) -> &mut Connection {
        self.conn.get_mut().unwrap_or_else(|e| e.into_inner())
    }

    fn seed(&self) -> Result<()> {
        if self.kv_get("rules")?.is_none() {
            self.put_rules(&seed_rules())?;
        }
        if self.kv_get("settings")?.is_none() {
            self.put_settings(&Settings::default())?;
        }
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // --- kv: settings, rules ---------------------------------------------------------

    pub fn kv_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .lock()
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn kv_put(&self, key: &str, value: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Persist a related set of application settings in one transaction.
    /// The service uses this to keep multi-key updates atomic across the crate boundary.
    pub fn kv_put_many(&self, values: &[(&str, String)]) -> Result<()> {
        let mut db = self.lock();
        let tx = db.transaction()?;
        for (key, value) in values {
            tx.execute("INSERT INTO kv (key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,value])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn settings(&self) -> Settings {
        self.lookup_settings(false)
            .unwrap_or_else(|_| Settings::default().sanitized())
    }

    pub fn lookup_settings(&self, strict: bool) -> Result<Settings> {
        Ok(
            crate::bridge::lookup_or_missing(self.kv_get("settings"), strict)?
                .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
                .unwrap_or_default()
                .sanitized(),
        )
    }

    pub fn put_settings(&self, settings: &Settings) -> Result<()> {
        self.kv_put(
            "settings",
            &serde_json::to_string(&settings.clone().sanitized())?,
        )
    }

    pub fn rules(&self) -> Vec<Rule> {
        self.kv_get("rules")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(seed_rules)
    }

    pub fn put_rules(&self, rules: &[Rule]) -> Result<()> {
        self.kv_put("rules", &serde_json::to_string(rules)?)
    }

    // --- entries ---------------------------------------------------------------------

    pub fn insert_entry(&self, e: &EntryRow) -> Result<()> {
        Self::insert_row(&self.lock(), e)?;
        Ok(())
    }

    /// Insert an entry, replacing an observed incumbent only if its state still matches.
    /// A complete incumbent is eligible only when its file is missing.
    pub fn insert_or_replace_entry(
        &self,
        e: &EntryRow,
        incumbent: Option<&EntryRow>,
    ) -> Result<()> {
        let mut db = self.lock();
        let tx = db.transaction()?;
        let mut row = e.clone();
        if let Some(old) = incumbent {
            if old.is_complete()
                && old
                    .file_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).exists())
            {
                return Err(Error::Conflict("this video is already cached".into()));
            }
            // Compare against the observed state so a newly completed download is not replaced.
            let protected: Option<bool> = tx.query_row(
                "DELETE FROM entries WHERE id = ?1 AND status = ?2 AND file_path IS ?3 RETURNING protected",
                params![e.id, old.status, old.file_path], |r| r.get(0),
            ).optional()?;
            if let Some(protected) = protected {
                row.protected = protected;
            } else if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM entries WHERE id = ?1)",
                [e.id.as_str()],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(Error::Conflict(
                    "the cache entry changed while starting playback; try again".into(),
                ));
            }
        }
        if Self::insert_row(&tx, &row)? != 1 {
            return Err(Error::other("replacement entry was not inserted"));
        }
        tx.commit()?;
        Ok(())
    }

    fn insert_row(conn: &Connection, e: &EntryRow) -> Result<usize> {
        Ok(conn.execute(
            &format!("INSERT INTO entries ({ENTRY_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25)"),
            params![
                e.id, e.video_id, e.variant, e.requested_quality, e.actual_height, e.status, e.error, e.protected as i64, e.origin,
                e.size_bytes as i64, e.expected_bytes.map(|v| v as i64), e.progress, e.speed_bps.map(|v| v as i64), e.file_path, e.ext,
                e.progressive as i64, e.created_at, e.last_access_at, e.started_at, e.expires_at, e.retention_days, e.rule, e.title,
                e.channel, e.duration_seconds
            ],
        )?)
    }

    pub fn get_entry(&self, id: &str) -> Result<Option<EntryRow>> {
        Ok(self
            .lock()
            .query_row(
                &format!("SELECT {ENTRY_COLS} FROM entries WHERE id = ?1"),
                [id],
                entry_from,
            )
            .optional()?)
    }

    pub fn list_entries(&self) -> Result<Vec<EntryRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {ENTRY_COLS} FROM entries ORDER BY last_access_at DESC, id"
        ))?;
        let rows = stmt.query_map([], entry_from)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Select bridge page IDs before reading any full rows, and keep both
    /// steps in one WAL snapshot so concurrent writes cannot change the page.
    pub fn bridge_entries_page(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<EntryRow>, bool)> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        let ids = {
            let mut stmt = tx.prepare(
                "SELECT id FROM entries ORDER BY last_access_at DESC, id LIMIT ?1 OFFSET ?2",
            )?;
            let rows = stmt.query_map(params![limit as i64 + 1, offset as i64], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<String>>>()?
        };
        read_selected_entries(&tx, ids, limit)
    }

    /// The filter may consult the content DB but must not reenter this video DB.
    pub fn bridge_entries_page_where(
        &self,
        limit: usize,
        mut offset: usize,
        mut matches: impl FnMut(&EntryCandidate) -> Result<bool>,
    ) -> Result<(Vec<EntryRow>, bool)> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        let mut ids = Vec::new();
        let mut cursor: Option<(i64, String)> = None;
        while ids.len() <= limit {
            let batch = entry_candidates_after(
                &tx,
                cursor.as_ref().map(|(time, id)| (*time, id.as_str())),
            )?;
            if batch.is_empty() {
                break;
            }
            cursor = batch.last().map(|e| (e.last_access_at, e.id.clone()));
            for entry in batch {
                if !matches(&entry)? {
                    continue;
                }
                if offset > 0 {
                    offset -= 1;
                } else {
                    ids.push(entry.id);
                    if ids.len() > limit {
                        break;
                    }
                }
            }
        }
        read_selected_entries(&tx, ids, limit)
    }

    pub fn entries_page(&self, limit: i64, offset: i64) -> Result<Vec<EntryRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {ENTRY_COLS} FROM entries ORDER BY last_access_at DESC, id LIMIT ?1 OFFSET ?2"
        ))?;
        let rows = stmt.query_map(params![limit, offset], entry_from)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn entry_count(&self) -> Result<i64> {
        Ok(self
            .lock()
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))?)
    }

    pub fn has_video_entry(&self, video_id: &str) -> Result<bool> {
        Ok(self.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM entries WHERE video_id = ?1)",
            [video_id],
            |r| r.get(0),
        )?)
    }

    pub fn jobs_page(&self, limit: i64, offset: i64) -> Result<Vec<EntryRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!("SELECT {ENTRY_COLS} FROM entries WHERE status IN ('downloading', 'queued', 'failed')
            ORDER BY CASE status WHEN 'downloading' THEN 0 WHEN 'queued' THEN 1 ELSE 2 END, created_at, id LIMIT ?1 OFFSET ?2"))?;
        let rows = stmt.query_map(params![limit, offset], entry_from)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn entries_for_video(&self, video_id: &str) -> Result<Vec<EntryRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {ENTRY_COLS} FROM entries WHERE video_id = ?1 ORDER BY id"
        ))?;
        let rows = stmt.query_map([video_id], entry_from)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Look up all open-video tabs in bounded, parameterized batches. A single
    /// query per batch avoids opening one SQLite statement per tab on every poll.
    pub fn entries_for_videos(&self, video_ids: &[String]) -> Result<Vec<EntryRow>> {
        if video_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock();
        let mut out = Vec::new();
        for ids in video_ids.chunks(200) {
            let placeholders = vec!["?"; ids.len()].join(",");
            let sql = format!("SELECT {ENTRY_COLS} FROM entries WHERE video_id IN ({placeholders}) ORDER BY video_id, id");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(ids.iter()), entry_from)?;
            out.extend(rows.collect::<std::result::Result<Vec<_>, _>>()?);
        }
        Ok(out)
    }

    pub fn entries_with_status(&self, status: &str) -> Result<Vec<EntryRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {ENTRY_COLS} FROM entries WHERE status = ?1 ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([status], entry_from)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn delete_entry(&self, id: &str) -> Result<()> {
        self.lock()
            .execute("DELETE FROM entries WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Change the owner of a pending/retried intent, never a running download
    /// or completed copy. Files, protection and retention stay unchanged.
    pub fn set_origin(&self, id: &str, origin: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE entries SET origin = ?2 WHERE id = ?1 AND status IN ('queued', 'failed', 'canceled')",
            params![id, origin],
        )?;
        Ok(())
    }

    pub fn set_status(&self, id: &str, status: &str, error: Option<&str>, now: i64) -> Result<()> {
        let started = if status == STATUS_DOWNLOADING {
            Some(now)
        } else {
            None
        };
        self.lock().execute(
            "UPDATE entries SET status = ?2, error = ?3, started_at = COALESCE(?4, started_at),
               speed_bps = CASE WHEN ?2 = 'downloading' THEN speed_bps ELSE NULL END WHERE id = ?1",
            params![id, status, error, started],
        )?;
        Ok(())
    }

    pub fn set_progress(
        &self,
        id: &str,
        size: u64,
        expected: Option<u64>,
        progress: f64,
        speed: Option<u64>,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE entries SET size_bytes = ?2, expected_bytes = COALESCE(?3, expected_bytes), progress = ?4, speed_bps = ?5 WHERE id = ?1",
            params![id, size as i64, expected.map(|v| v as i64), progress, speed.map(|v| v as i64)],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_file(
        &self,
        id: &str,
        path: &str,
        ext: &str,
        expected: Option<u64>,
        actual_height: Option<u32>,
        progressive: bool,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE entries SET file_path = ?2, ext = ?3, expected_bytes = COALESCE(?4, expected_bytes),
               actual_height = COALESCE(?5, actual_height), progressive = ?6 WHERE id = ?1",
            params![id, path, ext, expected.map(|v| v as i64), actual_height, progressive as i64],
        )?;
        Ok(())
    }

    pub fn complete_entry(&self, id: &str, size: u64, actual_height: Option<u32>) -> Result<()> {
        self.lock().execute(
            "UPDATE entries SET status = 'complete', error = NULL, size_bytes = ?2, expected_bytes = ?2, progress = 1.0,
               speed_bps = NULL, actual_height = COALESCE(?3, actual_height) WHERE id = ?1",
            params![id, size as i64, actual_height],
        )?;
        Ok(())
    }

    pub fn touch(&self, id: &str, now: i64) -> Result<()> {
        self.lock().execute(
            "UPDATE entries SET last_access_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        Ok(())
    }

    pub fn set_expiry(
        &self,
        id: &str,
        expires_at: Option<i64>,
        retention_days: Option<u32>,
        rule: Option<&str>,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE entries SET expires_at = ?2, retention_days = ?3, rule = COALESCE(?4, rule) WHERE id = ?1",
            params![id, expires_at, retention_days, rule],
        )?;
        Ok(())
    }

    pub fn set_protected(&self, id: &str, file_path: Option<&str>) -> Result<()> {
        self.lock().execute(
            "UPDATE entries SET protected = 1, expires_at = NULL, file_path = COALESCE(?2, file_path) WHERE id = ?1",
            params![id, file_path],
        )?;
        Ok(())
    }

    pub fn set_unprotected(
        &self,
        id: &str,
        file_path: Option<&str>,
        expires_at: Option<i64>,
    ) -> Result<()> {
        self.lock().execute(
            "UPDATE entries SET protected = 0, expires_at = ?3, file_path = COALESCE(?2, file_path) WHERE id = ?1",
            params![id, file_path, expires_at],
        )?;
        Ok(())
    }

    /// After a restart nothing is running: downloads that were mid-flight go back to the queue.
    pub fn requeue_interrupted(&self) -> Result<usize> {
        Ok(self.lock().execute(
            "UPDATE entries SET status = 'queued', speed_bps = NULL WHERE status = 'downloading'",
            [],
        )?)
    }

    pub fn cache_bytes(&self) -> u64 {
        self.sum_size(false)
    }

    pub fn library_bytes(&self) -> u64 {
        self.sum_size(true)
    }

    fn sum_size(&self, protected: bool) -> u64 {
        self.lock()
            .query_row(
                "SELECT COALESCE(SUM(size_bytes), 0) FROM entries WHERE protected = ?1",
                [protected as i64],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as u64
    }

    pub fn ensure_open(&self) -> Result<()> {
        self.lock()
            .query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
            .map(|_| ())
            .map_err(Error::from)
    }
}

/// Merges overlapping or adjacent inclusive byte ranges.
pub fn merge_ranges(mut ranges: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    ranges.sort();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (s, e) in ranges {
        match out.last_mut() {
            Some(last) if s <= last.1 + 1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_ids_parse() {
        assert_eq!(
            split_entry_id("dQw4w9WgXcQ.360"),
            Some(("dQw4w9WgXcQ", Some("360")))
        );
        assert_eq!(split_entry_id("dQw4w9WgXcQ"), Some(("dQw4w9WgXcQ", None)));
        assert_eq!(
            split_entry_id("dQw4w9WgXcQ.1080"),
            Some(("dQw4w9WgXcQ", Some("1080")))
        );
        assert_eq!(split_entry_id("dQw4w9WgXcQ.2160"), None);
        assert_eq!(split_entry_id("../x.360"), None);
        assert_eq!(split_entry_id("dQw4w9WgXcQ.360/../../x"), None);
    }

    #[test]
    fn seeds_rules_and_settings_once() {
        let db = VideoDb::in_memory().unwrap();
        assert_eq!(db.rules().len(), 5);
        assert_eq!(db.settings(), Settings::default());
        let mut s = db.settings();
        s.download_concurrency = 3;
        db.put_settings(&s).unwrap();
        db.seed().unwrap();
        assert_eq!(
            db.settings().download_concurrency,
            3,
            "re-seeding must not reset user edits"
        );
    }

    #[test]
    fn batched_tab_media_query_is_scoped_and_parameterized() {
        let db = VideoDb::in_memory().unwrap();
        for (video, variant) in [
            ("aaaaaaaaaaa", "360"),
            ("aaaaaaaaaaa", "720"),
            ("bbbbbbbbbbb", "audio"),
            ("ccccccccccc", "480"),
        ] {
            db.insert_entry(&EntryRow::new(video, variant, variant, "test", 1))
                .unwrap();
        }
        assert!(db.entries_for_videos(&[]).unwrap().is_empty());
        let ids = vec!["aaaaaaaaaaa".to_string(), "bbbbbbbbbbb".to_string()];
        let rows = db.entries_for_videos(&ids).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.video_id != "ccccccccccc"));
        assert!(db
            .entries_for_videos(&["a') OR 1=1 --".into()])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn entry_lifecycle() {
        let db = VideoDb::in_memory().unwrap();
        let mut e = EntryRow::new("dQw4w9WgXcQ", "360", "360", "manual", 100);
        e.title = Some("Title".into());
        db.insert_entry(&e).unwrap();
        db.set_status(&e.id, STATUS_DOWNLOADING, None, 110).unwrap();
        db.set_file(&e.id, "/tmp/x.mp4", "mp4", Some(1000), Some(360), true)
            .unwrap();
        db.set_progress(&e.id, 500, None, 0.5, Some(100)).unwrap();
        let got = db.get_entry(&e.id).unwrap().unwrap();
        assert_eq!(
            (
                got.status.as_str(),
                got.size_bytes,
                got.expected_bytes,
                got.progressive
            ),
            ("downloading", 500, Some(1000), true)
        );
        assert_eq!(db.cache_bytes(), 500);
        db.complete_entry(&e.id, 1000, None).unwrap();
        assert!(db.get_entry(&e.id).unwrap().unwrap().is_complete());
        db.set_protected(&e.id, Some("/lib/x.mp4")).unwrap();
        assert_eq!((db.cache_bytes(), db.library_bytes()), (0, 1000));
        assert_eq!(db.requeue_interrupted().unwrap(), 0);
        db.delete_entry(&e.id).unwrap();
        assert!(db.get_entry(&e.id).unwrap().is_none());
    }

    #[test]
    fn entry_replacement_preserves_protection() {
        let db = VideoDb::in_memory().unwrap();
        let mut row = EntryRow::new("dQw4w9WgXcQ", "audio", "audio", "play", 1);
        row.protected = true;
        db.insert_entry(&row).unwrap();
        let incumbent = row.clone();
        row.protected = false;
        row.status = STATUS_DOWNLOADING.into();
        db.insert_or_replace_entry(&row, Some(&incumbent)).unwrap();
        row.protected = true;
        assert_eq!(db.get_entry(&row.id).unwrap(), Some(row));
    }

    #[test]
    fn interrupted_downloads_return_to_the_queue() {
        let db = VideoDb::in_memory().unwrap();
        let e = EntryRow::new("dQw4w9WgXcQ", "audio", "audio", "rule", 1);
        db.insert_entry(&e).unwrap();
        db.set_status(&e.id, STATUS_DOWNLOADING, None, 2).unwrap();
        assert_eq!(db.requeue_interrupted().unwrap(), 1);
        assert_eq!(db.get_entry(&e.id).unwrap().unwrap().status, "queued");
    }

    #[test]
    fn range_merging() {
        assert_eq!(
            merge_ranges(vec![(5, 9), (0, 4), (20, 30), (25, 26)]),
            vec![(0, 9), (20, 30)]
        );
    }
}
