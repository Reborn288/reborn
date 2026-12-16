//! Reads and verifies PAR 2.0 packets from complete or sparse recovery files.

use crate::{gf16::MAX_INPUT_SLICES, md5::Md5};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"PAR2\0PKT";
const MAIN: &[u8; 16] = b"PAR 2.0\0Main\0\0\0\0";
const DESC: &[u8; 16] = b"PAR 2.0\0FileDesc";
const IFSC: &[u8; 16] = b"PAR 2.0\0IFSC\0\0\0\0";
const RECOVERY: &[u8; 16] = b"PAR 2.0\0RecvSlic";
const HEADER: u64 = 64;
const MAX_SLICE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FILES: usize = 1024;
const MAX_SETS: usize = 32;
const MAX_METADATA: usize = 16 * 1024 * 1024;
const MAX_RECOVERY: usize = 4096;
type Id = [u8; 16];

#[derive(Debug, thiserror::Error)]
pub enum RepairPacketError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0}")]
    Invalid(&'static str),
}

#[derive(Clone, Debug)]
pub struct RepairFile {
    pub name: String,
    pub size: u64,
    pub hash_full: Id,
    pub hash_16k: Id,
    pub checksums: Vec<(Id, u32)>,
}

#[derive(Clone, Debug)]
pub struct RecoveryBlock {
    pub exponent: u32,
    pub path: PathBuf,
    pub offset: u64,
}

#[derive(Clone, Debug)]
pub struct RecoverySet {
    pub slice_size: u64,
    /// Protected files in Main packet order, which determines the GF16 input indices.
    pub files: Vec<RepairFile>,
    pub recovery: Vec<RecoveryBlock>,
}

#[derive(Default)]
struct Packets {
    main: Option<(u64, Vec<Id>)>,
    descriptions: BTreeMap<Id, RepairFile>,
    checksums: BTreeMap<Id, Vec<(Id, u32)>>,
    recovery: BTreeMap<(u32, u64), RecoveryBlock>,
}

pub fn read_recovery_sets(paths: &[PathBuf]) -> Result<Vec<RecoverySet>, RepairPacketError> {
    let mut sets = BTreeMap::<Id, Packets>::new();
    let mut metadata = 0;
    for path in paths {
        read_packets(path, &mut sets, &mut metadata)?;
    }
    Ok(sets.into_values().filter_map(Packets::finish).collect())
}

fn find_magic(file: &mut File, start: u64, buffer: &mut [u8]) -> io::Result<Option<u64>> {
    let mut offset = start;
    loop {
        file.seek(SeekFrom::Start(offset))?;
        let len = file.read(buffer)?;
        if let Some(position) = buffer[..len]
            .windows(MAGIC.len())
            .position(|bytes| bytes == MAGIC)
        {
            return Ok(Some(offset + position as u64));
        }
        if len < MAGIC.len() {
            return Ok(None);
        }
        offset += (len - (MAGIC.len() - 1)) as u64;
    }
}

fn read_packets(
    path: &Path,
    sets: &mut BTreeMap<Id, Packets>,
    metadata: &mut usize,
) -> Result<(), RepairPacketError> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut next = 0;
    while let Some(start) = find_magic(&mut file, next, &mut buffer)? {
        if size - start < HEADER {
            break;
        }
        file.seek(SeekFrom::Start(start))?;
        let mut header = [0u8; HEADER as usize];
        file.read_exact(&mut header)?;
        let len = u64_le(&header[8..16]);
        next = start + 1;
        if len < HEADER || !len.is_multiple_of(4) || len > size - start {
            continue;
        }
        let set_id: Id = header[32..48].try_into().unwrap();
        let kind: &[u8; 16] = header[48..64].try_into().unwrap();
        let body_len = len - HEADER;
        let valid_size = match kind {
            MAIN => (12..=12 + (MAX_FILES * 16) as u64).contains(&body_len),
            DESC => (56..=4152).contains(&body_len),
            IFSC => (16..=16 + (MAX_INPUT_SLICES * 20) as u64).contains(&body_len),
            RECOVERY => (8..=MAX_SLICE_BYTES + 4).contains(&body_len),
            _ => false,
        };
        if !valid_size {
            continue;
        }
        let mut hash = Md5::new();
        hash.update(&header[32..]);
        let mut body = Vec::new();
        if kind == RECOVERY {
            body.resize(4, 0);
            file.read_exact(&mut body)?;
            hash.update(&body);
            let mut left = body_len - 4;
            while left > 0 {
                let take = left.min(buffer.len() as u64) as usize;
                file.read_exact(&mut buffer[..take])?;
                hash.update(&buffer[..take]);
                left -= take as u64;
            }
        } else {
            body.resize(body_len as usize, 0);
            file.read_exact(&mut body)?;
            hash.update(&body);
        }
        if hash.finalize() != header[16..32] {
            continue;
        }
        next = start + len;
        if !sets.contains_key(&set_id) && sets.len() >= MAX_SETS {
            return Err(RepairPacketError::Invalid("too many PAR2 recovery sets"));
        }
        let packets = sets.entry(set_id).or_default();
        let added = match kind {
            MAIN => packets.add_main(set_id, &body),
            DESC => packets.add_description(&body)?,
            IFSC => packets.add_checksums(&body)?,
            _ => {
                let exponent = u32_le(&body);
                if exponent < 65_535 && packets.recovery.len() < MAX_RECOVERY {
                    packets
                        .recovery
                        .entry((exponent, body_len - 4))
                        .or_insert_with(|| RecoveryBlock {
                            exponent,
                            path: path.to_owned(),
                            offset: start + HEADER + 4,
                        });
                }
                false
            }
        };
        if added {
            *metadata += body.len();
            if *metadata > MAX_METADATA {
                return Err(RepairPacketError::Invalid("too much PAR2 metadata"));
            }
        }
    }
    Ok(())
}

