//! Temporary folders of PAR2 repairs. One can hold a whole film, and a program
//! that is killed does not delete it: the next start does.

use crate::staged_copies::is_older;
use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;

const PREFIX: &str = "reborn-par2-";
/// Locked while its folder is in use, also by another program on this machine.
const LOCK: &str = "lock";
/// Without a lock, of a version that made none: nothing repairs for so long.
const OLD: Duration = Duration::from_secs(7 * 24 * 3600);

/// A folder deleted when it is dropped.
pub(crate) struct RepairDir {
    /// Closed before the folder goes: Windows does not delete an open file.
    _lock: Option<File>,
    dir: TempDir,
}

impl RepairDir {
    pub(crate) fn new() -> std::io::Result<Self> {
        Self::new_in(&std::env::temp_dir())
    }

    fn new_in(base: &Path) -> std::io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(PREFIX);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir_in(base)?;
        // Some disks have no locks. Then only its age tells that it is left over.
        let _lock = lock(dir.path()).ok();
        Ok(Self { _lock, dir })
    }

    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }
}

/// It gets its name once it is locked: nobody finds one that can be taken.
fn lock(dir: &Path) -> std::io::Result<File> {
    let new = dir.join("lock.new");
    let file = File::create(&new)?;
    file.try_lock()?;
    std::fs::rename(new, dir.join(LOCK))?;
    Ok(file)
}

fn is_left_over(dir: &Path) -> bool {
    match File::open(dir.join(LOCK)) {
        Ok(file) => file.try_lock().is_ok(),
        Err(e) => e.kind() == ErrorKind::NotFound && is_older(dir, OLD),
    }
}

/// Deletes, once and without delaying the start, what ended programs left.
pub(crate) fn clean_soon() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(|| {
            // A command that ends at once has no time to clean.
            std::thread::sleep(Duration::from_secs(10));
            clean(&std::env::temp_dir());
        });
    });
}

fn clean(base: &Path) {
    for entry in std::fs::read_dir(base).into_iter().flatten().flatten() {
        // Not through links: those are not made here.
        let ours = entry.file_type().is_ok_and(|kind| kind.is_dir())
            && (entry.file_name().to_str()).is_some_and(|name| name.starts_with(PREFIX));
        if !ours || !is_left_over(&entry.path()) {
            continue;
        }
        match std::fs::remove_dir_all(entry.path()) {
            Ok(()) => tracing::info!("deleted the files of an unfinished repair"),
            Err(e) => tracing::warn!(error = %e, "files of an unfinished repair not deleted"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_deletes_only_what_no_program_uses() {
        let base = tempfile::tempdir().unwrap();
        let used = RepairDir::new_in(base.path()).unwrap();
        std::fs::write(used.path().join("data-0"), "film").unwrap();
        let folder = |name: &str, lock: bool| {
            let path = base.path().join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("data-0"), "film").unwrap();
            if lock {
                std::fs::write(path.join(LOCK), "").unwrap();
            }
            path
        };
        let killed = folder("reborn-par2-killed", true);
        let recent = folder("reborn-par2-recent", false);
        let other = folder("other", true);

        assert!(used.path().join(LOCK).exists());
        clean(base.path());
        assert!(used.path().join("data-0").exists(), "in use");
        assert!(!killed.exists());
        assert!(recent.exists() && other.exists());

        let path = used.path().to_owned();
        drop(used);
        assert!(!path.exists());
    }

    /// Only here can the date of a folder be changed without more code.
    #[cfg(unix)]
    #[test]
    fn without_a_lock_only_an_old_folder_is_left_over() {
        let base = tempfile::tempdir().unwrap();
        assert!(!is_left_over(base.path()));
        let before = std::time::SystemTime::now() - 2 * OLD;
        let folder = File::open(base.path()).unwrap();
        folder.set_modified(before).unwrap();
        assert!(is_left_over(base.path()));
    }
}
