//! Bounded extraction from local 7z volumes, without a joined archive on disk.

use reborn_rar::RarError;
use sevenz_rust2::{ArchiveReader, Error, Password};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

const MAX_INPUT: u64 = 64 * 1024 * 1024 * 1024;
const MAX_OUTPUT: u64 = 128 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 5000;
const MAX_MEMORY_KB: usize = 256 * 1024;
const MAX_HEADER: u64 = 16 * 1024 * 1024;
const SIGNATURE: &[u8; 6] = b"7z\xbc\xaf\x27\x1c";

struct VolumeReader {
    paths: Vec<PathBuf>,
    starts: Vec<u64>,
    len: u64,
    position: u64,
    file: Option<(usize, File)>,
}

impl VolumeReader {
    fn open(paths: &[PathBuf]) -> Result<Self, RarError> {
        let mut starts = Vec::new();
        let mut len = 0u64;
        for path in paths {
            let size = fs::metadata(path).map_err(volume_error)?.len();
            if size == 0 {
                return Err(RarError::MissingVolume);
            }
            starts.push(len);
            len = len
                .checked_add(size)
                .filter(|&size| size <= MAX_INPUT)
                .ok_or_else(|| RarError::Unsupported("7z input size limit exceeded".into()))?;
        }
        Ok(Self {
            paths: paths.to_vec(),
            starts,
            len,
            position: 0,
            file: None,
        })
    }

    fn check_header(&mut self, split: bool) -> Result<(), RarError> {
        let mut header = [0; 32];
        self.read_exact(&mut header)
            .map_err(|error| match error.kind() {
                io::ErrorKind::UnexpectedEof if split => RarError::MissingVolume,
                io::ErrorKind::UnexpectedEof => {
                    RarError::Corrupt("truncated 7z start header".into())
                }
                _ => volume_error(error),
            })?;
        let crc = u32::from_le_bytes(header[8..12].try_into().unwrap());
        if !header.starts_with(SIGNATURE) || crc32fast::hash(&header[12..]) != crc {
            return Err(RarError::Corrupt(
                "invalid 7z signature or start header".into(),
            ));
        }
        let offset = u64::from_le_bytes(header[12..20].try_into().unwrap());
        let size = u64::from_le_bytes(header[20..28].try_into().unwrap());
        if size > MAX_HEADER {
            return Err(RarError::Unsupported(
                "7z header size limit exceeded".into(),
            ));
        }
        if offset
            .checked_add(size)
            .and_then(|n| n.checked_add(32))
            .is_none_or(|end| end > self.len)
        {
            return Err(if split {
                RarError::MissingVolume
            } else {
                RarError::Corrupt("7z header outside archive".into())
            });
        }
        self.rewind().map_err(volume_error)
    }
}

impl Read for VolumeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.position >= self.len {
            return Ok(0);
        }
        let i = self.starts.partition_point(|&start| start <= self.position) - 1;
        let remaining = self.starts.get(i + 1).copied().unwrap_or(self.len) - self.position;
        let limit = remaining.min(out.len() as u64) as usize;
        if self.file.as_ref().is_none_or(|(index, _)| *index != i) {
            self.file = Some((i, File::open(&self.paths[i])?));
        }
        let (_, file) = self.file.as_mut().expect("volume is open");
        file.seek(SeekFrom::Start(self.position - self.starts[i]))?;
        let read = file.read(&mut out[..limit])?;
        if read == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for VolumeReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.position.checked_add_signed(n),
        };
        self.position = position.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.position)
    }
}

fn volume_error(error: io::Error) -> RarError {
    if matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof
    ) {
        RarError::MissingVolume
    } else {
        RarError::Corrupt("could not read 7z volume".into())
    }
}

fn decoder_error(error: Error) -> RarError {
    match error {
        Error::PasswordRequired => RarError::NeedsPassword,
        Error::MaybeBadPassword(_) => RarError::WrongPassword,
        Error::UnsupportedCompressionMethod(_)
        | Error::Unsupported(_)
        | Error::MaxMemLimited { .. } => {
            RarError::Unsupported("unsupported 7z method or decoder limits exceeded".into())
        }
        Error::Io(error, _) => RarError::Corrupt(error.to_string()),
        _ => RarError::Corrupt("invalid or damaged 7z archive".into()),
    }
}

fn entry_path(name: &str) -> io::Result<PathBuf> {
    let normalized = name.replace('\\', "/");
    let bad_path = || io::Error::new(io::ErrorKind::InvalidData, "unsafe 7z path");
    let mut relative = PathBuf::new();
    for component in Path::new(&normalized).components() {
        let Component::Normal(part) = component else {
            return Err(bad_path());
        };
        let part = part.to_str().ok_or_else(bad_path)?;
        if part.len() > 255 || !crate::direct_download::portable_name(part) {
            return Err(bad_path());
        }
        relative.push(part);
    }
    let depth = relative.components().count();
    if !(1..=7).contains(&depth) {
        return Err(bad_path());
    }
    Ok(relative)
}

