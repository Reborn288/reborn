//! Volume names: which files make a set, and in which order.

/// Kind of a set of volumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetKind {
    /// RAR volumes: `name.part01.rar`…, or `name.rar`, `name.r00`…
    Rar,
    /// Plain pieces of one file: `movie.mkv.001`, `movie.mkv.002`…
    Split,
    /// Single-file ZIP archive.
    Zip,
}

/// Files of one set, in volume order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeSet {
    pub kind: SetKind,
    /// Common name: `name` of `name.part01.rar`; for a split, the joined
    /// file (`movie.mkv`).
    pub name: String,
    /// Ids of the volumes, in order.
    pub volumes: Vec<usize>,
    /// No volume missing at the start or in between (a missing last volume
    /// only shows when the archive is read).
    pub complete: bool,
}

/// A standalone 7z archive or a numbered 7z volume set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SevenZipSet {
    pub name: String,
    pub volumes: Vec<usize>,
    pub complete: bool,
}

/// Whether a name is a `.7z` archive or a numbered `.7z.001` volume.
pub fn is_seven_zip_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".7z")
        || lower
            .rsplit_once(".7z.")
            .is_some_and(|(_, n)| digits(n).is_some())
}

/// Groups standalone and numbered 7z archives, preserving standalone and
/// multipart archives as separate sets even when their bases match.
pub fn group_seven_zip(files: &[(usize, String)]) -> Vec<SevenZipSet> {
    type Group = (String, bool, Vec<(u32, usize)>);
    let mut groups: Vec<Group> = Vec::new();
    for (id, name) in files {
        let lower = name.to_ascii_lowercase();
        let (base, n, multipart) = if lower.ends_with(".7z") {
            (name.clone(), 1, false)
        } else if let Some((base, suffix)) = lower.rsplit_once(".7z.") {
            let Some(n) = digits(suffix) else { continue };
            (name[..base.len() + 3].to_string(), n, true)
        } else {
            continue;
        };
        match groups
            .iter_mut()
            .find(|(b, m, _)| b.eq_ignore_ascii_case(&base) && *m == multipart)
        {
            Some((_, _, volumes)) => volumes.push((n, *id)),
            None => groups.push((base, multipart, vec![(n, *id)])),
        }
    }
    groups
        .into_iter()
        .map(|(name, multipart, mut v)| {
            v.sort();
            let complete = if multipart {
                v.first().is_some_and(|(n, _)| *n == 1)
                    && v.windows(2).all(|pair| pair[0].0 + 1 == pair[1].0)
            } else {
                v.len() == 1
            };
            SevenZipSet {
                name,
                volumes: v.into_iter().map(|(_, id)| id).collect(),
                complete,
            }
        })
        .collect()
}

const ARCHIVE_EXTENSIONS: &[&str] = &["rar", "7z", "zip", "tar", "gz", "xz", "bz2"];

