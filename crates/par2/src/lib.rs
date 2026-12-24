//! Streaming PAR 2.0 encoder and disk-backed recovery for `reborn`.
//!
//! Generates 100% standard PAR 2.0 index (`.par2`) and exponential recovery
//! volumes (`.volXX+YY.par2`) in a single streaming pass with **zero disk I/O**
//! and strictly bounded RAM ([`Par2Config::max_ram_bytes`], auto-sized to the
//! machine when not configured explicitly).
//!
//! Uses runtime-dispatched SIMD $GF(2^{16})$ multiplication (`AVX2`/`SSSE3`/
//! `NEON` with portable scalar fallback), cache tiling, and a persistent
//! task pool where MD5/CRC32 hashing runs in parallel with the GF work.
//! Recovery works on private scratch copies using bounded-size stripes.

pub mod encoder;
pub mod gf16;
pub mod md5;
pub mod packet;
pub mod ram;
pub mod repair;
pub mod repair_packets;

pub use encoder::{
    DEFAULT_MAX_RAM_BYTES, DEFAULT_REDUNDANCY_PERCENT, MIN_MAX_RAM_BYTES, Par2Config, Par2Plan,
    StreamingPar2,
};
pub use packet::Par2Volume;
pub use ram::{
    AUTO_RAM_MAX_BYTES, AUTO_RAM_MIN_BYTES, AUTO_RAM_RAISED_MAX_BYTES, AUTO_RAM_SERVER_MAX_BYTES,
    auto_ram_bytes, auto_ram_bytes_for, default_ram_bytes, detect_total_ram, release_freed_ram,
};
pub use repair::{RepairError, repair_files};

/// `true` for PAR2 file names (`.par2`, any case): such inputs are already
/// recovery data and never get a PAR2 set of their own.
pub fn is_par2_name(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("par2"))
}
