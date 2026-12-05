//! Opt-in desktop bridge pagination. These handles never use a desktop store's
//! mutex, run migrations, or seed settings. Open them after the desktop has
//! initialized its WAL databases.

use crate::{
    content::{ContentCache, PageItemBlob, Snapshot, SnapshotBlob, BRIDGE_SNAPSHOT_INDEXES},
    videodb::VideoDb,
};
use muninn_domain::error::{Error, Result};
use rusqlite::{ffi, Connection, ErrorCode, OpenFlags};
use serde_json::Value;
use std::cell::Cell;
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

const QUERY_BUDGET: Duration = Duration::from_millis(250);
const BUSY_TIMEOUT: Duration = Duration::from_millis(25);
const READER_RETRY_INTERVAL: Duration = Duration::from_millis(2);
const INDEX_STARTUP_WINDOW: Duration = Duration::from_secs(1);
const INDEX_STARTUP_BACKOFF: Duration = Duration::from_millis(200);
const INDEX_BACKGROUND_BACKOFF: Duration = Duration::from_secs(2);
const INDEX_LIVE_BUILD_BUDGET: Duration = Duration::from_millis(250);
const INDEX_MAINTENANCE_BUDGET: Duration = Duration::from_secs(30);
// Entries and library pages retain all selected compressed metadata until
// the guard is released. Bound the total, in addition to the per-item cap.
const PAGE_ITEM_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotIndexStatus {
    Pending,
    Ready,
    MaintenanceRequired,
}

pub struct BridgeReads {
    stores: Mutex<(VideoDb, ContentCache)>,
    snapshot_index_status: Arc<Mutex<SnapshotIndexStatus>>,
    #[cfg(feature = "test-support")]
    snapshot_decode_probe: Option<Box<dyn Fn() + Send + Sync>>,
    #[cfg(feature = "test-support")]
    item_decode_probe: Option<Box<dyn Fn() + Send + Sync>>,
}

/// A single deadline for acquiring the reader, querying, and finishing a page.
pub struct PageRead<'a> {
    reader: &'a BridgeReads,
    deadline: Instant,
}

/// The two files are independent WAL databases. Both readers share one page
/// deadline, including multi-query filters and lookups used to render a page.
pub struct PageDatabases<'a> {
    pub video: &'a VideoDb,
    pub content: &'a ContentCache,
    deadline: Instant,
    item_bytes_left: Cell<usize>,
}

impl PageDatabases<'_> {
    pub fn item_blob(&self, id: &str, now: i64) -> Result<Option<PageItemBlob>> {
        let remaining = self.item_bytes_left.get();
        let blob = lookup_or_missing(
            self.content
                .page_item_blob(id, now, remaining, || self.check_budget()),
            true,
        )?;
        if let Some(blob) = &blob {
            self.item_bytes_left.set(remaining - blob.len());
        }
        Ok(blob)
    }

    pub fn check_budget(&self) -> Result<()> {
        check_deadline(self.deadline)
    }
}

impl BridgeReads {
    pub fn open(db_dir: &Path) -> Result<Self> {
        let video_path = db_dir.join("video.sqlite");
        let content_path = db_dir.join("content.sqlite");
        let video = open_reader(&video_path)?;
        let content = open_reader(&content_path)?;
        // Opt-in indexes, not versioned migrations. Unrelated pages still
        // work while the required snapshot indexes are pending.
        let _ = create_indexes(
            &video_path,
            "CREATE INDEX IF NOT EXISTS entries_access_order ON entries(last_access_at DESC, id)",
            Instant::now() + INDEX_LIVE_BUILD_BUDGET,
        );
        // A successful maintenance launch needs no content writer at all.
        let snapshot_index_status = if snapshot_indexes_present(&content)? {
            Arc::new(Mutex::new(SnapshotIndexStatus::Ready))
        } else {
            start_snapshot_index_install(move |deadline| {
                create_indexes(&content_path, BRIDGE_SNAPSHOT_INDEXES, deadline)
            })?
        };
        Ok(Self::from_connections(
            video,
            content,
            snapshot_index_status,
        ))
    }

