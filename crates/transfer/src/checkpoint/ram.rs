//! The checkpoint database, kept in RAM with a copy on disk (D49).
//!
//! On a slow or shared disk, writing the progress of each article could stop
//! an upload for seconds. The worker therefore reads and writes a SQLite
//! database in memory; a thread of its own copies it to `checkpoints.db`
//! every [`COPY_INTERVAL`], shortly after a file or job ends, and on exit.
//! A power cut loses what was noted since the last copy: those articles are
//! posted again under new Message-IDs, never a wrong NZB.
//!
//! Only one process may own the copy (`checkpoints.lock`): two of them would
//! overwrite each other's notes. A second Reborn on the same data folder
//! works on `checkpoints-2.db`, on disk, and the next owner takes it in.

use super::{StoreError, prepare};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often the database is copied to disk while it changes.
const COPY_INTERVAL: Duration = Duration::from_secs(300);
/// A finished file or job is copied without waiting for [`COPY_INTERVAL`],
/// but never more often than this (many small files would rewrite it all the
/// time).
const COPY_MIN_GAP: Duration = Duration::from_secs(30);
/// How long to wait for a Reborn that is closing (an update restarts it).
const OWNER_WAIT: Duration = Duration::from_secs(3);
/// Largest database kept in RAM: an eighth of the machine's, between these
/// two. 100 GB uploaded take about 50 MB. A bigger one stays on disk.
const RAM_MIN_BYTES: u64 = 64 * 1024 * 1024;
const RAM_MAX_BYTES: u64 = 512 * 1024 * 1024;

fn ram_limit() -> u64 {
    reborn_par2::detect_total_ram()
        .map_or(RAM_MIN_BYTES, |total| total / 8)
        .clamp(RAM_MIN_BYTES, RAM_MAX_BYTES)
}

/// Databases open in this process, so that every context on one data folder
/// (the service opens another on each settings change) shares the same one.
static OPEN: Mutex<Option<HashMap<PathBuf, Weak<Db>>>> = Mutex::new(None);

/// Copies every database in RAM to disk now. For the ways out of the process
/// that run no destructors: restarting into an update, a window toolkit that
/// exits by itself, powering the computer off.
pub fn flush_all() {
    let open: Vec<Arc<Db>> = OPEN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .flat_map(|m| m.values().filter_map(Weak::upgrade))
        .collect();
    for db in open {
        db.core.save();
    }
}

/// One checkpoint database: on disk, or in RAM with its copy.
pub(super) struct Db {
    core: Arc<Core>,
    saver: Mutex<Option<JoinHandle<()>>>,
}

struct Core {
    /// `None` until first used: a command that only reads settings must not
    /// take the lock from the worker about to start.
    conn: Mutex<Option<Connection>>,
    /// `None`: a plain database, on disk or a test's in-memory one.
    copy: Option<DiskCopy>,
}

struct DiskCopy {
    path: PathBuf,
    limit: u64,
    /// The connection is the one in RAM (and not the file itself).
    in_ram: AtomicBool,
    /// `total_changes()` of the last copy.
    saved: AtomicU64,
    /// One copy at a time; also keeps them in order.
    saving: Mutex<()>,
    /// Held while this process uses the database.
    locks: Mutex<Vec<File>>,
    saver: Mutex<SaverState>,
    wake: Condvar,
}

#[derive(Default)]
struct SaverState {
    stop: bool,
    asked: bool,
}

/// The locked connection.
pub(super) struct ConnGuard<'a>(MutexGuard<'a, Option<Connection>>);

impl Deref for ConnGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.0.as_ref().expect("loaded by Db::lock")
    }
}

impl DerefMut for ConnGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        self.0.as_mut().expect("loaded by Db::lock")
    }
}

impl Db {
    pub(super) fn plain(conn: Connection) -> Arc<Self> {
        Arc::new(Self {
            core: Arc::new(Core {
                conn: Mutex::new(Some(conn)),
                copy: None,
            }),
            saver: Mutex::new(None),
        })
    }

    pub(super) fn in_ram(path: &Path) -> Arc<Self> {
        Self::in_ram_up_to(path, ram_limit())
    }

