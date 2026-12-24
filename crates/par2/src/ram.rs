//! Host RAM detection for the automatic PAR2 memory budget.
//!
//! [`default_ram_bytes`] picks `clamp(total RAM / 16, 128 MiB, 1 GiB)` (never
//! more than a quarter of a machine below 512 MiB). That is the floor the
//! transfer engine starts from: [`auto_ram_bytes`] raises it, only while the
//! memory is actually free, so that big files still get the whole redundancy
//! (1 GiB only holds 5 % of a 20 GiB file).
//! /16 is safe because PAR2 recovery data is the only large allocation the
//! transfer engine makes besides `buffer_budget` (small segment buffers): the
//! engine encodes at most one file at a time, so even a small host has the
//! other 15/16 of RAM for the OS, buffers and GF worker threads.

use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Lower clamp of the automatic budget (also the fallback when the total RAM
/// cannot be detected).
pub const AUTO_RAM_MIN_BYTES: u64 = 128 * 1024 * 1024;
/// Upper clamp of the automatic budget.
pub const AUTO_RAM_MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// Share of the total RAM used when `max_ram_bytes` is auto.
pub const AUTO_RAM_DIVISOR: u64 = 16;
/// Most [`auto_ram_bytes`] ever takes: 5 % of a file of about 160 GiB.
pub const AUTO_RAM_RAISED_MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// The same on a server (5 % of about 120 GiB): it is often shared, and its
/// provider may limit the memory in ways this process cannot see.
pub const AUTO_RAM_SERVER_MAX_BYTES: u64 = 6 * 1024 * 1024 * 1024;
/// A machine with more RAM than this is taken for a server.
const SERVER_RAM_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Free memory never taken: past it the system starts swapping to disk.
const RAM_RESERVE_BYTES: u64 = 512 * 1024 * 1024;
/// The same under a container limit, where going past it kills the process.
#[cfg(target_os = "linux")]
const CONTAINER_RESERVE_BYTES: u64 = 1024 * 1024 * 1024;

/// Overridable total-system-RAM source (bytes), for tests: runtime input, so
/// `OnceLock` (not `LazyLock`) is the right cell here.
static TOTAL_RAM_SOURCE: OnceLock<fn() -> Option<u64>> = OnceLock::new();

/// Installs a total-RAM source; only the first call wins. Production code
/// leaves the default (`detect_total_ram`).
pub fn set_total_ram_source(source: fn() -> Option<u64>) -> bool {
    TOTAL_RAM_SOURCE.set(source).is_ok()
}

/// Detects the RAM this process may use.
/// - Linux: `/proc/meminfo` `MemTotal`, lowered to the tightest cgroup memory
///   limit of the process (containers, systemd `MemoryMax=`).
/// - Windows: physical memory via `GlobalMemoryStatusEx` (`kernel32`).
/// - macOS: physical memory via `sysctlbyname("hw.memsize")`.
/// - Other platforms (or a missing/unreadable source): `None`, and the caller
///   falls back to the 128 MiB lower clamp.
pub fn detect_total_ram() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let host = read_linux_memtotal()?;
        Some(read_linux_cgroup_limit().map_or(host, |limit| limit.min(host)))
    }
    #[cfg(target_os = "windows")]
    {
        read_windows_memory().map(|m| m.total)
    }
    #[cfg(target_os = "macos")]
    {
        read_macos_total_ram()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

#[cfg(target_os = "windows")]
struct WindowsMemory {
    total: u64,
    available: u64,
}

#[cfg(target_os = "windows")]
fn read_windows_memory() -> Option<WindowsMemory> {
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    const _: () = assert!(std::mem::size_of::<MemoryStatusEx>() == 64);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    // SAFETY: `status` is a valid stack-allocated `MEMORYSTATUSEX` with
    // `dw_length` set to its exact byte size as required by Win32.
    let ok = unsafe { GlobalMemoryStatusEx(&raw mut status) };
    (ok != 0 && status.ull_total_phys > 0).then_some(WindowsMemory {
        total: status.ull_total_phys,
        available: status.ull_avail_phys.min(status.ull_avail_page_file),
    })
}

#[cfg(target_os = "macos")]
fn read_macos_total_ram() -> Option<u64> {
    read_macos_sysctl::<u64>(c"hw.memsize").filter(|&total| total > 0)
}

/// An integer `sysctl` value of exactly the size of `T` (`u32` or `u64`).
#[cfg(target_os = "macos")]
fn read_macos_sysctl<T: Default + Copy>(name: &std::ffi::CStr) -> Option<T> {
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *const c_void,
            newlen: usize,
        ) -> c_int;
    }

    let mut value = T::default();
    let mut size = std::mem::size_of::<T>();
    // SAFETY: `name` is NUL-terminated, `value` is a writable integer whose
    // byte length is passed in `size`, and `newp` is null.
    let rc = unsafe {
        sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast::<c_void>(),
            &raw mut size,
            std::ptr::null(),
            0,
        )
    };
    (rc == 0 && size == std::mem::size_of::<T>()).then_some(value)
}