    fn from_connections(
        video: Connection,
        content: Connection,
        snapshot_index_status: Arc<Mutex<SnapshotIndexStatus>>,
    ) -> Self {
        Self {
            stores: Mutex::new((
                VideoDb::from_connection(video),
                ContentCache::from_connection(content),
            )),
            snapshot_index_status,
            #[cfg(feature = "test-support")]
            snapshot_decode_probe: None,
            #[cfg(feature = "test-support")]
            item_decode_probe: None,
        }
    }

    // WAL normally lets readers continue during a write. Allow tests to
    // supply a rollback-journal fixture to force a real SQLITE_BUSY read.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_test_content(db_dir: &Path, content: Connection) -> Result<Self> {
        content.busy_timeout(BUSY_TIMEOUT)?;
        content.pragma_update(None, "query_only", true)?;
        Ok(Self::from_connections(
            open_reader(&db_dir.join("video.sqlite"))?,
            content,
            Arc::new(Mutex::new(SnapshotIndexStatus::Pending)),
        ))
    }

    /// Run only at app startup, before starting any desktop writers or listeners.
    /// Never call from a live bridge, capture, or playback request.
    pub fn maintain_snapshot_indexes_at_startup(db_dir: &Path) -> Result<()> {
        create_indexes(
            &db_dir.join("content.sqlite"),
            BRIDGE_SNAPSHOT_INDEXES,
            Instant::now() + INDEX_MAINTENANCE_BUDGET,
        )
    }

    pub fn snapshot_index_status(&self) -> SnapshotIndexStatus {
        *self
            .snapshot_index_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// True once both opt-in indexes have committed. Queries still require
    /// the named indexes in SQL, so this is not a table-scan fallback.
    pub fn snapshot_indexes_ready(&self) -> bool {
        self.snapshot_index_status() == SnapshotIndexStatus::Ready
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_test_snapshot_index_status(mut self, status: SnapshotIndexStatus) -> Self {
        self.snapshot_index_status = Arc::new(Mutex::new(status));
        self
    }

    /// Observe streaming decode checkpoints for deterministic timeout tests.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_snapshot_decode_probe(mut self, probe: impl Fn() + Send + Sync + 'static) -> Self {
        self.snapshot_decode_probe = Some(Box::new(probe));
        self
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_item_decode_probe(mut self, probe: impl Fn() + Send + Sync + 'static) -> Self {
        self.item_decode_probe = Some(Box::new(probe));
        self
    }

    pub fn page(&self) -> PageRead<'_> {
        PageRead {
            reader: self,
            deadline: Instant::now() + QUERY_BUDGET,
        }
    }

    pub fn read<T>(&self, read_page: impl FnOnce(&PageDatabases<'_>) -> Result<T>) -> Result<T> {
        self.page().read(read_page)
    }
}

impl PageRead<'_> {
    pub fn check_budget(&self) -> Result<()> {
        check_deadline(self.deadline)
    }

    pub fn snapshot_page(&self, id: i64, limit: usize, offset: usize) -> Result<Option<Snapshot>> {
        let blob = self.read(|db| db.content.snapshot_blob(id, || db.check_budget()))?;
        self.decode_snapshot_page(blob, limit, offset)
    }

    pub fn latest_snapshot_page(
        &self,
        kind: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Option<Snapshot>> {
        let blob = self.read(|db| db.content.latest_snapshot_blob(kind, || db.check_budget()))?;
        self.decode_snapshot_page(blob, limit, offset)
    }

    fn decode_snapshot_page(
        &self,
        blob: Option<SnapshotBlob>,
        limit: usize,
        offset: usize,
    ) -> Result<Option<Snapshot>> {
        // The compressed bytes are owned and the SQL guard has been dropped.
        blob.map(|blob| {
            blob.decode_page(limit, offset, || {
                #[cfg(feature = "test-support")]
                if let Some(probe) = &self.reader.snapshot_decode_probe {
                    probe();
                }
                self.check_budget()
            })
        })
        .transpose()
    }

    /// Decode owned captured metadata after the database guard is dropped.
    pub fn decode_item_blob(&self, blob: Option<PageItemBlob>) -> Result<Option<Value>> {
        self.check_budget()?;
        let Some(blob) = blob else {
            return Ok(None);
        };
        lookup_or_missing(
            blob.decode(|| {
                #[cfg(feature = "test-support")]
                if let Some(probe) = &self.reader.item_decode_probe {
                    probe();
                }
                self.check_budget()
            })
            .map(Some),
            true,
        )
    }

    /// Run database work on the bridge's blocking worker. Return owned data
    /// before doing filesystem work or decoding so other pages can use the reader.
    pub fn read<T>(&self, read_page: impl FnOnce(&PageDatabases<'_>) -> Result<T>) -> Result<T> {
        let mut stores = loop {
            self.check_budget()?;
            match self.reader.stores.try_lock() {
                Ok(stores) => break stores,
                Err(TryLockError::Poisoned(err)) => break err.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    let remaining = self.deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(remaining.min(READER_RETRY_INTERVAL));
                }
            }
        };
        self.check_budget()?;
        let (video, content) = &mut *stores;
        set_deadline(video.connection_mut(), self.deadline);
        set_deadline(content.connection_mut(), self.deadline);
        let page = PageDatabases {
            video,
            content,
            deadline: self.deadline,
            item_bytes_left: Cell::new(PAGE_ITEM_BYTES),
        };
        let result = read_page(&page);
        // Cheap queries can finish before a progress callback. Hooks are
        // replaced on the next read, while holding the same guard.
        page.check_budget()?;
        result
    }
}

fn check_deadline(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(page_interrupted());
    }
    Ok(())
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

fn snapshot_indexes_present(content: &Connection) -> Result<bool> {
    let present = content.query_row(
        "SELECT count(*) = 2 FROM sqlite_schema WHERE type = 'index' AND tbl_name = 'feed_snapshots'
         AND name IN ('bridge_feed_time', 'bridge_feed_id')",
        [], |row| row.get(0),
    ).map_err(Error::from);
    match present {
        Err(err) if is_retryable(&err) => Ok(false),
        result => result,
    }
}

fn start_snapshot_index_install(
    mut install: impl FnMut(Instant) -> Result<()> + Send + 'static,
) -> Result<Arc<Mutex<SnapshotIndexStatus>>> {
    let status = Arc::new(Mutex::new(SnapshotIndexStatus::Pending));
    let pending = Arc::downgrade(&status);
    let (finished, startup) = mpsc::channel();
    let startup_deadline = Instant::now() + INDEX_STARTUP_WINDOW;
    // One installer per reader, independent of requests and the shared
    // reader lock. Each attempt drops its writer connection before sleeping.
    // The weak reference lets the installer stop when the listener is gone.
    let _worker = thread::Builder::new()
        .name("bridge-snapshot-indexes".into())
        .spawn(move || {
            while let Some(status) = pending.upgrade() {
                let result = install(Instant::now() + INDEX_LIVE_BUILD_BUDGET);
                let terminal = match result {
                    Ok(()) => Some(SnapshotIndexStatus::Ready),
                    Err(Error::Db(rusqlite::Error::SqliteFailure(code, _)))
                        if matches!(
                            code.code,
                            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
                        ) =>
                    {
                        None
                    }
                    // An interrupted build rolls back. Do not retry it live:
                    // the busy timeout limits acquiring, not holding, the writer lock.
                    Err(_) => Some(SnapshotIndexStatus::MaintenanceRequired),
                };
                if let Some(terminal) = terminal {
                    *status.lock().unwrap_or_else(|e| e.into_inner()) = terminal;
                    let _ = finished.send(());
                    return;
                }
                drop(status);
                let backoff = if Instant::now() + INDEX_STARTUP_BACKOFF < startup_deadline {
                    INDEX_STARTUP_BACKOFF
                } else {
                    INDEX_BACKGROUND_BACKOFF
                };
                thread::sleep(backoff);
            }
        })?;

    // Even if SQLite is slow to return to its progress hook, startup waits
    // only this long. Timeout leaves snapshot pages pending, not the listener.
    match startup.recv_timeout(startup_deadline.saturating_duration_since(Instant::now())) {
        Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => Ok(status),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(Error::other("bridge snapshot index installer stopped"))
        }
    }
}