    pub(super) fn in_ram_up_to(path: &Path, limit: u64) -> Arc<Self> {
        let path = match (path.parent().map(Path::canonicalize), path.file_name()) {
            (Some(Ok(dir)), Some(name)) => dir.join(name),
            _ => path.to_path_buf(),
        };
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        let open = open.get_or_insert_default();
        if let Some(db) = open.get(&path).and_then(Weak::upgrade) {
            return db;
        }
        let db = Arc::new(Self {
            core: Arc::new(Core {
                conn: Mutex::new(None),
                copy: Some(DiskCopy {
                    path: path.clone(),
                    limit,
                    in_ram: AtomicBool::new(false),
                    saved: AtomicU64::new(0),
                    saving: Mutex::new(()),
                    locks: Mutex::new(Vec::new()),
                    saver: Mutex::default(),
                    wake: Condvar::new(),
                }),
            }),
            saver: Mutex::new(None),
        });
        open.retain(|_, db| db.strong_count() > 0);
        open.insert(path, Arc::downgrade(&db));
        db
    }

    pub(super) fn lock(&self) -> ConnGuard<'_> {
        let mut guard = self.core.conn.lock().unwrap();
        if guard.is_none()
            && let Some(copy) = &self.core.copy
        {
            let conn = copy.load();
            copy.saved.store(conn.total_changes(), Ordering::Release);
            *guard = Some(conn);
            if copy.in_ram.load(Ordering::Acquire) {
                let core = Arc::clone(&self.core);
                match std::thread::Builder::new()
                    .name("checkpoint-copy".into())
                    .spawn(move || core.copy_until_stopped())
                {
                    Ok(t) => *self.saver.lock().unwrap() = Some(t),
                    Err(e) => {
                        tracing::warn!(error = %e, "checkpoints are only copied to disk on exit");
                    }
                }
            }
        }
        ConnGuard(guard)
    }

    /// A file or job ended: copy it soon.
    pub(super) fn copy_soon(&self) {
        if let Some(copy) = &self.core.copy {
            copy.saver
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .asked = true;
            copy.wake.notify_all();
        }
    }

    #[cfg(test)]
    pub(super) fn save(&self) {
        self.core.save();
    }

    #[cfg(test)]
    pub(super) fn is_in_ram(&self) -> bool {
        drop(self.lock());
        (self.core.copy.as_ref()).is_some_and(|c| c.in_ram.load(Ordering::Acquire))
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        let Some(copy) = &self.core.copy else { return };
        copy.saver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stop = true;
        copy.wake.notify_all();
        let saver = self
            .saver
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(t) = saver {
            let _ = t.join();
        }
        self.core.save();
    }
}

