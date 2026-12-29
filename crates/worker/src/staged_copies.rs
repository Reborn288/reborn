//! Copies that «Subir» makes on this computer, and when they are removed.
//!
//! Most sources are streamed. Two are not, and leave whole videos in the data
//! folder: archives downloaded with the user's approval (`direct-downloads`,
//! with what was extracted from them) and what is extracted from a 7z the
//! user already had (`7z-extracted`).
//!
//! A copy stays while something needs it: it is being prepared, it is in a
//! list of the app, or an upload that has not succeeded reads it. After that
//! it is removed. One that nobody used since the app started (left by a
//! closed app) is only removed when it is older than [`UNUSED_FOR`], so a
//! restart does not throw away a download that was about to be uploaded.
//!
//! Only folders named like the copies made here are ever removed: never a
//! file of the user, nor anything else saved next to them.

use crate::local_upload::{LocalUploads, stored_sources};
use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Archives downloaded whole, one folder per download.
const DOWNLOADS: &str = "direct-downloads";
/// Members extracted from the user's own 7z, one folder per volume set.
const EXTRACTED: &str = "7z-extracted";
pub(crate) const DOWNLOAD_PREFIX: &str = "stage-";
pub(crate) const UNPACKING_PREFIX: &str = "unpacking-";
/// A copy already discarded: only its files are left to remove.
const DISCARDED_PREFIX: &str = "discarded-";

/// Age at which a copy left by a closed app is removed (as long as an
/// interrupted transfer keeps its checkpoint).
pub const UNUSED_FOR: Duration = Duration::from_secs(72 * 3600);

pub(crate) fn downloads_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(DOWNLOADS)
}

pub(crate) fn extracted_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(EXTRACTED)
}

/// Name of the folder with the members of one 7z set (a SHA-256).
pub(crate) fn is_set_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_copy_name(base: &str, name: &str) -> bool {
    match base {
        DOWNLOADS => name.starts_with(DOWNLOAD_PREFIX),
        _ => is_set_name(name) || name.starts_with(UNPACKING_PREFIX),
    }
}