fn create_indexes(path: &Path, sql: &str, deadline: Instant) -> Result<()> {
    create_indexes_with_checkpoint(path, sql, deadline, || {})
}

fn create_indexes_with_checkpoint(
    path: &Path,
    sql: &str,
    deadline: Instant,
    mut checkpoint: impl FnMut() + Send + 'static,
) -> Result<()> {
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    check_deadline(deadline)?;
    // Take the writer lock up front, so the remaining deadline (which also
    // charges time spent acquiring the lock) covers the entire build.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    check_deadline(deadline)?;
    tx.progress_handler(
        1_000,
        Some(move || {
            checkpoint();
            Instant::now() >= deadline
        }),
    );
    let built = tx.execute_batch(sql);
    // Don't interrupt transaction cleanup with an expired progress hook.
    tx.progress_handler(0, None::<fn() -> bool>);
    built?;
    // DDL can finish before the next progress callback. Do not commit once
    // expired, even then. Dropping the transaction rolls back both indexes.
    check_deadline(deadline)?;
    tx.commit()?;
    Ok(())
}

fn set_deadline(conn: &mut Connection, deadline: Instant) {
    conn.progress_handler(1_000, Some(move || Instant::now() >= deadline));
}

// Treat bridge work ceilings like deadline interruptions so the caller can
// retry the page (for collection-wide ceilings, with a smaller limit).
pub(crate) fn page_interrupted() -> Error {
    rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_INTERRUPT), None).into()
}

