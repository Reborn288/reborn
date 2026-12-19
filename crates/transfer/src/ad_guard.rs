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
//!
//! Since about 2026-12-06 AllDebrid also sends a second kind (826 posted by
//! 2026-12-19): a Matroska file whose header claims the length of the real
//! film and whose body is a 10-second advert cluster repeated up to the
//! announced size, with no zeros at all. Its header is unlike any real
//! release: the segment starts straight with `Info` (no `SeekHead`), muxing
//! and writing app are both `mkv` padded with spaces, there is no title, and
//! the first cluster starts within the first few KiB. [`detect`] rejects
//! that exact layout; a real `mkv`-muxed release (seen from some groups)
//! carries a `SeekHead` and fails the first test.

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
    if let Some(why) = looped_mkv_advert(head) {
        return Some(why);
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

/// Matroska element ids used below.
const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const CLUSTER: u32 = 0x1F43_B675;
const MUXING_APP: u32 = 0x4D80;
const WRITING_APP: u32 = 0x5741;
const TITLE: u32 = 0x7BA9;
const DOC_TYPE: u32 = 0x4282;
const VOID: u32 = 0xEC;
/// The advert's first cluster starts at about 0x1D0; real files that start
/// clusters this early also carry a `SeekHead`, which already rules them out.
const MAX_FIRST_CLUSTER: usize = 4096;

/// The looped Matroska advert described in the module docs, or `None`.
fn looped_mkv_advert(head: &[u8]) -> Option<String> {
    let (id, ebml_body, ebml_end) = element(head, 0)?;
    if id != EBML {
        return None;
    }
    let doc_type = children(&head[ebml_body..ebml_end])
        .find(|(id, _)| *id == DOC_TYPE)
        .map(|(_, v)| v)?;
    if doc_type != b"matroska" {
        return None;
    }
    // The segment's size may be "unknown" or past the head: only its header
    // matters here.
    let (id, pos) = element_header(head, ebml_end)?;
    if id != SEGMENT {
        return None;
    }
    let (id, info_body, info_end) = element(head, pos)?;
    if id != INFO {
        return None;
    }
    let mut muxing = None;
    let mut writing = None;
    for (id, value) in children(&head[info_body..info_end]) {
        match id {
            MUXING_APP => muxing = Some(value),
            WRITING_APP => writing = Some(value),
            TITLE => return None,
            _ => {}
        }
    }
    let is_mkv = |v: Option<&[u8]>| v.is_some_and(|v| v.trim_ascii_end() == b"mkv" && v.len() > 3);
    if !is_mkv(muxing) || !is_mkv(writing) {
        return None;
    }
    let (id, _, tracks_end) = element(head, info_end)?;
    if id != TRACKS {
        return None;
    }
    // Padding (`Void`) may sit between the tracks and the first cluster.
    let mut pos = tracks_end;
    let id = loop {
        if pos > MAX_FIRST_CLUSTER {
            return None;
        }
        match element(head, pos) {
            Some((VOID, _, end)) => pos = end,
            _ => break element_header(head, pos)?.0,
        }
    };
    (id == CLUSTER).then(|| {
        "ALLDEBRID_AD: the download is the debrid advert looped in a Matroska file, not the file"
            .to_string()
    })
}

/// EBML variable-length integer at `pos`: (value, length). `marker` keeps the
/// length bits, as element ids do.
fn vint(b: &[u8], pos: usize, marker: bool) -> Option<(u64, usize)> {
    let first = *b.get(pos)?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || pos + len > b.len() {
        return None;
    }
    let mut v = if marker {
        first as u64
    } else {
        (first as u64) & (0xFF >> len)
    };
    for &x in &b[pos + 1..pos + len] {
        v = (v << 8) | x as u64;
    }
    Some((v, len))
}

/// Id of the element at `pos` and where its body starts.
fn element_header(b: &[u8], pos: usize) -> Option<(u32, usize)> {
    let (id, il) = vint(b, pos, true)?;
    let (_, sl) = vint(b, pos + il, false)?;
    Some((u32::try_from(id).ok()?, pos + il + sl))
}

/// Element at `pos` that ends inside `b`: (id, body start, end).
fn element(b: &[u8], pos: usize) -> Option<(u32, usize, usize)> {
    let (id, il) = vint(b, pos, true)?;
    let (size, sl) = vint(b, pos + il, false)?;
    let body = pos + il + sl;
    let end = body.checked_add(usize::try_from(size).ok()?)?;
    (end <= b.len()).then_some((u32::try_from(id).ok()?, body, end))
}

/// Direct children of a master element's body, as (id, body), stopping at
/// the first one that does not fit.
fn children(body: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let mut pos = 0;
    std::iter::from_fn(move || {
        let (id, start, end) = element(body, pos)?;
        pos = end;
        Some((id, &body[start..end]))
    })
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

    /// First 0x1D8 bytes of a real looped advert (posted 2026-12-19 as
    /// «En el corazón de la bestia»), with its first cluster header.
    const LOOPED_HEAD: &str = concat!(
        "1a45dfa3a34286810142f7810142f2810442f381084282886d6174726f736b61",
        "428781044285810218538067010000019b10514c1549a966c32ad7b1830f4240",
        "4d808c6d6b7620202020202020202057418c6d6b7620202020202020202073a4",
        "90763f264bab021d47031b8fc62f5ecd1a4489884157f4d0000000001654ae6b",
        "40a7aeedd7810173c5889b91125fc09e54229c810022b59c83756e64868f565f",
        "4d504547342f49534f2f41564383810123e38384027bc86b63a2ac0164001fff",
        "e1001b6764001facd9405005ba6a021a0c800000030080015f90078c18cb0100",
        "0668ebe08cb22ce088b0820500ba8202d0aeb6d7810273c588dd2ad3adf85964",
        "789c810022b59c83756e648685415f41414383810263a2821190e18db58840e7",
        "7000000000009f8102ec01000000000000a5",
    );

    fn looped_advert(size: usize) -> Vec<u8> {
        let mut v = data_encoding::HEXLOWER
            .decode(LOOPED_HEAD.as_bytes())
            .unwrap();
        // The rest of the Void, then the cluster at 0x1D7 and its data.
        v.resize(0x1D7, 0);
        v.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x01, 0, 0, 0, 0, 0x57, 0x79, 0x3A]);
        v.extend((0..size.saturating_sub(v.len())).map(|i| (i * 7 + 3) as u8));
        v
    }

    #[test]
    fn looped_matroska_advert_is_rejected() {
        let file = looped_advert(HEAD_BYTES);
        let why = detect(&file, 6_896_505_216, KNOWN_ADS).unwrap();
        assert!(why.starts_with("ALLDEBRID_AD"), "{why}");
    }

    #[test]
    fn real_mkv_muxed_releases_pass() {
        let ad = looped_advert(HEAD_BYTES);
        // A release from a group that also writes `mkv` as the muxing app,
        // but with a SeekHead before Info: here the Info id is changed into
        // a SeekHead, as in theirs.
        let mut seek = ad.clone();
        let i = seek
            .windows(4)
            .position(|w| w == [0x15, 0x49, 0xA9, 0x66])
            .unwrap();
        seek[i..i + 4].copy_from_slice(&[0x11, 0x4D, 0x9B, 0x74]);
        assert!(detect(&seek, 6_896_505_216, KNOWN_ADS).is_none());
        // A different muxing app.
        let mut lavf = ad.clone();
        let i = lavf.windows(3).position(|w| w == b"mkv").unwrap();
        lavf[i..i + 3].copy_from_slice(b"Lav");
        assert!(detect(&lavf, 6_896_505_216, KNOWN_ADS).is_none());
        // Too few bytes to read the header.
        assert!(detect(&ad[..64], 6_896_505_216, KNOWN_ADS).is_none());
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