impl Core {
    fn copy_until_stopped(&self) {
        let Some(copy) = &self.copy else { return };
        let mut last = Instant::now();
        let mut state = copy.saver.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if state.stop {
                return;
            }
            let every = if state.asked {
                COPY_MIN_GAP
            } else {
                COPY_INTERVAL
            };
            let left = every.saturating_sub(last.elapsed());
            if !left.is_zero() {
                state = copy
                    .wake
                    .wait_timeout(state, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                continue;
            }
            state.asked = false;
            drop(state);
            self.save();
            last = Instant::now();
            state = copy.saver.lock().unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Copies the database to disk if it changed. Uploads only wait while it
    /// is duplicated in memory, never for the disk. A failure (disk full) is
    /// logged and tried again at the next turn: the upload goes on.
    fn save(&self) {
        let Some(copy) = &self.copy else { return };
        let _one = copy.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let (snapshot, changes) = {
            let mut guard = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(conn) = guard.as_mut() else { return };
            if !copy.in_ram.load(Ordering::Acquire) {
                return;
            }
            let changes = conn.total_changes();
            if changes == copy.saved.load(Ordering::Acquire) {
                return;
            }
            if db_bytes(conn).is_ok_and(|n| n > copy.limit) {
                match move_to_disk(conn, &copy.path) {
                    Ok(disk) => {
                        *conn = disk;
                        copy.in_ram.store(false, Ordering::Release);
                        tracing::info!("checkpoints are too big for RAM; using the disk");
                    }
                    Err(e) => tracing::warn!(error = %e, "could not copy the checkpoints to disk"),
                }
                return;
            }
            match duplicate(conn) {
                Ok(mem) => (mem, changes),
                Err(e) => {
                    tracing::warn!(error = %e, "could not copy the checkpoints");
                    return;
                }
            }
        };
        match write_copy(&snapshot, &copy.path) {
            Ok(()) => copy.saved.store(changes, Ordering::Release),
            Err(e) => tracing::warn!(error = %e, "could not copy the checkpoints to disk"),
        }
    }
}

impl DiskCopy {
    /// Opens the database. Never fails: without a usable copy the notes start
    /// empty, which costs uploading again what was unfinished.
    fn load(&self) -> Connection {
        let conn = match self.owner() {
            Owner::Us(lock) => {
                self.locks.lock().unwrap().push(lock);
                self.load_owned()
            }
            Owner::Other => self.load_second(),
            // e.g. a network folder without file locks
            Owner::Unknown(e) => {
                tracing::warn!(error = %e, "cannot lock the data folder; checkpoints stay on disk");
                open_disk(&self.path)
            }
        };
        conn.unwrap_or_else(|e| {
            tracing::error!(error = %e, "cannot open the checkpoints; progress will not be saved");
            empty()
        })
    }

    fn owner(&self) -> Owner {
        let start = Instant::now();
        loop {
            match try_lock(&lock_path(&self.path)) {
                Ok(lock) => return Owner::Us(lock),
                Err(TryLockError::WouldBlock) if start.elapsed() < OWNER_WAIT => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(TryLockError::WouldBlock) => return Owner::Other,
                Err(TryLockError::Error(e)) => return Owner::Unknown(e),
            }
        }
    }

    fn load_owned(&self) -> Result<Connection, StoreError> {
        let second = second_path(&self.path);
        // Another process may still be working on the second database.
        let second_lock = second
            .exists()
            .then(|| try_lock(&lock_path(&second)).ok())
            .flatten();
        let mut on_disk = std::fs::metadata(&self.path).is_ok_and(|m| m.len() > self.limit);
        let mut conn = if on_disk {
            open_disk(&self.path)?
        } else {
            match read_copy(&self.path) {
                Ok(mem) => mem,
                Err(e) if is_damage(&e) => {
                    tracing::error!(error = %e, "the saved checkpoints are damaged; starting empty");
                    set_aside(&self.path);
                    empty()
                }
                // Healthy but not ours alone: a version from before D49, which
                // knows no lock, is open on it. Share the file as it does.
                Err(e) => {
                    tracing::warn!(error = %e, "checkpoints stay on disk");
                    on_disk = true;
                    open_disk(&self.path)?
                }
            }
        };
        if second_lock.is_some() {
            let taken = open_disk(&second)
                .map(drop)
                .and_then(|()| absorb(&mut conn, &second));
            match taken {
                // Only forget it once its notes are safe on disk.
                Ok(()) if on_disk || write_copy(&conn, &self.path).is_ok() => remove_db(&second),
                Ok(()) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "could not read the second checkpoint database");
                    if is_damage(&e) {
                        set_aside(&second);
                    }
                }
            }
        }
        self.in_ram.store(!on_disk, Ordering::Release);
        Ok(conn)
    }

    /// Another Reborn owns the database: work on a second one, on disk, that
    /// starts with what the owner last copied.
    fn load_second(&self) -> Result<Connection, StoreError> {
        let second = second_path(&self.path);
        tracing::info!("another Reborn uses this data folder; keeping separate checkpoints");
        let lock = open_lock(&lock_path(&second)).and_then(|f| f.lock_shared().map(|()| f));
        match lock {
            Ok(lock) => self.locks.lock().unwrap().push(lock),
            Err(e) => return Err(StoreError::Corrupt(format!("checkpoint lock: {e}"))),
        }
        let mut conn = open_disk(&second)?;
        if self.path.exists()
            && let Err(e) = absorb(&mut conn, &self.path)
        {
            tracing::warn!(error = %e, "could not read the other Reborn's checkpoints");
        }
        Ok(conn)
    }
}

enum Owner {
    Us(File),
    Other,
    Unknown(io::Error),
}

fn lock_path(db: &Path) -> PathBuf {
    db.with_extension("lock")
}

fn second_path(db: &Path) -> PathBuf {
    db.with_file_name("checkpoints-2.db")
}