#[cfg(target_os = "linux")]
fn read_linux_memtotal() -> Option<u64> {
    read_linux_meminfo("MemTotal:")
}

#[cfg(target_os = "linux")]
fn read_linux_meminfo(key: &str) -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo.lines().find(|l| l.starts_with(key))?;
    let kib = line[key.len()..]
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(kib.saturating_mul(1024))
}

/// Names of the files of a memory cgroup.
#[cfg(target_os = "linux")]
struct CgroupFiles {
    limit: &'static str,
    usage: &'static str,
    cache: &'static str,
}

/// The memory limits over the process's cgroup and its ancestors, each with
/// its folder and file names (v2 `memory.max`, v1 `memory.limit_in_bytes`).
#[cfg(target_os = "linux")]
fn linux_cgroup_limits() -> Vec<(std::path::PathBuf, &'static CgroupFiles, u64)> {
    const V2: CgroupFiles = CgroupFiles {
        limit: "memory.max",
        usage: "memory.current",
        cache: "inactive_file ",
    };
    const V1: CgroupFiles = CgroupFiles {
        limit: "memory.limit_in_bytes",
        usage: "memory.usage_in_bytes",
        cache: "total_inactive_file ",
    };
    let cgroups = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let mut found = Vec::new();
    for line in cgroups.lines() {
        // "hierarchy-id:controllers:path"
        let mut parts = line.splitn(3, ':');
        let (Some(_), Some(controllers), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (root, files) = if controllers.is_empty() {
            ("/sys/fs/cgroup", &V2)
        } else if controllers.split(',').any(|c| c == "memory") {
            ("/sys/fs/cgroup/memory", &V1)
        } else {
            continue;
        };
        let mut dir = std::path::PathBuf::from(format!("{root}{path}"));
        loop {
            let raw = std::fs::read_to_string(dir.join(files.limit)).unwrap_or_default();
            if let Some(limit) = parse_cgroup_limit(&raw) {
                found.push((dir.clone(), files, limit));
            }
            if dir.as_os_str().len() <= root.len() || !dir.pop() {
                break;
            }
        }
    }
    found
}

/// Tightest memory limit. `None` when unlimited or unknown.
#[cfg(target_os = "linux")]
fn read_linux_cgroup_limit() -> Option<u64> {
    linux_cgroup_limits().iter().map(|(_, _, l)| *l).min()
}

/// What is left of the tightest limit; file cache counts as free. A limit
/// whose usage cannot be read leaves nothing (the floor is kept).
#[cfg(target_os = "linux")]
fn read_linux_cgroup_room() -> Option<u64> {
    let read = |dir: &std::path::Path, f| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
    linux_cgroup_limits()
        .iter()
        .map(|(dir, files, limit)| {
            cgroup_room(
                *limit,
                &read(dir, files.usage),
                &read(dir, "memory.stat"),
                files.cache,
            )
        })
        .min()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn cgroup_room(limit: u64, usage: &str, stat: &str, cache_key: &str) -> u64 {
    let Ok(used) = usage.trim().parse::<u64>() else {
        return 0;
    };
    let cache = stat
        .lines()
        .find_map(|l| l.strip_prefix(cache_key)?.trim().parse::<u64>().ok())
        .unwrap_or(0);
    limit.saturating_sub(used.saturating_sub(cache))
}

/// A cgroup memory limit file: `max` (v2) or a huge value (v1) means none.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_cgroup_limit(raw: &str) -> Option<u64> {
    let v = raw.trim().parse::<u64>().ok()?;
    (v > 0 && v < (1u64 << 60)).then_some(v)
}

/// Effective automatic PAR2 RAM budget for this host:
/// `clamp(total RAM / 16, 128 MiB, 1 GiB)`, or 128 MiB when the total RAM
/// cannot be detected.
pub fn default_ram_bytes() -> u64 {
    let total = TOTAL_RAM_SOURCE.get().copied().unwrap_or(detect_total_ram)();
    total.map(budget_for).unwrap_or(AUTO_RAM_MIN_BYTES)
}

/// The automatic budget for the file about to be encoded: at least
/// [`default_ram_bytes`], and up to all the free memory but a small reserve,
/// with a ceiling ([`AUTO_RAM_RAISED_MAX_BYTES`], lower on servers). It is
/// only a ceiling: a file takes what its redundancy needs, while it is being
/// uploaded. Call it once per file and keep the value: the PAR2 volumes of a
/// retry must be planned with the same one.
pub fn auto_ram_bytes() -> u64 {
    auto_ram_bytes_less(0)
}

fn auto_ram_bytes_less(promised: u64) -> u64 {
    let base = default_ram_bytes();
    // a test's own RAM source, or a 32-bit address space: nothing to raise
    if TOTAL_RAM_SOURCE.get().is_some() || cfg!(target_pointer_width = "32") {
        return base;
    }
    let (Some(host), Some(spare)) = (detect_host_ram(), detect_spare_ram()) else {
        return base;
    };
    let mut budget = raised_budget(base, host, spare.saturating_sub(promised));
    // the system may still refuse that much in one piece: then settle for less
    while budget > base {
        let mut probe = Vec::<u8>::new();
        if probe.try_reserve_exact(budget as usize).is_ok() {
            std::hint::black_box(&probe);
            break;
        }
        budget = (budget / 2).max(base);
    }
    budget
}

/// [`auto_ram_bytes`] for a file whose recovery data takes about `needed`
/// bytes. Files that start together would all see the same free memory: what
/// was just promised to another one is not offered again until it has had
/// time to show as used.
pub fn auto_ram_bytes_for(needed: u64) -> u64 {
    const SETTLES: Duration = Duration::from_secs(60);
    static PROMISED: Mutex<Vec<(Instant, u64)>> = Mutex::new(Vec::new());
    let mut promised = PROMISED.lock().unwrap_or_else(PoisonError::into_inner);
    promised.retain(|(at, _)| at.elapsed() < SETTLES);
    let taken = promised.iter().map(|(_, bytes)| bytes).sum::<u64>();
    let budget = auto_ram_bytes_less(taken);
    promised.push((Instant::now(), needed.min(budget)));
    budget
}

/// `spare`: free memory without the reserve.
fn raised_budget(base: u64, host: u64, spare: u64) -> u64 {
    let most = if host > SERVER_RAM_BYTES {
        AUTO_RAM_SERVER_MAX_BYTES
    } else {
        AUTO_RAM_RAISED_MAX_BYTES
    };
    spare.min(most).max(base)
}

/// RAM of the whole machine, even inside a limited container.
fn detect_host_ram() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        read_linux_memtotal()
    }
    #[cfg(not(target_os = "linux"))]
    {
        detect_total_ram()
    }
}

