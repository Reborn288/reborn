//! Refuses debrid "advertising" files before any article is posted.
//!
//! When AllDebrid cannot serve a link it may answer with its own 10-second
//! advert instead of the file: a small, complete MP4 followed by zeros up to
//! the announced size. Between 2026-12-06 and 2026-12-16 hundreds of these
//! were posted as if they were the real film or episode. The guard looks at
//! the first raw bytes of the source (before any sanitising) and rejects:
//!
//! * the known advert, by the SHA-256 of its exact bytes, when what follows
//!   it is zeros; and
//! * any complete MP4 (`ftyp` … `moov`) that ends before the file does and is
//!   followed only by zeros. Real media is never padded with zeros after a
//!   finished container, so this also catches other adverts of the same kind.

use sha2::{Digest, Sha256};

/// Raw bytes kept from offset 0 to decide.
pub const HEAD_BYTES: usize = 256 * 1024;

/// Zero bytes that must follow the MP4 before the generic rule decides, when
/// the file does not end first.
const MIN_ZERO_TAIL: usize = 4096;

/// Known adverts: `(length, lowercase hex SHA-256)` of the MP4 itself.
pub const KNOWN_ADS: &[(usize, &str)] = &[(
    155_153,
    "7fe963c5d3c3454a98043ffd788085cf08e5fad73af0305df06d5d9fbebf6a11",
)];

/// Collects the first [`HEAD_BYTES`] raw bytes of a file read from offset 0.
#[derive(Debug, Default)]
pub struct HeadGuard {
    head: Vec<u8>,
    checked: bool,
}

impl HeadGuard {
    pub fn new() -> Self {
        Self {
            head: Vec::with_capacity(HEAD_BYTES),
            checked: false,
        }
    }

    /// Feeds raw source bytes starting at `offset`.
    pub fn push(&mut self, offset: u64, data: &[u8]) {
        if self.checked || offset != self.head.len() as u64 {
            return;
        }
        let take = (HEAD_BYTES - self.head.len()).min(data.len());
        self.head.extend_from_slice(&data[..take]);
    }

    /// Decides once, the first time it is called; later calls return `None`.
    /// Returns why the file is an advert, or `None` if it is not (or there
    /// are not enough bytes to tell, which never blocks a real file).
    pub fn check_once(&mut self, file_size: u64) -> Option<String> {
        if self.checked {
            return None;
        }
        self.checked = true;
        let verdict = detect(&self.head, file_size, KNOWN_ADS);
        self.head = Vec::new();
        verdict
    }
}

/// See the module docs. `head` is the start of a file of `file_size` bytes.
pub fn detect(head: &[u8], file_size: u64, known: &[(usize, &str)]) -> Option<String> {
    let whole_file = head.len() as u64 >= file_size;
    for &(len, sha) in known {
        if head.len() < len || file_size < len as u64 {
            continue;
        }
        let tail = &head[len..];
        let enough = whole_file || tail.len() >= MIN_ZERO_TAIL;
        if enough
            && is_zero(tail)
            && data_encoding::HEXLOWER.encode(&Sha256::digest(&head[..len])) == sha
        {
            return Some(format!(
                "ALLDEBRID_AD: the download is a known {len}-byte advert followed by zeros, not the file"
            ));
        }
    }
    let end = complete_mp4_end(head)?;
    let tail = &head[end..];
    let padded = end as u64 != file_size
        && is_zero(tail)
        && (tail.len() >= MIN_ZERO_TAIL || whole_file && !tail.is_empty());
    padded.then(|| {
        format!(
            "ALLDEBRID_AD: the download is a {end}-byte MP4 followed by zeros up to {file_size} bytes, not the file"
        )
    })
}