fn suffixed(db: &Path, suffix: &str) -> PathBuf {
    let mut p = db.as_os_str().to_owned();
    p.push(suffix);
    p.into()
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn try_lock(path: &Path) -> Result<File, TryLockError> {
    let f = open_lock(path).map_err(TryLockError::Error)?;
    f.try_lock()?;
    Ok(f)
}

fn empty() -> Connection {
    Connection::open_in_memory()
        .map_err(StoreError::from)
        .and_then(prepare)
        .expect("an empty in-memory database")
}

fn open_disk(path: &Path) -> Result<Connection, StoreError> {
    prepare(Connection::open(path)?)
}

fn db_bytes(conn: &Connection) -> rusqlite::Result<u64> {
    let pages: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    Ok((pages * size) as u64)
}

fn copy_all(from: &Connection, to: &mut Connection) -> Result<(), StoreError> {
    match Backup::new(from, to)?.step(-1)? {
        StepResult::Done => Ok(()),
        other => Err(StoreError::Conflict(format!("copy stopped: {other:?}"))),
    }
}

fn duplicate(conn: &Connection) -> Result<Connection, StoreError> {
    let mut mem = Connection::open_in_memory()?;
    copy_all(conn, &mut mem)?;
    Ok(mem)
}

/// Loads the copy on disk into memory; an empty database if there is none.
fn read_copy(path: &Path) -> Result<Connection, StoreError> {
    if !path.exists() {
        return Ok(empty());
    }
    let disk = Connection::open(path)?;
    disk.busy_timeout(Duration::from_secs(10))?;
    let check: String = disk.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(StoreError::Corrupt(check));
    }
    end_wal(&disk)?;
    let mem = duplicate(&disk)?;
    prepare(mem)
}

/// Versions before D49 work on the file with a WAL next to it. It must be
/// gone before the file is replaced, or SQLite would apply it to the new one.
/// Fails while such a version has the file open.
fn end_wal(disk: &Connection) -> Result<(), StoreError> {
    let mode: String = disk.query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))?;
    if mode.eq_ignore_ascii_case("delete") {
        Ok(())
    } else {
        Err(StoreError::Conflict(format!("journal mode is {mode}")))
    }
}

/// The file itself is broken, unlike one in use or a full disk.
fn is_damage(e: &StoreError) -> bool {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    match e {
        StoreError::Corrupt(_) => true,
        StoreError::Db(e) => matches!(e.sqlite_error_code(), Some(DatabaseCorrupt | NotADatabase)),
        _ => false,
    }
}

/// Replaces the copy on disk in one step: a cut leaves the old one or the new.
fn write_copy(conn: &Connection, path: &Path) -> Result<(), StoreError> {
    if suffixed(path, "-wal").exists() {
        end_wal(&Connection::open(path)?)?;
    }
    let tmp = suffixed(path, ".tmp");
    write_file(conn, &tmp)
        .and_then(|()| {
            std::fs::rename(&tmp, path)
                .map_err(|e| StoreError::Conflict(format!("checkpoint copy: {e}")))
        })
        .inspect_err(|_| {
            // Do not keep a full disk full.
            let _ = std::fs::remove_file(&tmp);
        })
}

fn write_file(conn: &Connection, tmp: &Path) -> Result<(), StoreError> {
    let io = |e: io::Error| StoreError::Conflict(format!("checkpoint copy: {e}"));
    if let Err(e) = std::fs::remove_file(tmp)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(io(e));
    }
    let mut out = Connection::open(tmp)?;
    // Nothing to roll back to: a half-written file is thrown away.
    out.query_row("PRAGMA journal_mode = OFF", [], |_| Ok(()))?;
    copy_all(conn, &mut out)?;
    out.close().map_err(|(_, e)| e)?;
    OpenOptions::new()
        .write(true)
        .open(tmp)
        .and_then(|f| f.sync_all())
        .map_err(io)
}

fn move_to_disk(conn: &Connection, path: &Path) -> Result<Connection, StoreError> {
    write_copy(conn, path)?;
    open_disk(path)
}

/// Takes from `other` the jobs `conn` does not have, or has older.
fn absorb(conn: &mut Connection, other: &Path) -> Result<(), StoreError> {
    conn.execute("ATTACH ?1 AS other", params![other.to_string_lossy()])?;
    let result = absorb_attached(conn);
    conn.execute_batch("DROP TABLE IF EXISTS temp.take; DETACH other;")?;
    result
}