fn digits(s: &str) -> Option<u32> {
    (!s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

/// `(kind, set name, volume number)`: the number is the order inside the
/// set, starting at 1 for `.part1.rar`, `.rar` (and `.r00` next) and `.001`.
fn parse(name: &str) -> Option<(SetKind, String, u32)> {
    let lower = name.to_ascii_lowercase();
    let (stem, ext) = lower.rsplit_once('.')?;
    let base_len = stem.len();
    if ext == "zip" {
        return Some((SetKind::Zip, name[..base_len].to_string(), 1));
    }
    if ext == "rar" {
        if let Some((pre, part)) = stem.rsplit_once(".part")
            && let Some(n) = digits(part)
            && !pre.is_empty()
        {
            return Some((SetKind::Rar, name[..pre.len()].to_string(), n));
        }
        return Some((SetKind::Rar, name[..base_len].to_string(), 1));
    }
    if ext.len() == 3
        && matches!(ext.as_bytes()[0], b'r' | b's')
        && let Some(n) = digits(&ext[1..])
    {
        let first = if ext.starts_with('r') { 2 } else { 102 };
        return Some((SetKind::Rar, name[..base_len].to_string(), first + n));
    }
    if ext.len() == 3
        && let Some(n) = digits(ext)
        && let Some((_, inner)) = stem.rsplit_once('.')
        && !inner.is_empty()
        && !ARCHIVE_EXTENSIONS.contains(&inner)
    {
        return Some((SetKind::Split, name[..base_len].to_string(), n));
    }
    None
}

/// True if `name` is a volume this reader can join (see [`group_volumes`]).
pub fn is_volume_name(name: &str) -> bool {
    parse(name).is_some()
}

/// Groups volume names into sets. `files` are `(id, name)`; ids are handed
/// back in [`VolumeSet::volumes`]. Names that are not volumes are ignored.
pub fn group_volumes(files: &[(usize, String)]) -> Vec<VolumeSet> {
    // (kind, name, [(volume number, id)])
    type Found = (SetKind, String, Vec<(u32, usize)>);
    let mut sets: Vec<Found> = Vec::new();
    for (id, name) in files {
        let Some((kind, base, n)) = parse(name) else {
            continue;
        };
        let key = base.to_lowercase();
        match sets
            .iter_mut()
            .find(|(k, b, _)| *k == kind && b.to_lowercase() == key)
        {
            Some((_, _, v)) => v.push((n, *id)),
            None => sets.push((kind, base, vec![(n, *id)])),
        }
    }
    sets.into_iter()
        .map(|(kind, name, mut v)| {
            v.sort();
            let first = match kind {
                SetKind::Split => v.first().map_or(1, |(n, _)| (*n).min(1)),
                SetKind::Rar | SetKind::Zip => 1,
            };
            let complete = v
                .iter()
                .enumerate()
                .all(|(i, (n, _))| *n == first + i as u32);
            VolumeSet {
                kind,
                name,
                volumes: v.into_iter().map(|(_, id)| id).collect(),
                complete,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<(usize, String)> {
        list.iter()
            .enumerate()
            .map(|(i, n)| (i, n.to_string()))
            .collect()
    }

    #[test]
    fn groups_new_style_parts_in_order() {
        let sets = group_volumes(&names(&[
            "Pxz.part003.rar",
            "Pxz.part001.rar",
            "Pxz.part002.rar",
            "Pxz.par2",
            "Pxz.vol00+01.par2",
        ]));
        assert_eq!(
            sets,
            vec![VolumeSet {
                kind: SetKind::Rar,
                name: "Pxz".into(),
                volumes: vec![1, 2, 0],
                complete: true,
            }]
        );
    }

    #[test]
    fn groups_old_style_and_splits() {
        let sets = group_volumes(&names(&[
            "Movie.r01",
            "Movie.rar",
            "Movie.r00",
            "Show.mkv.002",
            "Show.mkv.001",
            "Other.7z.001",
        ]));
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[0].kind, SetKind::Rar);
        assert_eq!(sets[0].volumes, vec![1, 2, 0]);
        assert!(sets[0].complete);
        assert_eq!(sets[1].kind, SetKind::Split);
        assert_eq!(sets[1].name, "Show.mkv");
        assert_eq!(sets[1].volumes, vec![4, 3]);
    }

    #[test]
    fn a_gap_makes_the_set_incomplete() {
        let sets = group_volumes(&names(&["a.part1.rar", "a.part3.rar"]));
        assert!(!sets[0].complete);
        let sets = group_volumes(&names(&["b.part2.rar"]));
        assert!(!sets[0].complete);
        assert!(!is_volume_name("movie.mkv"));
        assert!(is_volume_name("movie.S01"));
    }

    #[test]
    fn groups_single_zip_archives() {
        let sets = group_volumes(&names(&["Pack.ZIP", "Pack.z01", "Other.zip.001"]));
        assert_eq!(
            sets,
            vec![VolumeSet {
                kind: SetKind::Zip,
                name: "Pack".into(),
                volumes: vec![0],
                complete: true,
            }]
        );
    }

    #[test]
    fn groups_seven_zip_sets_separately_and_checks_gaps_duplicates() {
        let sets = group_seven_zip(&names(&[
            "Pack.7z.003",
            "Pack.7z",
            "Pack.7z.001",
            "Pack.7z.001",
            "Late.7z.002",
        ]));
        assert_eq!(sets[0].name, "Pack.7z");
        assert_eq!(sets[0].volumes, vec![2, 3, 0]);
        assert!(!sets[0].complete);
        assert_eq!(sets[1].volumes, vec![1]);
        assert!(sets[1].complete);
        assert_eq!(sets[2].volumes, vec![4]);
        assert!(!sets[2].complete);
        assert!(is_seven_zip_name("Pack.7Z.0001"));
        assert!(!is_seven_zip_name("Pack.7z.12345"));
    }
}
