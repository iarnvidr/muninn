//! Opt-in desktop bridge pagination. These handles never use a desktop store's
//! mutex, run migrations, or seed settings. Open them after the desktop has
//! initialized its WAL databases.

use crate::{content::ContentCache, videodb::VideoDb};
use muninn_domain::error::{Error, Result};
use rusqlite::{ffi, Connection, ErrorCode, OpenFlags};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const QUERY_BUDGET: Duration = Duration::from_millis(250);
const BUSY_TIMEOUT: Duration = Duration::from_millis(25);

pub struct BridgeReads {
    stores: Mutex<(VideoDb, ContentCache)>,
}

/// The two files are independent WAL databases. Both readers share one page
/// deadline, including multi-query filters and lookups used to render a page.
pub struct PageDatabases<'a> {
    pub video: &'a VideoDb,
    pub content: &'a ContentCache,
    deadline: Instant,
}

impl PageDatabases<'_> {
    pub fn check_budget(&self) -> Result<()> {
        if Instant::now() >= self.deadline {
            return Err(sqlite_failure(ffi::SQLITE_INTERRUPT));
        }
        Ok(())
    }
}

impl BridgeReads {
    pub fn open(db_dir: &Path) -> Result<Self> {
        let video_path = db_dir.join("video.sqlite");
        let video = open_reader(&video_path)?;
        let content = open_reader(&db_dir.join("content.sqlite"))?;
        // An optional accelerator, not a versioned migration. A busy or
        // unwritable database still works (with the same query deadline).
        let _ = create_access_index(&video_path);
        Ok(Self {
            stores: Mutex::new((
                VideoDb::from_connection(video),
                ContentCache::from_connection(content),
            )),
        })
    }

    /// Run on the bridge's blocking worker. Page reads are serialized only
    /// with each other, and time spent waiting counts against this budget.
    pub fn read<T>(&self, read_page: impl FnOnce(&PageDatabases<'_>) -> Result<T>) -> Result<T> {
        let deadline = Instant::now() + QUERY_BUDGET;
        let mut stores = self.stores.lock().unwrap_or_else(|e| e.into_inner());
        if Instant::now() >= deadline {
            return Err(sqlite_failure(ffi::SQLITE_INTERRUPT));
        }
        let (video, content) = &mut *stores;
        set_deadline(video.connection_mut(), deadline);
        set_deadline(content.connection_mut(), deadline);
        let page = PageDatabases { video, content, deadline };
        let result = read_page(&page);
        // Also cover cheap queries that finish before a progress callback and
        // view helpers that treat missing optional metadata as normal. Hooks
        // are replaced on the next read, while holding the same guard.
        page.check_budget()?;
        result
    }
}

fn open_reader(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "query_only", true)?;
    // Verify rather than setting journal_mode, which can require a write.
    let mode: String = conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if mode != "wal" {
        return Err(Error::other("bridge page database is not in WAL mode"));
    }
    Ok(conn)
}

fn create_access_index(path: &Path) -> Result<()> {
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    set_deadline(&mut conn, Instant::now() + QUERY_BUDGET);
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS entries_access_order ON entries(last_access_at DESC, id)",
    )?;
    Ok(())
}

fn set_deadline(conn: &mut Connection, deadline: Instant) {
    conn.progress_handler(1_000, Some(move || Instant::now() >= deadline));
}

fn sqlite_failure(code: i32) -> Error {
    rusqlite::Error::SqliteFailure(ffi::Error::new(code), None).into()
}

pub fn is_retryable(err: &Error) -> bool {
    matches!(err, Error::Db(rusqlite::Error::SqliteFailure(code, _))
        if matches!(code.code, ErrorCode::OperationInterrupted | ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::{open_db, VIDEO_MIGRATIONS};
    use crate::videodb::EntryRow;

    fn access_index_and_version(conn: &Connection) -> (bool, i64) {
        let has_index = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = 'entries_access_order')",
            [], |row| row.get(0),
        ).unwrap();
        let version = conn.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
        (has_index, version)
    }

    #[test]
    fn bridge_init_creates_optional_index_without_bumping_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video.sqlite");
        let desktop = open_db(&path, VIDEO_MIGRATIONS).unwrap();
        let _content = ContentCache::open(&dir.path().join("content.sqlite")).unwrap();
        let (has_index, version) = access_index_and_version(&desktop);
        assert!(!has_index);

        desktop.execute_batch("BEGIN IMMEDIATE").unwrap();
        let without_index = BridgeReads::open(dir.path()).unwrap();
        assert_eq!(access_index_and_version(&desktop), (false, version));
        assert!(without_index.read(|db| db.video.entries_page(1, 0)).unwrap().is_empty());
        desktop.execute_batch("ROLLBACK").unwrap();
        drop(without_index);

        let bridge = BridgeReads::open(dir.path()).unwrap();
        assert_eq!(access_index_and_version(&desktop), (true, version));
        drop(bridge);
        let _bridge = BridgeReads::open(dir.path()).unwrap();
        assert_eq!(access_index_and_version(&desktop), (true, version));
    }

    #[test]
    fn bridge_reads_committed_wal_data_even_while_a_writer_is_active() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video.sqlite");
        let mut desktop = VideoDb::open(&path).unwrap();
        let _content = ContentCache::open(&dir.path().join("content.sqlite")).unwrap();
        let bridge = BridgeReads::open(dir.path()).unwrap();
        let entry = EntryRow::new("aaaaaaaaaaa", "360", "360", "manual", 1);
        desktop.insert_entry(&entry).unwrap();
        let tx = desktop.connection_mut().transaction().unwrap();
        tx.execute("UPDATE entries SET status = 'downloading'", []).unwrap();
        assert_eq!(bridge.read(|db| db.video.jobs_page(1, 0)).unwrap(), vec![entry]);
        tx.commit().unwrap();
        assert_eq!(bridge.read(|db| db.video.jobs_page(1, 0)).unwrap()[0].status, "downloading");
    }

    #[test]
    fn bridge_reader_is_query_only_and_interrupts_at_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video.sqlite");
        let _desktop = open_db(&path, VIDEO_MIGRATIONS).unwrap();
        let mut reader = open_reader(&path).unwrap();
        let query_only: bool = reader.pragma_query_value(None, "query_only", |row| row.get(0)).unwrap();
        assert!(query_only);
        // Turning off query_only still can't make the file handle writable.
        reader.pragma_update(None, "query_only", false).unwrap();
        let err = reader.execute_batch("CREATE TABLE bridge_write_test (x)").unwrap_err();
        assert!(matches!(err, rusqlite::Error::SqliteFailure(code, _) if code.code == ErrorCode::ReadOnly));

        set_deadline(&mut reader, Instant::now());
        let err: Error = reader.query_row(
            "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<10000) SELECT SUM(i) FROM n",
            [], |row| row.get::<_, i64>(0),
        ).unwrap_err().into();
        assert!(matches!(&err, Error::Db(rusqlite::Error::SqliteFailure(code, _)) if code.code == ErrorCode::OperationInterrupted));
        assert!(is_retryable(&err));
        set_deadline(&mut reader, Instant::now() + QUERY_BUDGET);
        assert_eq!(reader.query_row("SELECT 1", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    }
}