fn absorb_attached(conn: &mut Connection) -> Result<(), StoreError> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "CREATE TEMP TABLE take AS
           SELECT o.job_id FROM other.files o GROUP BY o.job_id
           HAVING max(o.updated_at) > COALESCE(
             (SELECT max(m.updated_at) FROM main.files m WHERE m.job_id = o.job_id), -1);
         DELETE FROM main.segments WHERE file_id IN
           (SELECT file_id FROM main.files WHERE job_id IN (SELECT job_id FROM take));
         DELETE FROM main.orphan_segments WHERE file_id IN
           (SELECT file_id FROM main.files WHERE job_id IN (SELECT job_id FROM take));
         DELETE FROM main.par2_sets WHERE parent_file_id IN
           (SELECT file_id FROM main.files WHERE job_id IN (SELECT job_id FROM take));
         DELETE FROM main.files WHERE job_id IN (SELECT job_id FROM take);
         DELETE FROM main.job_identity WHERE job_id IN (SELECT job_id FROM take);
         DELETE FROM main.jobs_delivered WHERE job_id IN (SELECT job_id FROM take);
         INSERT INTO main.files SELECT * FROM other.files
           WHERE job_id IN (SELECT job_id FROM take);
         INSERT INTO main.segments SELECT * FROM other.segments WHERE file_id IN
           (SELECT file_id FROM other.files WHERE job_id IN (SELECT job_id FROM take));
         INSERT INTO main.orphan_segments SELECT * FROM other.orphan_segments WHERE file_id IN
           (SELECT file_id FROM other.files WHERE job_id IN (SELECT job_id FROM take));
         INSERT INTO main.par2_sets SELECT * FROM other.par2_sets WHERE parent_file_id IN
           (SELECT file_id FROM other.files WHERE job_id IN (SELECT job_id FROM take));
         INSERT INTO main.job_identity SELECT * FROM other.job_identity
           WHERE job_id IN (SELECT job_id FROM take);
         INSERT INTO main.jobs_delivered SELECT * FROM other.jobs_delivered
           WHERE job_id IN (SELECT job_id FROM take);",
    )?;
    tx.commit()?;
    Ok(())
}

fn with_journals(db: &Path) -> [PathBuf; 3] {
    [db.to_path_buf(), suffixed(db, "-wal"), suffixed(db, "-shm")]
}

fn remove_db(db: &Path) {
    for p in with_journals(db) {
        let _ = std::fs::remove_file(p);
    }
}