pub fn is_retryable(err: &Error) -> bool {
    matches!(err, Error::Db(rusqlite::Error::SqliteFailure(code, _))
        if matches!(code.code, ErrorCode::OperationInterrupted | ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

/// Optional metadata keeps its existing fallback except for retryable SQLite
/// failures on the bridge, which must not masquerade as absent data.
pub fn lookup_or_missing<T>(lookup: Result<Option<T>>, strict: bool) -> Result<Option<T>> {
    match lookup {
        Err(err) if strict && is_retryable(&err) => Err(err),
        lookup => Ok(lookup.ok().flatten()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::{open_db, CONTENT_MIGRATIONS, VIDEO_MIGRATIONS};
    use crate::videodb::EntryRow;

    fn access_index_and_version(conn: &Connection) -> (bool, i64) {
        let has_index = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = 'entries_access_order')",
            [], |row| row.get(0),
        ).unwrap();
        let version = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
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
        assert!(without_index
            .read(|db| db.video.entries_page(1, 0))
            .unwrap()
            .is_empty());
        desktop.execute_batch("ROLLBACK").unwrap();
        drop(without_index);

        let bridge = BridgeReads::open(dir.path()).unwrap();
        assert_eq!(access_index_and_version(&desktop), (true, version));
        drop(bridge);
        let _bridge = BridgeReads::open(dir.path()).unwrap();
        assert_eq!(access_index_and_version(&desktop), (true, version));
    }

    #[test]
    fn bridge_snapshot_index_install_retries_busy_during_startup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("content.sqlite");
        let mut content = open_db(&path, CONTENT_MIGRATIONS).unwrap();
        let writer = content
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let (first_tx, first_rx) = mpsc::channel();
        let startup = thread::spawn(move || {
            let mut first_tx = Some(first_tx);
            start_snapshot_index_install(move |deadline| {
                let result = create_indexes(&path, BRIDGE_SNAPSHOT_INDEXES, deadline);
                if let Some(first_tx) = first_tx.take() {
                    let busy = matches!(&result, Err(Error::Db(rusqlite::Error::SqliteFailure(code, _)))
                        if code.code == ErrorCode::DatabaseBusy);
                    first_tx.send(busy).unwrap();
                }
                result
            })
        });
        assert!(
            first_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            "first install must hit SQLITE_BUSY",
        );
        writer.rollback().unwrap();
        assert!(
            *startup.join().unwrap().unwrap().lock().unwrap() == SnapshotIndexStatus::Ready,
            "startup should finish with the indexes ready",
        );
    }

    #[test]
    fn bridge_snapshot_index_install_recovers_after_background_interrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("content.sqlite");
        let _video = VideoDb::open(&dir.path().join("video.sqlite")).unwrap();
        let content = open_db(&path, CONTENT_MIGRATIONS).unwrap();
        content
            .execute_batch(
                "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1024)
             INSERT INTO feed_snapshots(kind, captured_at, count, data)
             SELECT 'home', i, 0, zeroblob(1) FROM n;",
            )
            .unwrap();
        let content_reader = open_reader(&path).unwrap();
        let video_reader = open_reader(&dir.path().join("video.sqlite")).unwrap();
        let (startup_returned, wait_for_startup) = mpsc::channel();
        let (report, attempts) = mpsc::channel();
        let mut wait_for_startup = Some(wait_for_startup);
        let status = start_snapshot_index_install(move |deadline| {
            if let Some(wait) = wait_for_startup.take() {
                // Hold the first attempt until startup returns, then model a
                // busy writer so the real CREATE INDEX runs in the background.
                wait.recv_timeout(Duration::from_secs(3)).unwrap();
                return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_BUSY), None).into());
            }
            let budget = deadline.saturating_duration_since(Instant::now());
            // Force a real CREATE INDEX to exceed the budget from inside its
            // progress hook, rather than relying on fixture size or speed.
            let result = create_indexes_with_checkpoint(&path, BRIDGE_SNAPSHOT_INDEXES, deadline, move || {
                thread::sleep(deadline.saturating_duration_since(Instant::now()));
            });
            let interrupted = matches!(&result, Err(Error::Db(rusqlite::Error::SqliteFailure(code, _)))
                if code.code == ErrorCode::OperationInterrupted);
            let _ = report.send((budget, interrupted, result.is_ok()));
            result
        }).unwrap();
        let reads = BridgeReads::from_connections(video_reader, content_reader, status);
        assert!(!reads.snapshot_indexes_ready());
        let err = reads
            .read(|db| {
                db.content
                    .bridge_snapshots_page(Some("home"), 1, 0, || db.check_budget())
            })
            .unwrap_err();
        assert!(is_retryable(&err));
        startup_returned.send(()).unwrap();

        let (budget, interrupted, success) = attempts.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(budget <= INDEX_LIVE_BUILD_BUDGET);
        assert!(
            interrupted && !success,
            "background build must hit SQLITE_INTERRUPT"
        );
        // The channel closes only after the worker publishes the terminal status.
        assert!(matches!(
            attempts.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        assert_eq!(
            reads.snapshot_index_status(),
            SnapshotIndexStatus::MaintenanceRequired
        );
        assert!(reads
            .read(|db| db.video.jobs_page(1, 0))
            .unwrap()
            .is_empty());
        assert!(is_retryable(
            &reads
                .read(|db| {
                    db.content
                        .bridge_snapshots_page(Some("home"), 1, 0, || db.check_budget())
                })
                .unwrap_err()
        ));

        let version: i64 = content
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        drop(reads);
        BridgeReads::maintain_snapshot_indexes_at_startup(dir.path()).unwrap();
        assert_eq!(
            content
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            version
        );
        // Prebuilt indexes are usable even if a desktop writer starts before
        // the bridge opens. Opening the bridge must not need a content write.
        content.execute_batch("BEGIN IMMEDIATE").unwrap();
        let reads = BridgeReads::open(dir.path()).unwrap();
        assert!(reads.snapshot_indexes_ready());
        let page = reads
            .read(|db| {
                db.content
                    .bridge_snapshots_page(Some("home"), 1, 0, || db.check_budget())
            })
            .unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].captured_at, 1024);
        content.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn desktop_progress_write_proceeds_during_slow_live_snapshot_index_build() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("content.sqlite");
        let desktop = open_db(&path, CONTENT_MIGRATIONS).unwrap();
        let busy_timeout: i64 = desktop
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))
            .unwrap();
        assert_eq!(busy_timeout, 10_000);
        desktop
            .execute_batch(
                "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1024)
             INSERT INTO feed_snapshots(kind, captured_at, count, data)
             SELECT 'home', i, 0, zeroblob(1) FROM n;",
            )
            .unwrap();
        let busy_timeout = Duration::from_millis(busy_timeout.try_into().unwrap());
        let mut desktop = ContentCache::from_connection(desktop);
        let (building, wait_for_build) = mpsc::channel();
        let (contended, wait_for_contention) = mpsc::channel();
        let (report, attempted) = mpsc::channel();
        let writer = thread::spawn(move || {
            wait_for_build.recv_timeout(Duration::from_secs(3)).unwrap();
            // Prove this progress write contends with the index build, then
            // retry the same desktop operation with its normal busy timeout.
            desktop
                .connection_mut()
                .busy_timeout(Duration::ZERO)
                .unwrap();
            let write = |desktop: &ContentCache| {
                desktop.record_resume_progress("aaaaaaaaaaa", 41.0, Some(120.0), None, 1)
            };
            let err = write(&desktop).unwrap_err();
            assert!(
                matches!(err, Error::Db(rusqlite::Error::SqliteFailure(code, _)) if code.code == ErrorCode::DatabaseBusy)
            );
            desktop.connection_mut().busy_timeout(busy_timeout).unwrap();
            let started = Instant::now();
            contended.send(()).unwrap();
            let result = write(&desktop);
            let elapsed = started.elapsed();
            assert!(result.unwrap());
            assert_eq!(
                desktop
                    .get_progress("aaaaaaaaaaa")
                    .unwrap()
                    .unwrap()
                    .position_seconds,
                41.0
            );
            elapsed
        });
        let mut probes = Some((building, wait_for_contention));
        let status = start_snapshot_index_install(move |deadline| {
            let mut probe = probes.take();
            let result = create_indexes_with_checkpoint(
                &path,
                BRIDGE_SNAPSHOT_INDEXES,
                deadline,
                move || {
                    if let Some((building, contention)) = probe.take() {
                        building.send(()).unwrap();
                        contention.recv_timeout(Duration::from_secs(3)).unwrap();
                    }
                    // Simulate slow work until the live progress deadline.
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    thread::sleep(remaining.min(INDEX_LIVE_BUILD_BUDGET));
                },
            );
            let _ = report.send(
                matches!(&result, Err(Error::Db(rusqlite::Error::SqliteFailure(code, _)))
                if code.code == ErrorCode::OperationInterrupted),
            );
            result
        })
        .unwrap();

        assert!(
            attempted.recv_timeout(Duration::from_secs(3)).unwrap(),
            "live build must be interrupted"
        );
        assert!(matches!(
            attempted.recv_timeout(Duration::from_secs(3)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        assert_eq!(
            *status.lock().unwrap(),
            SnapshotIndexStatus::MaintenanceRequired
        );
        let elapsed = writer.join().unwrap();
        assert!(
            elapsed < busy_timeout,
            "desktop writer exceeded its busy timeout: {elapsed:?}"
        );
        // Allow scheduling slack while ruling out the old multi-second budgets.
        assert!(
            elapsed < Duration::from_secs(1),
            "desktop writer stalled for {elapsed:?}"
        );
        let conn = open_reader(&dir.path().join("content.sqlite")).unwrap();
        let indexes: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('bridge_feed_time', 'bridge_feed_id')",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(
            indexes, 0,
            "an interrupted build must leave neither index behind"
        );
    }

    #[test]
    fn bridge_snapshot_indexes_are_opt_in_and_never_fall_back_to_table_reads() {
        // #134 adds a versioned resume-progress migration; the opt-in bridge
        // indexes must not increment the version beyond it.
        const CONTENT_VERSION: i64 = 2;
        let dir = tempfile::tempdir().unwrap();
        let _video = VideoDb::open(&dir.path().join("video.sqlite")).unwrap();
        let mut content = open_db(&dir.path().join("content.sqlite"), CONTENT_MIGRATIONS).unwrap();
        let state = |conn: &Connection| {
            let indexes: i64 = conn.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name IN ('bridge_feed_time', 'bridge_feed_id')",
                [], |r| r.get(0),
            ).unwrap();
            let version: i64 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            (indexes, version)
        };
        assert_eq!(state(&content), (0, CONTENT_VERSION));
        let writer = content
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let without_indexes = BridgeReads::open(dir.path()).unwrap();
        assert_eq!(state(&writer), (0, CONTENT_VERSION));
        let err = without_indexes
            .read(|db| {
                db.content
                    .bridge_snapshots_page(None, 1, 0, || db.check_budget())
            })
            .unwrap_err();
        assert!(is_retryable(&err));
        assert!(without_indexes
            .read(|db| db.video.jobs_page(1, 0))
            .unwrap()
            .is_empty());
        assert!(!without_indexes.snapshot_indexes_ready());

        // The installer must recover even without requests and while the
        // existing reader's mutex is held. Never reopen it to recover.
        let guard = without_indexes.stores.lock().unwrap();
        writer.rollback().unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        while !without_indexes.snapshot_indexes_ready() {
            assert!(
                Instant::now() < deadline,
                "background index installation never completed"
            );
            thread::sleep(Duration::from_millis(10));
        }
        drop(guard);
        assert_eq!(state(&content), (2, CONTENT_VERSION));
        assert!(without_indexes
            .read(|db| db
                .content
                .bridge_snapshots_page(None, 1, 0, || db.check_budget()))
            .unwrap()
            .is_empty());

        for _ in 0..2 {
            let bridge = BridgeReads::open(dir.path()).unwrap();
            assert_eq!(state(&content), (2, CONTENT_VERSION));
            assert!(bridge
                .read(|db| db
                    .content
                    .bridge_snapshots_page(None, 1, 0, || db.check_budget()))
                .unwrap()
                .is_empty());
        }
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
        tx.execute("UPDATE entries SET status = 'downloading'", [])
            .unwrap();
        assert_eq!(
            bridge.read(|db| db.video.jobs_page(1, 0)).unwrap(),
            vec![entry]
        );
        tx.commit().unwrap();
        assert_eq!(
            bridge.read(|db| db.video.jobs_page(1, 0)).unwrap()[0].status,
            "downloading"
        );
    }

    #[test]
    fn bridge_reader_is_query_only_and_interrupts_at_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video.sqlite");
        let _desktop = open_db(&path, VIDEO_MIGRATIONS).unwrap();
        let mut reader = open_reader(&path).unwrap();
        let query_only: bool = reader
            .pragma_query_value(None, "query_only", |row| row.get(0))
            .unwrap();
        assert!(query_only);
        // Turning off query_only still can't make the file handle writable.
        reader.pragma_update(None, "query_only", false).unwrap();
        let err = reader
            .execute_batch("CREATE TABLE bridge_write_test (x)")
            .unwrap_err();
        assert!(
            matches!(err, rusqlite::Error::SqliteFailure(code, _) if code.code == ErrorCode::ReadOnly)
        );

        set_deadline(&mut reader, Instant::now());
        let err: Error = reader.query_row(
            "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<10000) SELECT SUM(i) FROM n",
            [], |row| row.get::<_, i64>(0),
        ).unwrap_err().into();
        assert!(
            matches!(&err, Error::Db(rusqlite::Error::SqliteFailure(code, _)) if code.code == ErrorCode::OperationInterrupted)
        );
        assert!(is_retryable(&err));
        set_deadline(&mut reader, Instant::now() + QUERY_BUDGET);
        assert_eq!(
            reader
                .query_row("SELECT 1", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
}
