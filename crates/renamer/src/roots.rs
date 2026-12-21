//! Upload folders («carpetas de subida»): where the web interface and the
//! CLI on a server may read files from. A path from the browser is resolved
//! (`..` and symbolic links included) and accepted only if it stays inside
//! one of the roots; without roots, no local path is accepted at all.

use serde::Serialize;
use std::path::{Component, Path, PathBuf};

pub type Res<T> = Result<T, String>;

/// Most entries `browse` returns for one folder.
pub const MAX_ENTRIES: usize = 5000;

#[derive(Clone, Debug, Default)]
pub struct UploadRoots {
    roots: Vec<PathBuf>,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// Absolute (resolved) path, to send back in `up_add_*`/`mr_scan`.
    pub path: String,
    pub dir: bool,
    pub size: u64,
}

#[derive(Serialize, Debug)]
pub struct Listing {
    /// The folder listed; `None` for the list of roots.
    pub path: Option<String>,
    /// Its parent when it is inside a root (not for a root itself).
    pub parent: Option<String>,
    pub entries: Vec<Entry>,
    /// More entries than [`MAX_ENTRIES`] were left out.
    pub truncated: bool,
}

impl UploadRoots {
    /// Roots that exist, resolved; the others are left out (and logged).
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut out: Vec<PathBuf> = Vec::new();
        for root in roots {
            match std::fs::canonicalize(&root) {
                Ok(r) if r.is_dir() => {
                    if !out.contains(&r) {
                        out.push(r);
                    }
                }
                _ => tracing::warn!(root = %root.display(), "upload folder not found, ignored"),
            }
        }
        Self { roots: out }
    }

    /// `REBORN_UPLOAD_DIRS` (separated like `PATH`) if set, else `configured`.
    pub fn from_env_or(configured: &[PathBuf]) -> Self {
        match std::env::var_os("REBORN_UPLOAD_DIRS") {
            Some(v) if !v.is_empty() => Self::new(std::env::split_paths(&v)),
            _ => Self::new(configured.iter().cloned()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The resolved `path` if it is inside a root, else `path_outside_upload_folders`.
    pub fn resolve(&self, path: &str) -> Res<PathBuf> {
        let p = Path::new(path);
        if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err("invalid_path".into());
        }
        let real = std::fs::canonicalize(p).map_err(|_| "path_not_found".to_string())?;
        if self.roots.iter().any(|r| real.starts_with(r)) {
            Ok(real)
        } else {
            Err("path_outside_upload_folders".into())
        }
    }

    pub fn resolve_all(&self, paths: &[String]) -> Res<Vec<String>> {
        paths
            .iter()
            .map(|p| self.resolve(p).map(|r| r.to_string_lossy().into_owned()))
            .collect()
    }

    /// The roots (`path: None`) or the content of a folder inside one.
    /// Hidden entries (`.name`) are left out; symbolic links that leave the
    /// roots are left out too.
    pub fn browse(&self, path: Option<&str>) -> Res<Listing> {
        let Some(path) = path.filter(|p| !p.is_empty()) else {
            let entries = self
                .roots
                .iter()
                .map(|r| Entry {
                    name: r.to_string_lossy().into_owned(),
                    path: r.to_string_lossy().into_owned(),
                    dir: true,
                    size: 0,
                })
                .collect();
            return Ok(Listing {
                path: None,
                parent: None,
                entries,
                truncated: false,
            });
        };
        let dir = self.resolve(path)?;
        if !dir.is_dir() {
            return Err("not_a_folder".into());
        }
        let parent = (!self.roots.contains(&dir))
            .then(|| dir.parent().map(|p| p.to_string_lossy().into_owned()))
            .flatten();
        let mut entries = Vec::new();
        let mut truncated = false;
        let read = std::fs::read_dir(&dir).map_err(|_| "folder_unreadable".to_string())?;
        for e in read.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(real) = std::fs::canonicalize(e.path()) else {
                continue;
            };
            if !self.roots.iter().any(|r| real.starts_with(r)) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&real) else {
                continue;
            };
            if entries.len() == MAX_ENTRIES {
                truncated = true;
                break;
            }
            entries.push(Entry {
                name,
                path: real.to_string_lossy().into_owned(),
                dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
            });
        }
        entries.sort_by(|a, b| {
            b.dir
                .cmp(&a.dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(Listing {
            path: Some(dir.to_string_lossy().into_owned()),
            parent,
            entries,
            truncated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, tempfile::TempDir, UploadRoots) {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("Pelis")).unwrap();
        std::fs::write(root.path().join("Pelis/A.mkv"), b"abc").unwrap();
        std::fs::write(root.path().join(".oculto"), b"").unwrap();
        std::fs::write(outside.path().join("secreto.txt"), b"x").unwrap();
        let roots = UploadRoots::new([root.path().to_path_buf()]);
        (root, outside, roots)
    }

    #[test]
    fn paths_must_stay_inside_the_roots() {
        let (root, outside, roots) = setup();
        let inside = root.path().join("Pelis/A.mkv");
        assert!(roots.resolve(inside.to_str().unwrap()).is_ok());
        let out = outside.path().join("secreto.txt");
        assert_eq!(
            roots.resolve(out.to_str().unwrap()).unwrap_err(),
            "path_outside_upload_folders"
        );
        let dotdot = format!("{}/Pelis/../../x", root.path().display());
        assert_eq!(roots.resolve(&dotdot).unwrap_err(), "invalid_path");
        assert_eq!(roots.resolve("Pelis/A.mkv").unwrap_err(), "invalid_path");
        // The top of the disk: `/`, or `C:\\` on Windows.
        let top = outside.path().ancestors().last().unwrap();
        assert_eq!(
            roots.resolve(top.to_str().unwrap()).unwrap_err(),
            "path_outside_upload_folders"
        );
        assert!(
            UploadRoots::default()
                .resolve(inside.to_str().unwrap())
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_cannot_leave_the_roots() {
        let (root, outside, roots) = setup();
        let link = root.path().join("fuera");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        let through = link.join("secreto.txt");
        assert_eq!(
            roots.resolve(through.to_str().unwrap()).unwrap_err(),
            "path_outside_upload_folders"
        );
        let listing = roots.browse(Some(root.path().to_str().unwrap())).unwrap();
        assert!(listing.entries.iter().all(|e| e.name != "fuera"));
    }

    #[test]
    fn browse_lists_roots_then_folders() {
        let (root, _outside, roots) = setup();
        let top = roots.browse(None).unwrap();
        assert_eq!(top.entries.len(), 1);
        assert!(top.parent.is_none());
        let listing = roots.browse(Some(&top.entries[0].path)).unwrap();
        assert!(listing.parent.is_none());
        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Pelis"]);
        let pelis = roots.browse(Some(&listing.entries[0].path)).unwrap();
        assert_eq!(pelis.parent.as_deref(), Some(top.entries[0].path.as_str()));
        assert_eq!(pelis.entries[0].size, 3);
        assert!(!pelis.entries[0].dir);
        let file = root.path().join("Pelis/A.mkv");
        assert_eq!(
            roots.browse(Some(file.to_str().unwrap())).unwrap_err(),
            "not_a_folder"
        );
    }
}