/// End offset of a complete MP4 at the start of `head`: top-level boxes from
/// an `ftyp`, including a `moov`, all inside `head`, up to the first byte that
/// is not a box. `None` if it is not that.
fn complete_mp4_end(head: &[u8]) -> Option<usize> {
    let mut pos = 0usize;
    let mut saw_moov = false;
    let mut first = true;
    while pos + 8 <= head.len() {
        let size32 = u32::from_be_bytes(head[pos..pos + 4].try_into().ok()?) as u64;
        let kind = &head[pos + 4..pos + 8];
        if !kind.iter().all(|b| b.is_ascii_alphanumeric() || *b == b' ') {
            break;
        }
        let (size, header) = match size32 {
            // Box to end of file, or a 64-bit size: not a small finished MP4.
            0 => return None,
            1 => {
                if pos + 16 > head.len() {
                    return None;
                }
                (
                    u64::from_be_bytes(head[pos + 8..pos + 16].try_into().ok()?),
                    16,
                )
            }
            s => (s, 8),
        };
        if size < header {
            return None;
        }
        if first && kind != b"ftyp" {
            return None;
        }
        first = false;
        if kind == b"moov" {
            saw_moov = true;
        }
        let end = (pos as u64).checked_add(size)?;
        if end > head.len() as u64 {
            // Runs past what we have: a real file, or too little to tell.
            return None;
        }
        pos = end as usize;
    }
    (!first && saw_moov).then_some(pos)
}

fn is_zero(b: &[u8]) -> bool {
    b.iter().all(|&x| x == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body_len: usize) -> Vec<u8> {
        let mut v = ((body_len + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend(std::iter::repeat_n(7u8, body_len));
        v
    }

    fn advert() -> Vec<u8> {
        let mut v = boxed(b"ftyp", 24);
        v.extend(boxed(b"free", 0));
        v.extend(boxed(b"mdat", 150_000));
        v.extend(boxed(b"moov", 3_877));
        v
    }

    fn padded(mp4: &[u8], size: usize) -> Vec<u8> {
        let mut v = mp4.to_vec();
        v.resize(size, 0);
        v
    }

    #[test]
    fn mp4_followed_by_zeros_is_an_advert() {
        let ad = advert();
        let file = padded(&ad, 20 * 1024 * 1024);
        let head = &file[..HEAD_BYTES];
        let why = detect(head, file.len() as u64, &[]).unwrap();
        assert!(why.starts_with("ALLDEBRID_AD"), "{why}");
        // The whole file is smaller than the head window.
        let small = padded(&ad, ad.len() + 100);
        assert!(detect(&small, small.len() as u64, &[]).is_some());
    }

    #[test]
    fn known_advert_is_matched_by_hash() {
        let ad = vec![42u8; 1000];
        let sha = data_encoding::HEXLOWER.encode(&Sha256::digest(&ad));
        let known = [(ad.len(), sha.as_str())];
        let file = padded(&ad, 50_000);
        assert!(detect(&file, 6_000_000_000, &known).is_some());
        // Same bytes but real data after them: not the advert.
        let mut real = file.clone();
        real[20_000] = 1;
        assert!(detect(&real, 6_000_000_000, &known).is_none());
    }

    #[test]
    fn real_files_pass() {
        // A real MP4 whose mdat runs past the head window.
        let mut real = boxed(b"ftyp", 24);
        let mut mdat = ((3_000_000_000u64 as u32).to_be_bytes()).to_vec();
        mdat.extend_from_slice(b"mdat");
        real.extend(mdat);
        real.resize(HEAD_BYTES, 9);
        assert!(detect(&real, 3_000_000_000, KNOWN_ADS).is_none());
        // A complete MP4 that is the whole file.
        let ad = advert();
        assert!(detect(&ad, ad.len() as u64, KNOWN_ADS).is_none());
        // An MP4 followed by more data that is not zeros.
        let mut more = padded(&ad, HEAD_BYTES);
        more[HEAD_BYTES - 1] = 5;
        assert!(detect(&more, 10_000_000, KNOWN_ADS).is_none());
        // Matroska.
        let mut mkv = vec![0x1A, 0x45, 0xDF, 0xA3];
        mkv.resize(HEAD_BYTES, 3);
        assert!(detect(&mkv, 5_000_000_000, KNOWN_ADS).is_none());
        // All zeros (no container at all) is not this guard's business.
        assert!(detect(&vec![0u8; HEAD_BYTES], 5_000_000_000, KNOWN_ADS).is_none());
        // Too few bytes to tell.
        assert!(detect(&ad[..1000], 5_000_000_000, KNOWN_ADS).is_none());
    }

    #[test]
    fn head_guard_collects_contiguous_bytes_and_decides_once() {
        let file = padded(&advert(), 1_000_000);
        let mut g = HeadGuard::new();
        for (i, chunk) in file.chunks(65_536).enumerate() {
            g.push((i * 65_536) as u64, chunk);
        }
        assert!(g.check_once(file.len() as u64).is_some());
        assert!(g.check_once(file.len() as u64).is_none());
    }
}