/// Gives the memory of the recovery data back to the system once a file is
/// done. glibc keeps freed blocks for itself (1.5 GB per worker seen on a
/// server); the other allocators return them on their own.
pub fn release_freed_ram() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: a thread-safe glibc call that takes no pointers and only
        // returns unused pages.
        unsafe {
            malloc_trim(0);
        }
    }
}

/// Memory that can be taken now without swapping, less the reserve. `None`
/// when unknown. Under a cgroup limit (a container or a service with one),
/// what is left of it.
fn detect_spare_ram() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let host = read_linux_meminfo("MemAvailable:")?.saturating_sub(RAM_RESERVE_BYTES);
        Some(match read_linux_cgroup_room() {
            Some(room) => host.min(room.saturating_sub(CONTAINER_RESERVE_BYTES)),
            None => host,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        detect_available_ram().map(|free| free.saturating_sub(RAM_RESERVE_BYTES))
    }
}

#[cfg(not(target_os = "linux"))]
fn detect_available_ram() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        // free physical memory, and no more than can still be committed
        read_windows_memory().map(|m| m.available)
    }
    #[cfg(target_os = "macos")]
    {
        // the percentage of memory macOS considers free (`memory_pressure`)
        let level = read_macos_sysctl::<u32>(c"kern.memorystatus_level")?;
        Some(read_macos_total_ram()? / 100 * u64::from(level.min(100)))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

/// `clamp(total / 16, 128 MiB, 1 GiB)`, except that on a machine (or
/// container) too small for the 128 MiB floor the budget never exceeds a
/// quarter of its memory (PAR2 is then capped or skipped, not OOM-killed).
fn budget_for(total: u64) -> u64 {
    let floor = AUTO_RAM_MIN_BYTES.min(total / 4).max(1 << 20);
    (total / AUTO_RAM_DIVISOR).clamp(floor, AUTO_RAM_MAX_BYTES.max(floor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_scales_and_fits_small_containers() {
        const MIB: u64 = 1 << 20;
        assert_eq!(budget_for(64 * 1024 * MIB), 1024 * MIB, "capped at 1 GiB");
        assert_eq!(budget_for(8 * 1024 * MIB), 512 * MIB);
        assert_eq!(budget_for(1024 * MIB), 128 * MIB, "floor");
        assert_eq!(budget_for(256 * MIB), 64 * MIB, "a quarter of a small box");
        assert_eq!(budget_for(64 * MIB), 16 * MIB);
    }

    #[test]
    fn cgroup_limit_parsing() {
        assert_eq!(parse_cgroup_limit("536870912\n"), Some(512 << 20));
        assert_eq!(parse_cgroup_limit("max\n"), None, "v2 unlimited");
        assert_eq!(
            parse_cgroup_limit("9223372036854771712"),
            None,
            "v1 unlimited"
        );
        assert_eq!(parse_cgroup_limit(""), None);
        assert_eq!(parse_cgroup_limit("0"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detected_ram_never_exceeds_the_host() {
        if let (Some(host), Some(seen)) = (read_linux_memtotal(), detect_total_ram()) {
            assert!(seen <= host);
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn detects_real_host_ram_on_desktop_os() {
        let total = detect_total_ram().expect("host RAM should be detected");
        assert!(total >= 64 * 1024 * 1024, "unexpectedly small RAM: {total}");
        let budget = budget_for(total);
        assert!(
            (1024 * 1024..=AUTO_RAM_MAX_BYTES).contains(&budget),
            "budget out of range: {budget}"
        );
    }

    #[test]
    fn the_budget_is_raised_only_as_far_as_the_memory_is_free() {
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1024 * MIB;
        // a home computer: what is free without the reserve
        assert_eq!(raised_budget(GIB, 16 * GIB, 5 * GIB), 5 * GIB);
        assert_eq!(raised_budget(GIB, 64 * GIB, 40 * GIB), 8 * GIB);
        // busy: never below the floor
        assert_eq!(raised_budget(GIB, 16 * GIB, 100 * MIB), GIB);
        // a server stops at 6 GiB
        assert_eq!(raised_budget(GIB, 256 * GIB, 200 * GIB), 6 * GIB);
        assert_eq!(raised_budget(GIB, 256 * GIB, 3 * GIB), 3 * GIB);
        assert!(auto_ram_bytes() >= default_ram_bytes());
    }

    #[test]
    fn files_that_start_together_share_the_free_memory() {
        let first = auto_ram_bytes_for(u64::MAX);
        let second = auto_ram_bytes_for(u64::MAX);
        assert!(second <= first);
        assert!(second >= default_ram_bytes(), "never below the floor");
    }

    #[test]
    fn room_under_a_container_limit() {
        const MIB: u64 = 1 << 20;
        let stat = format!("anon 5\ninactive_file {}\nactive_file 7\n", 100 * MIB);
        let used = (600 * MIB).to_string();
        assert_eq!(
            cgroup_room(1024 * MIB, &used, &stat, "inactive_file "),
            524 * MIB
        );
        assert_eq!(cgroup_room(100, "200\n", "", "inactive_file "), 0);
        assert_eq!(cgroup_room(100, "", "", "inactive_file "), 0, "unknown");
    }
}