/// The caller owns an empty private output directory and discards it on error.
pub(crate) fn extract(
    volumes: &[PathBuf],
    output: &Path,
    password: Option<&str>,
    keep: impl Fn(&str) -> bool,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<PathBuf>, RarError> {
    let mut source = VolumeReader::open(volumes)?;
    let split = volumes.len() > 1
        || volumes
            .first()
            .and_then(|path| path.extension())
            .is_some_and(|ext| !ext.eq_ignore_ascii_case("7z"));
    source.check_header(split)?;
    let password = password.map(Password::from).unwrap_or_else(Password::empty);
    let mut archive = ArchiveReader::new_with_memory_limit(
        BufReader::with_capacity(256 * 1024, source),
        password,
        MAX_MEMORY_KB,
    )
    .map_err(decoder_error)?;
    archive.set_thread_count(1);
    let entries = &archive.archive().files;
    if entries.len() > MAX_ENTRIES
        || entries
            .iter()
            .try_fold(0u64, |total, entry| total.checked_add(entry.size()))
            .is_none_or(|size| size > MAX_OUTPUT)
    {
        return Err(RarError::Unsupported(
            "7z extraction limits exceeded".into(),
        ));
    }
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    let mut buffer = vec![0u8; 128 * 1024];
    archive
        .for_each_entries(|entry, input| {
            let relative = entry_path(entry.name())?;
            // Unix file type occupies the upper attribute bits in 7z. On Windows
            // skip reparse points. We only ever create regular files ourselves.
            let attributes = entry.windows_attributes();
            let unix_type = (attributes >> 16) & 0o170000;
            let write_file = entry.has_stream()
                && !entry.is_directory()
                && !entry.is_anti_item()
                && matches!(unix_type, 0 | 0o100000)
                && attributes & 0x400 == 0
                && relative
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(&keep);
            let mut file = if write_file {
                if !seen.insert(relative.to_string_lossy().to_lowercase()) {
                    return Err(io::Error::other("colliding 7z member paths").into());
                }
                let path = output.join(relative);
                fs::create_dir_all(path.parent().expect("relative file under output"))?;
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
                paths.push(path);
                Some(file)
            } else {
                None
            };
            let mut left = entry.size();
            loop {
                if cancelled() {
                    return Err(io::Error::other("cancelled 7z extraction").into());
                }
                let read = input.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                left = left
                    .checked_sub(read as u64)
                    .ok_or_else(|| io::Error::other("7z member exceeds its declared size"))?;
                if let Some(file) = &mut file {
                    file.write_all(&buffer[..read])?;
                }
            }
            if left != 0 {
                return Err(io::Error::other("7z member ended early").into());
            }
            Ok(true)
        })
        .map_err(decoder_error)?;
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sevenz_rust2::{
        ArchiveEntry, ArchiveWriter, EncoderMethod, encoder_options::AesEncoderOptions,
    };

    #[test]
    fn encrypted_archive_can_be_reopened_with_its_password() {
        let dir = tempfile::tempdir().unwrap();
        let volume = dir.path().join("Travel.7z");
        let password = "test archive password";
        let content = b"example video bytes";
        let mut writer = ArchiveWriter::new(File::create(&volume).unwrap()).unwrap();
        writer.set_content_methods(vec![
            AesEncoderOptions::new(Password::from(password)).into(),
            EncoderMethod::LZMA2.into(),
        ]);
        writer
            .push_archive_entry(
                ArchiveEntry::new_file("Season/Episode.mkv"),
                Some(content.as_slice()),
            )
            .unwrap();
        writer.finish().unwrap();
        let extract_with = |password| {
            let output = tempfile::tempdir().unwrap();
            extract(
                std::slice::from_ref(&volume),
                output.path(),
                password,
                |_| true,
                || false,
            )
            .map(|files| fs::read(&files[0]).unwrap())
        };
        assert!(matches!(extract_with(None), Err(RarError::NeedsPassword)));
        assert!(matches!(
            extract_with(Some("wrong")),
            Err(RarError::WrongPassword)
        ));
        assert_eq!(extract_with(Some(password)).unwrap(), content);
    }

    #[test]
    fn rejects_paths_that_escape_or_cannot_be_written_portably() {
        for name in [
            "/outside.mkv",
            "../outside.mkv",
            "folder\\..\\outside.mkv",
            "C:\\outside.mkv",
            "folder/NUL.mkv",
        ] {
            assert!(entry_path(name).is_err(), "{name}");
        }
        assert_eq!(
            entry_path("Season\\Episode.mkv").unwrap(),
            Path::new("Season").join("Episode.mkv")
        );
    }
}