/// Keeps an unreadable database under another name instead of deleting it.
fn set_aside(db: &Path) {
    let bad = suffixed(db, ".bad");
    for (from, to) in with_journals(db).iter().zip(with_journals(&bad)) {
        let _ = std::fs::remove_file(&to);
        let _ = std::fs::rename(from, to);
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;

    /// `flush_all` holds every open database for a moment: the tests that
    /// look at what closing one does must not run at the same time.
    static FLUSHING: std::sync::RwLock<()> = std::sync::RwLock::new(());

    fn no_flush() -> std::sync::RwLockReadGuard<'static, ()> {
        FLUSHING.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn file(job: &str, file: &str) -> FileRecord {
        FileRecord {
            file_id: file.into(),
            job_id: job.into(),
            file_index: 0,
            original_name: "a.mkv".into(),
            original_path: vec![],
            publish_name: format!("{file}.bin"),
            size: 2000,
            segment_size: 1000,
            total_segments: 2,
            validators: None,
            confirmed_contiguous: 0,
            sha_state: None,
            crc_state: None,
            sha256: None,
            status: FileStatus::InProgress,
            resets: 0,
            sample_hash: None,
            media_info: None,
        }
    }

    fn seg(idx: u64, id: &str) -> SegmentRecord {
        SegmentRecord {
            idx,
            message_id: id.into(),
            offset: idx * 1000,
            len: 1000,
            crc32: 7,
            article_bytes: None,
            confirmed: false,
        }
    }

    fn start(s: &CheckpointStore, job: &str, id: &str) {
        s.job_identity(job, &PosterIdentity::random()).unwrap();
        s.get_or_create_file(&file(job, id)).unwrap();
        s.plan_segment(id, &seg(0, &format!("{id}-0@x"))).unwrap();
        s.confirm_segment(id, 0, 1100).unwrap();
    }

    fn db_in(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().canonicalize().unwrap().join("checkpoints.db")
    }

    #[test]
    fn lives_in_ram_and_is_on_disk_after_closing() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        {
            let s = CheckpointStore::open_in_ram(&p);
            assert!(!lock_path(&p).exists(), "untouched until first used");
            start(&s, "j1", "f1");
            assert!(s.db.is_in_ram());
            assert!(!p.exists(), "nothing is written while uploading");
        }
        assert!(!suffixed(&p, ".tmp").exists());
        let s = CheckpointStore::open_in_ram(&p);
        assert!(s.segment("f1", 0).unwrap().unwrap().confirmed);
        assert!(s.saved_job_identity("j1").unwrap().is_some());
    }

    /// What a power cut leaves: the last copy, usable, without what came after.
    #[test]
    fn a_cut_goes_back_to_the_last_copy() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        let s = CheckpointStore::open_in_ram(&p);
        start(&s, "j1", "f1");
        s.db.save();
        start(&s, "j2", "f2");
        let after_cut = tempfile::tempdir().unwrap();
        let q = db_in(&after_cut);
        std::fs::copy(&p, &q).unwrap();
        let t = CheckpointStore::open_in_ram(&q);
        assert!(t.segment("f1", 0).unwrap().unwrap().confirmed);
        assert!(t.file("f2").unwrap().is_none());
        start(&t, "j2", "f2");
    }

    #[test]
    fn contexts_of_one_process_share_the_database() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        let a = CheckpointStore::open_in_ram(&p);
        let b = CheckpointStore::open_in_ram(&p);
        start(&a, "j1", "f1");
        assert!(b.file("f1").unwrap().is_some());
        drop(a);
        assert!(!p.exists(), "still in use");
        drop(b);
        assert!(p.exists());
    }

    #[test]
    fn flush_all_copies_what_is_still_open() {
        let _alone = FLUSHING.write().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        let s = CheckpointStore::open_in_ram(&p);
        start(&s, "j1", "f1");
        flush_all();
        let disk = Connection::open(&p).unwrap();
        let n: i64 = disk
            .query_row("SELECT count(*) FROM segments", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    /// The database of 0.1.56 and before: on disk, with a WAL left by a crash.
    #[test]
    fn takes_over_a_database_with_a_pending_wal() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.db");
        let s = CheckpointStore::open(&old).unwrap();
        start(&s, "j1", "f1");
        let p = db_in(&dir);
        std::fs::copy(&old, &p).unwrap();
        std::fs::copy(suffixed(&old, "-wal"), suffixed(&p, "-wal")).unwrap();
        {
            let s = CheckpointStore::open_in_ram(&p);
            assert!(s.segment("f1", 0).unwrap().unwrap().confirmed);
            assert!(
                !suffixed(&p, "-wal").exists(),
                "or it would damage the copy"
            );
            start(&s, "j2", "f2");
        }
        // and the previous version can still open what is left
        let s = CheckpointStore::open(&p).unwrap();
        assert!(s.file("f1").unwrap().is_some());
        assert!(s.file("f2").unwrap().is_some());
    }

    #[test]
    fn a_damaged_copy_starts_empty_and_is_kept_aside() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        std::fs::write(&p, vec![0x5a; 20_000]).unwrap();
        {
            let s = CheckpointStore::open_in_ram(&p);
            assert!(s.file("f1").unwrap().is_none());
            start(&s, "j1", "f1");
        }
        assert_eq!(std::fs::read(suffixed(&p, ".bad")).unwrap().len(), 20_000);
        let s = CheckpointStore::open_in_ram(&p);
        assert!(s.file("f1").unwrap().is_some());
    }

    /// 0.1.56 and before know nothing of the lock.
    #[test]
    fn a_database_open_in_an_old_version_is_shared_not_set_aside() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        let old = CheckpointStore::open(&p).unwrap();
        start(&old, "j1", "f1");
        let s = CheckpointStore::open_in_ram(&p);
        assert!(!s.db.is_in_ram());
        assert!(s.file("f1").unwrap().is_some());
        start(&s, "j2", "f2");
        assert!(old.file("f2").unwrap().is_some());
        assert!(!suffixed(&p, ".bad").exists());
    }

    /// An old version that came later and was killed leaves its WAL behind.
    #[test]
    fn a_wal_left_by_an_old_version_never_reaches_the_new_copy() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        let s = CheckpointStore::open_in_ram(&p);
        start(&s, "j1", "f1");
        s.db.save();
        let old_dir = tempfile::tempdir().unwrap();
        let q = db_in(&old_dir);
        std::fs::copy(&p, &q).unwrap();
        let old = CheckpointStore::open(&q).unwrap();
        start(&old, "j9", "f9");
        std::fs::copy(suffixed(&q, "-wal"), suffixed(&p, "-wal")).unwrap();
        start(&s, "j2", "f2");
        s.db.save();
        assert!(!suffixed(&p, "-wal").exists());
        drop(s);
        let s = CheckpointStore::open_in_ram(&p);
        assert!(s.file("f1").unwrap().is_some());
        assert!(s.file("f2").unwrap().is_some());
        assert!(!suffixed(&p, ".bad").exists());
    }

    /// Uploading must go on when the copy cannot be written.
    #[test]
    fn a_failing_copy_does_not_stop_the_work() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        let s = CheckpointStore::open_in_ram(&p);
        start(&s, "j1", "f1");
        std::fs::create_dir(suffixed(&p, ".tmp")).unwrap();
        s.db.save();
        start(&s, "j2", "f2");
        assert!(!p.exists());
        std::fs::remove_dir(suffixed(&p, ".tmp")).unwrap();
        s.db.save();
        assert!(p.exists());
    }

    #[test]
    fn a_big_database_goes_on_on_disk() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        {
            let s = CheckpointStore {
                db: Db::in_ram_up_to(&p, 1),
            };
            start(&s, "j1", "f1");
            assert!(s.db.is_in_ram());
            s.db.save();
            assert!(!s.db.is_in_ram());
            start(&s, "j2", "f2");
        }
        let s = CheckpointStore {
            db: Db::in_ram_up_to(&p, 1),
        };
        assert!(!s.db.is_in_ram());
        assert!(s.file("f1").unwrap().is_some());
        assert!(s.file("f2").unwrap().is_some());
    }

    /// Two processes on one data folder: each keeps its notes, none is lost.
    #[test]
    fn a_second_reborn_keeps_its_own_notes_until_the_next_start() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        {
            let s = CheckpointStore::open_in_ram(&p);
            start(&s, "j1", "f1");
        }
        let owner = try_lock(&lock_path(&p)).unwrap();
        {
            let s = CheckpointStore::open_in_ram(&p);
            assert!(!s.db.is_in_ram());
            assert!(s.file("f1").unwrap().is_some(), "starts from the copy");
            s.plan_segment("f1", &seg(1, "f1-1@x")).unwrap();
            start(&s, "j2", "f2");
            // f1 went further here than in the owner's copy
            s.db.lock()
                .execute("UPDATE files SET updated_at = updated_at + 5", [])
                .unwrap();
        }
        assert!(second_path(&p).exists());
        drop(owner);
        let s = CheckpointStore::open_in_ram(&p);
        assert!(s.db.is_in_ram());
        assert_eq!(s.segments("f1").unwrap().len(), 2);
        assert!(s.segment("f2", 0).unwrap().unwrap().confirmed);
        assert!(s.saved_job_identity("j2").unwrap().is_some());
        assert!(!second_path(&p).exists());
        assert!(p.exists(), "copied before forgetting the second one");
    }

    #[test]
    fn a_finished_job_is_copied_by_itself() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        let s = CheckpointStore::open_in_ram(&p);
        start(&s, "j1", "f1");
        s.mark_job_delivered("j1", 1).unwrap();
        let copy = s.db.core.copy.as_ref().unwrap();
        assert!(copy.saver.lock().unwrap().asked);
    }

    /// Uploads keep writing while copies are made; every copy must be whole.
    #[test]
    fn copies_made_while_writing_are_consistent() {
        let _quiet = no_flush();
        let dir = tempfile::tempdir().unwrap();
        let p = db_in(&dir);
        let s = CheckpointStore::open_in_ram(&p);
        s.get_or_create_file(&file("j1", "f1")).unwrap();
        let writer = {
            let s = s.clone();
            std::thread::spawn(move || {
                for i in 0..4000 {
                    s.plan_segment("f1", &seg(i, &format!("{i}@x"))).unwrap();
                }
            })
        };
        while !writer.is_finished() {
            s.db.save();
            if p.exists() {
                let disk = Connection::open(&p).unwrap();
                let ok: String = disk
                    .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(ok, "ok");
            }
        }
        writer.join().unwrap();
        drop(s);
        let s = CheckpointStore::open_in_ram(&p);
        assert_eq!(s.segments("f1").unwrap().len(), 4000);
    }
}