impl Packets {
    fn add_main(&mut self, set_id: Id, body: &[u8]) -> bool {
        if self.main.is_some()
            || Md5::digest(body) != set_id
            || !(body.len() - 12).is_multiple_of(16)
        {
            return false;
        }
        let slice_size = u64_le(&body[..8]);
        let protected_count = u32_le(&body[8..12]) as usize;
        if slice_size == 0
            || !slice_size.is_multiple_of(4)
            || slice_size > MAX_SLICE_BYTES
            || protected_count == 0
            || protected_count > (body.len() - 12) / 16
        {
            return false;
        }
        let ids: Vec<Id> = body[12..]
            .as_chunks::<16>()
            .0
            .iter()
            .take(protected_count)
            .copied()
            .collect();
        if ids.iter().collect::<HashSet<_>>().len() != protected_count {
            return false;
        }
        self.main = Some((slice_size, ids));
        true
    }

    fn add_description(&mut self, body: &[u8]) -> Result<bool, RepairPacketError> {
        let id = body[..16].try_into().unwrap();
        if self.descriptions.contains_key(&id) {
            return Ok(false);
        }
        if self.descriptions.len() >= MAX_FILES {
            return Err(RepairPacketError::Invalid("too many PAR2 files"));
        }
        let name_end = body.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        if name_end <= 56 || Md5::digest(&body[32..name_end]) != id {
            return Ok(false);
        }
        let name = String::from_utf8_lossy(&body[56..name_end]).into_owned();
        if name.chars().any(char::is_control) {
            return Ok(false);
        }
        self.descriptions.insert(
            id,
            RepairFile {
                name,
                size: u64_le(&body[48..56]),
                hash_full: body[16..32].try_into().unwrap(),
                hash_16k: body[32..48].try_into().unwrap(),
                checksums: Vec::new(),
            },
        );
        Ok(true)
    }

    fn add_checksums(&mut self, body: &[u8]) -> Result<bool, RepairPacketError> {
        let id = body[..16].try_into().unwrap();
        if self.checksums.contains_key(&id) || !(body.len() - 16).is_multiple_of(20) {
            return Ok(false);
        }
        if self.checksums.len() >= MAX_FILES {
            return Err(RepairPacketError::Invalid("too many PAR2 checksum packets"));
        }
        self.checksums.insert(
            id,
            body[16..]
                .as_chunks::<20>()
                .0
                .iter()
                .map(|row| (row[..16].try_into().unwrap(), u32_le(&row[16..])))
                .collect(),
        );
        Ok(true)
    }

    fn finish(mut self) -> Option<RecoverySet> {
        let (slice_size, ids) = self.main?;
        let mut files = Vec::with_capacity(ids.len());
        let mut slices = 0u64;
        for id in ids {
            let mut file = self.descriptions.remove(&id)?;
            let count = file.size.div_ceil(slice_size);
            slices = slices.checked_add(count)?;
            if slices > MAX_INPUT_SLICES as u64 {
                return None;
            }
            file.checksums = self.checksums.remove(&id).unwrap_or_default();
            if file.checksums.len() as u64 != count {
                return None;
            }
            files.push(file);
        }
        let recovery = self
            .recovery
            .into_iter()
            .filter(|((_, length), _)| *length == slice_size)
            .map(|(_, block)| block)
            .collect();
        Some(RecoverySet {
            slice_size,
            files,
            recovery,
        })
    }
}

fn u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap())
}

fn u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}