/// The copy `path` belongs to: `path` itself or a folder above it.
pub(crate) fn copy_of(data_dir: &Path, path: &Path) -> Option<PathBuf> {
    [DOWNLOADS, EXTRACTED].into_iter().find_map(|base| {
        let dir = data_dir.join(base);
        let Some(Component::Normal(name)) = path.strip_prefix(&dir).ok()?.components().next()
        else {
            return None;
        };
        is_copy_name(base, name.to_str()?).then(|| dir.join(name))
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Use {
    /// Operations working with it right now.
    holds: usize,
    /// Nothing in it could be used yet (it waits for its password, or Reborn
    /// cannot open it): the user may still want the download.
    kept: bool,
    /// Changes with every hold, to notice one that came and went.
    turn: u64,
}

/// Copies used by this process. Paths are absolute, so one table serves every
/// context opened on them.
static USED: Mutex<BTreeMap<PathBuf, Use>> = Mutex::new(BTreeMap::new());

/// Keeps a copy while an operation works with it, until a list or an upload
/// has taken it over.
#[derive(Debug)]
pub struct CopyHold(PathBuf);

impl Drop for CopyHold {
    fn drop(&mut self) {
        if let Some(used) = USED.lock().unwrap().get_mut(&self.0) {
            used.holds = used.holds.saturating_sub(1);
        }
    }
}

/// Holds the copy `path` belongs to; `None` if it is not one.
pub(crate) fn hold(data_dir: &Path, path: &Path) -> Option<Arc<CopyHold>> {
    let copy = copy_of(data_dir, path)?;
    let mut used = USED.lock().unwrap();
    let entry = used.entry(copy.clone()).or_default();
    entry.holds += 1;
    entry.turn += 1;
    Some(Arc::new(CopyHold(copy)))
}

/// Removes the downloaded volumes of a 7z set once its members are extracted:
/// only the extracted files are uploaded. Volumes anywhere else are the
/// user's and stay.
pub(crate) fn remove_volumes(data_dir: &Path, volumes: &[PathBuf]) {
    let downloads = downloads_dir(data_dir);
    for volume in volumes {
        let downloaded = volume.parent().is_some_and(|folder| {
            folder.parent() == Some(&downloads) && copy_of(data_dir, folder).is_some()
        });
        if downloaded && let Err(error) = std::fs::remove_file(volume) {
            // It goes with the rest of the copy later.
            tracing::warn!(%error, "could not remove a 7z volume already extracted");
        }
    }
}

/// Whether the copy `path` stays although no list or upload has it yet.
pub(crate) fn set_kept(data_dir: &Path, path: &Path, kept: bool) {
    if let Some(copy) = copy_of(data_dir, path) {
        USED.lock().unwrap().entry(copy).or_default().kept = kept;
    }
}

/// Paths a list of the app is showing (it may block on the list's lock).
type ListedPaths = Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>;

/// Removes the copies nothing needs. It does nothing until the list of
/// «Subir» is known ([`Self::watch_list`]): without it, a copy waiting there
/// would look unused.
pub struct CopyCleaner {
    data_dir: PathBuf,
    uploads: Arc<LocalUploads>,
    lists: Mutex<Vec<ListedPaths>>,
    requested: AtomicBool,
    running: Mutex<()>,
}

impl CopyCleaner {
    pub(crate) fn new(data_dir: PathBuf, uploads: Arc<LocalUploads>) -> Arc<Self> {
        let this = Arc::new(Self {
            data_dir,
            uploads: Arc::clone(&uploads),
            lists: Mutex::default(),
            requested: AtomicBool::new(false),
            running: Mutex::new(()),
        });
        // Weak: this already keeps the uploads.
        let weak = Arc::downgrade(&this);
        uploads.set_on_released(Arc::new(move || {
            if let Some(this) = weak.upgrade() {
                this.request();
            }
        }));
        this
    }

    /// Adds a list whose files must stay, and removes what earlier sessions
    /// left behind.
    pub fn watch_list(self: &Arc<Self>, listed: impl Fn() -> Vec<PathBuf> + Send + Sync + 'static) {
        self.lists.lock().unwrap().push(Arc::new(listed));
        self.request();
    }

    /// Cleans soon, on a thread of its own: removing large files takes a
    /// while on a slow disk. Requests made before it starts are merged.
    pub fn request(self: &Arc<Self>) {
        if self.requested.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("copy-cleaner".into())
            .spawn(move || this.clean());
        if let Err(error) = spawned {
            self.requested.store(false, Ordering::Release);
            tracing::warn!(%error, "could not start removing unused copies");
        }
    }

    /// Removes the copies nothing needs. Blocking: not for async code.
    pub fn clean(&self) {
        self.clean_older_than(UNUSED_FOR);
    }

    fn clean_older_than(&self, unused_for: Duration) {
        let _running = self.running.lock().unwrap();
        // From here on, a new request needs another run.
        self.requested.store(false, Ordering::Release);
        let lists = self.lists.lock().unwrap().clone();
        if lists.is_empty() {
            return;
        }
        // A copy goes from an operation to a list and from there to the
        // uploads, each one taking it before the previous lets go. Looking
        // in that same order never misses one halfway.
        let (copies, mut discarded) = copies_on_disk(&self.data_dir);
        if !copies.is_empty() {
            let used = USED.lock().unwrap().clone();
            let copy_of = |path: &PathBuf| copy_of(&self.data_dir, path);
            let mut needed: HashSet<PathBuf> = lists
                .iter()
                .flat_map(|listed| listed())
                .filter_map(|path| copy_of(&path))
                .collect();
            let mut uploaded = HashSet::new();
            for (path, still) in self.uploads.sources() {
                if let Some(copy) = copy_of(&path) {
                    if still {
                        needed.insert(copy.clone());
                    }
                    uploaded.insert(copy);
                }
            }
            // The desktop app, the web interface and the CLI may share the
            // data folder, each with its own queue.
            match self.queued_elsewhere() {
                Ok(paths) => needed.extend(paths.iter().filter_map(copy_of)),
                Err(error) => {
                    tracing::warn!(%error, "unused copies stay: another upload queue cannot be read");
                    return;
                }
            }
            for copy in copies {
                let before = used.get(&copy);
                if needed.contains(&copy) {
                    // Remembered, to remove it as soon as it is let go.
                    USED.lock().unwrap().entry(copy).or_default();
                } else if before.is_some_and(|u| u.holds > 0 || u.kept) {
                    // Still being prepared, or waiting for the user.
                } else if before.is_some()
                    || uploaded.contains(&copy)
                    || is_older(&copy, unused_for)
                {
                    discarded.extend(discard(&copy, before));
                }
            }
        }
        for folder in discarded {
            match std::fs::remove_dir_all(&folder) {
                Ok(()) => tracing::info!("removed a copy «Subir» no longer needs"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                // Tried again next time.
                Err(error) => tracing::warn!(%error, "could not remove an unused copy"),
            }
        }
    }

    fn queued_elsewhere(&self) -> std::io::Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(&self.data_dir)? {
            let path = entry?.path();
            let queue = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("local_uploads") && name.ends_with(".json"));
            if queue && !self.uploads.is_stored_in(&path) {
                paths.extend(stored_sources(&path)?);
            }
        }
        Ok(paths)
    }
}

/// The copies on disk, and the ones already discarded.
fn copies_on_disk(data_dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut copies, mut discarded) = (Vec::new(), Vec::new());
    for base in [DOWNLOADS, EXTRACTED] {
        let Ok(entries) = std::fs::read_dir(data_dir.join(base)) else {
            continue;
        };
        for entry in entries.flatten() {
            // Not through links: those are not made here.
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with(DISCARDED_PREFIX) {
                discarded.push(entry.path());
            } else if is_copy_name(base, name) {
                copies.push(entry.path());
            }
        }
    }
    (copies, discarded)
}

/// Takes the copy away under another name, unless something started using it
/// since `before`. Renaming is immediate, so nobody finds it half removed.
fn discard(copy: &Path, before: Option<&Use>) -> Option<PathBuf> {
    let mut used = USED.lock().unwrap();
    if used.get(copy) != before {
        return None;
    }
    let name = copy.file_name()?.to_str()?;
    let discarded = copy.with_file_name(format!("{DISCARDED_PREFIX}{name}"));
    match std::fs::rename(copy, &discarded) {
        Ok(()) => {
            used.remove(copy);
            Some(discarded)
        }
        Err(error) => {
            // On Windows, a file of it is still open (a preview).
            tracing::debug!(%error, "an unused copy is still open");
            None
        }
    }
}

/// Nothing inside was written for `age`. Unknown dates count as recent.
pub(crate) fn is_older(copy: &Path, age: Duration) -> bool {
    fn newest(path: &Path) -> std::io::Result<SystemTime> {
        let meta = std::fs::symlink_metadata(path)?;
        let mut latest = meta.modified()?;
        if meta.is_dir() {
            for entry in std::fs::read_dir(path)? {
                latest = latest.max(newest(&entry?.path())?);
            }
        }
        Ok(latest)
    }
    newest(copy)
        .ok()
        .and_then(|written| written.elapsed().ok())
        .is_some_and(|elapsed| elapsed >= age)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    struct Env {
        dir: tempfile::TempDir,
        listed: Arc<Mutex<Vec<PathBuf>>>,
        cleaner: Arc<CopyCleaner>,
    }

    impl Env {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let cleaner = CopyCleaner::new(dir.path().to_path_buf(), Arc::default());
            let listed: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
            let paths = Arc::clone(&listed);
            // Not `watch_list`: these tests clean when they say so.
            cleaner
                .lists
                .lock()
                .unwrap()
                .push(Arc::new(move || paths.lock().unwrap().clone()));
            Self {
                dir,
                listed,
                cleaner,
            }
        }

        fn data(&self) -> &Path {
            self.dir.path()
        }

        fn add(&self, relative: &str) -> PathBuf {
            let folder = self.data().join(relative);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("video.mkv"), b"video").unwrap();
            folder
        }
    }

    #[test]
    fn paths_are_matched_to_the_copy_that_holds_them() {
        let data = Path::new("/data");
        let stage = data.join("direct-downloads/stage-a1");
        let set = data.join("7z-extracted").join(SET);
        for (path, copy) in [
            (stage.clone(), Some(&stage)),
            (stage.join("extracted").join(SET), Some(&stage)),
            (set.join("a/video.mkv"), Some(&set)),
            (data.join("direct-downloads"), None),
            (data.join("direct-downloads/mine/video.mkv"), None),
            (data.join("7z-extracted/mine"), None),
            (data.join("nzb/stage-a1"), None),
            (PathBuf::from("/home/user/stage-a1/video.mkv"), None),
        ] {
            assert_eq!(copy_of(data, &path).as_ref(), copy, "{}", path.display());
        }
    }

    #[test]
    fn a_copy_stays_while_it_is_held_or_listed() {
        let env = Env::new();
        let copy = env.add("direct-downloads/stage-a");
        let held = hold(env.data(), &copy.join("extracted")).unwrap();
        env.cleaner.clean();
        assert!(copy.exists(), "an operation works with it");

        env.listed.lock().unwrap().push(copy.join("video.mkv"));
        drop(held);
        env.cleaner.clean();
        assert!(copy.exists(), "it waits in the list");

        env.listed.lock().unwrap().clear();
        env.cleaner.clean();
        assert!(!copy.exists(), "taken out of the list");
        let base = env.data().join("direct-downloads");
        assert!(std::fs::read_dir(base).unwrap().next().is_none());
    }

    #[test]
    fn a_copy_waiting_for_the_user_stays() {
        let env = Env::new();
        let copy = env.add("direct-downloads/stage-a");
        drop(hold(env.data(), &copy));
        set_kept(env.data(), &copy, true);
        env.cleaner.clean();
        assert!(copy.exists());
        set_kept(env.data(), &copy, false);
        env.cleaner.clean();
        assert!(!copy.exists());
    }

    #[test]
    fn copies_of_a_closed_app_are_removed_once_old() {
        let env = Env::new();
        let copies = [
            env.add("direct-downloads/stage-a"),
            env.add(&format!("7z-extracted/{SET}")),
            env.add("7z-extracted/unpacking-b"),
        ];
        env.cleaner.clean();
        assert!(copies.iter().all(|c| c.exists()), "a restart keeps them");
        env.cleaner.clean_older_than(Duration::ZERO);
        assert!(copies.iter().all(|c| !c.exists()));
    }

    #[test]
    fn half_removed_copies_are_finished() {
        let env = Env::new();
        let folder = env.add("direct-downloads/discarded-stage-a");
        env.cleaner.clean();
        assert!(!folder.exists());
    }

    #[test]
    fn nothing_else_is_removed() {
        let env = Env::new();
        let others = [
            env.add("direct-downloads/my videos"),
            env.add("7z-extracted/my videos"),
            env.add("nzb/stage-a"),
        ];
        let file = env.data().join("direct-downloads/stage-file");
        std::fs::write(&file, b"x").unwrap();
        env.cleaner.clean_older_than(Duration::ZERO);
        assert!(others.iter().all(|c| c.join("video.mkv").exists()));
        assert!(file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        let env = Env::new();
        let outside = env.add("outside");
        std::fs::create_dir_all(env.data().join("direct-downloads")).unwrap();
        let link = env.data().join("direct-downloads/stage-link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let copy = env.add("direct-downloads/stage-a");
        std::os::unix::fs::symlink(&outside, copy.join("inside")).unwrap();
        env.cleaner.clean_older_than(Duration::ZERO);
        assert!(!copy.exists());
        assert!(link.exists());
        assert!(outside.join("video.mkv").exists());
    }

    #[test]
    fn nothing_is_removed_without_the_list_or_with_an_unreadable_queue() {
        let env = Env::new();
        let copy = env.add("direct-downloads/stage-a");
        let blind = CopyCleaner::new(env.data().to_path_buf(), Arc::default());
        blind.clean_older_than(Duration::ZERO);
        assert!(copy.exists());

        let queue = env.data().join("local_uploads-web.json");
        std::fs::write(&queue, b"not json").unwrap();
        env.cleaner.clean_older_than(Duration::ZERO);
        assert!(copy.exists());
        std::fs::write(&queue, b"[]").unwrap();
        env.cleaner.clean_older_than(Duration::ZERO);
        assert!(!copy.exists());
    }

    #[test]
    fn a_copy_taken_again_meanwhile_is_not_discarded() {
        let env = Env::new();
        let copy = env.add("direct-downloads/stage-a");
        drop(hold(env.data(), &copy));
        let before = USED.lock().unwrap().get(&copy).cloned();
        drop(hold(env.data(), &copy));
        assert_eq!(discard(&copy, before.as_ref()), None);
        assert!(copy.exists());
    }
}
