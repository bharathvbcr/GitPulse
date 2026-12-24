// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Free space on the volume a path lives on, and what a launch is told when
//! there is not enough of it.
//!
//! Two decisions are recorded here, in order:
//!
//! * 2026-10-21 (owner): low disk is advice, never a refusal. It can skip the
//!   optional build-cache copy of a worktree, which only saves a rebuild, and
//!   it could never stop a launch, a checkout or a worktree being made. That
//!   is still true of the advisory below ([`LOW_DISK_FLOOR`],
//!   `Advisory::LowDisk`), which is unchanged.
//! * 2026-11-14 (owner instruction, after the machine hung and reset): the
//!   governor's guards become configurable with protective defaults. Free
//!   disk is now one of them: the `disk` rule (`thresholds.rs`) refuses agent
//!   launches below its severe threshold when its mode is `refuse` (the
//!   default), and never refuses when it is `off` or `shed`, which is the
//!   2026-10-21 behaviour. The binding is `Binding::LowDisk`.
//!
//! `governor::tests::low_disk_advice_never_refuses_and_the_disk_setting_does_only_in_refuse_mode`
//! holds both: the advisory never refuses, the setting does only in `refuse`.

use super::sensor::{Reading, Why};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Free bytes a cache copy must leave on the volume. Below it (or when a
/// copy would take the volume below it) the caches are skipped.
pub const LOW_DISK_FLOOR: u64 = 10 << 30;

/// A free-space reader: bytes available to an unprivileged process on the
/// volume holding the path. A function pointer so a selection of it stays
/// `Copy`, and a test injects a fixed value.
pub type FreeSpace = fn(&Path) -> Reading<u64>;

#[cfg(unix)]
fn statvfs_raw(c_path: &std::ffi::CStr) -> Result<libc::statvfs, Why> {
    let mut fs = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: a NUL-terminated path and one statvfs buffer.
    if unsafe { libc::statvfs(c_path.as_ptr(), fs.as_mut_ptr()) } != 0 {
        return Err(Why::of_errno(
            std::io::Error::last_os_error().raw_os_error(),
        ));
    }
    // SAFETY: filled by the kernel.
    Ok(unsafe { fs.assume_init() })
}

/// Free bytes available to an unprivileged process and total capacity of the
/// volume holding `c_path`.
#[cfg(unix)]
pub(crate) fn volume_bytes_c(c_path: &std::ffi::CStr) -> (Reading<u64>, Reading<u64>) {
    let fs = match statvfs_raw(c_path) {
        Ok(fs) => fs,
        Err(why) => return (Reading::Unavailable(why), Reading::Unavailable(why)),
    };
    #[allow(clippy::useless_conversion)]
    let (avail, blocks, frsize, bsize) = (
        u64::from(fs.f_bavail),
        u64::from(fs.f_blocks),
        u64::from(fs.f_frsize),
        u64::from(fs.f_bsize),
    );
    let free = available_bytes(avail, frsize, bsize);
    let total = available_bytes(blocks, frsize, bsize);
    (
        Reading::Value(free),
        if total > 0 {
            Reading::Value(total)
        } else {
            Reading::Unavailable(Why::Failed)
        },
    )
}

/// Free bytes available to an unprivileged process and total capacity of the
/// volume holding `path`.
#[cfg(unix)]
pub fn volume_bytes(path: &Path) -> (Reading<u64>, Reading<u64>) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return (
            Reading::Unavailable(Why::Failed),
            Reading::Unavailable(Why::Failed),
        );
    };
    volume_bytes_c(&c_path)
}

/// The real reader, and the default of every [`FreeSpace`] seam. An unreadable
/// volume is `Unavailable`, never a number.
pub fn free_bytes(path: &Path) -> Reading<u64> {
    let read = volume_bytes(path).0;
    #[cfg(any(test, debug_assertions))]
    let read = stated_for_tests(read, std::env::var_os(FREE_BYTES_ENV));
    read
}

/// Names the free bytes a debug build reports for every volume it can read. A
/// test that makes worktrees through a command or a binary cannot hand it a
/// [`FreeSpace`], and the real disk belongs to whatever else is on the machine.
/// Release builds have no trace of it, so nothing shipped can pass the floor.
#[cfg(any(test, debug_assertions))]
const FREE_BYTES_ENV: &str = "WAYLODE_TEST_FREE_BYTES";

/// `read`, or the number a test stated in its place. A volume that could not be
/// read stays unread, and a statement that is not a number is not a reading.
#[cfg(any(test, debug_assertions))]
fn stated_for_tests(read: Reading<u64>, stated: Option<std::ffi::OsString>) -> Reading<u64> {
    match (read, stated) {
        (Reading::Value(_), Some(stated)) => stated
            .to_str()
            .and_then(|bytes| bytes.parse().ok())
            .map_or(Reading::Unavailable(Why::Failed), Reading::Value),
        (read, _) => read,
    }
}

/// Blocks available times the fragment size, or the block size where the
/// filesystem reports no fragment size (`f_frsize == 0`): a zero there made
/// every volume read as having no space.
#[cfg(any(unix, test))]
fn available_bytes(avail_blocks: u64, frsize: u64, bsize: u64) -> u64 {
    let unit = if frsize == 0 { bsize } else { frsize };
    avail_blocks.saturating_mul(unit)
}

/// The block size of the volume holding `path` (`statvfs` `f_bsize`), which
/// is what a file written there is rounded up to. `None` when it cannot be
/// read.
#[cfg(unix)]
pub fn block_size(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let fs = statvfs_raw(&c_path).ok()?;
    // `f_frsize` is the allocation unit; `f_bsize` is the preferred transfer
    // size (1 MiB on APFS), which would charge a 100-byte file a megabyte.
    #[allow(clippy::useless_conversion)]
    let (frsize, bsize) = (u64::from(fs.f_frsize), u64::from(fs.f_bsize));
    let size = if frsize == 0 { bsize } else { frsize };
    (size > 0).then_some(size)
}

#[cfg(not(unix))]
pub fn block_size(_path: &Path) -> Option<u64> {
    None
}

/// Physical memory in bytes, read once: what the automatic disk floors scale
/// with in a process that has no sensor sample to ask (Settings, the hook).
/// `None` where it cannot be read.
#[cfg(unix)]
pub fn physical_memory() -> Option<u64> {
    static MEMORY: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *MEMORY.get_or_init(|| {
        // SAFETY: sysconf has no memory preconditions.
        let (pages, page) = unsafe {
            (
                libc::sysconf(libc::_SC_PHYS_PAGES),
                libc::sysconf(libc::_SC_PAGESIZE),
            )
        };
        let bytes = u64::try_from(pages)
            .ok()?
            .checked_mul(u64::try_from(page).ok()?)?;
        (bytes > 0).then_some(bytes)
    })
}

/// Windows has no reader here: the automatic floors are the fixed ones.
#[cfg(not(unix))]
pub fn physical_memory() -> Option<u64> {
    None
}

/// Free bytes available to the calling user and total capacity of the volume
/// holding `path`, from `GetDiskFreeSpaceExW`. A failure carries the class of
/// the Win32 error, the way the unix reader carries the errno's.
#[cfg(windows)]
pub fn volume_bytes(path: &Path) -> (Reading<u64>, Reading<u64>) {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }
    let failed = (
        Reading::Unavailable(Why::Failed),
        Reading::Unavailable(Why::Failed),
    );
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    // An empty path would be read as the current drive's root, and an interior
    // NUL would end the name early: neither names the volume asked about.
    if wide.is_empty() || wide.contains(&0) {
        return failed;
    }
    // A UNC name must end in a separator; a directory name may.
    if !matches!(wide.last(), Some(&c) if c == u16::from(b'\\') || c == u16::from(b'/')) {
        wide.push(u16::from(b'\\'));
    }
    wide.push(0);
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is a NUL-terminated UTF-16 name that outlives the call,
    // and each out-pointer targets a live, writable u64.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
    if ok == 0 {
        let why = Why::of_errno(std::io::Error::last_os_error().raw_os_error());
        return (Reading::Unavailable(why), Reading::Unavailable(why));
    }
    (
        Reading::Value(free),
        if total > 0 {
            Reading::Value(total)
        } else {
            Reading::Unavailable(Why::Failed)
        },
    )
}

/// No reader on this platform: unknown, so nothing is skipped on a guess.
#[cfg(not(any(unix, windows)))]
pub fn volume_bytes(_path: &Path) -> (Reading<u64>, Reading<u64>) {
    (
        Reading::Unavailable(Why::Unsupported),
        Reading::Unavailable(Why::Unsupported),
    )
}

/// What bound the cache copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LowDiskCause {
    /// Free space was below [`LOW_DISK_FLOOR`], or a copy would have taken it
    /// below.
    BelowFloor,
    /// A copy would have written more than the byte cap.
    ByteCap,
    /// The volume had the headroom, but concurrent copies in this process had
    /// reserved it.
    HeadroomReserved,
}

/// Why caches were not copied for want of disk. Advice: the worktree itself
/// was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LowDisk {
    pub cause: LowDiskCause,
    /// Free bytes read on the worktree's volume, when it could be read.
    pub free_bytes: Option<u64>,
    pub floor_bytes: u64,
    /// The cap a copy ran under, named when it is what bound.
    pub cap_bytes: Option<u64>,
    /// The cache directories that were not copied.
    pub skipped: Vec<String>,
}

impl LowDisk {
    pub fn message(&self) -> String {
        let what = self.skipped.join(", ");
        match self.cause {
            LowDiskCause::BelowFloor => format!(
                "low disk: {} free, below the {} the build caches must leave, so {what} was not copied into the new worktree",
                self.free_bytes.map_or_else(|| "unknown".to_string(), gib),
                gib(self.floor_bytes),
            ),
            LowDiskCause::HeadroomReserved => format!(
                "low disk: {} free, but the headroom above the floor is reserved by concurrent copies, so {what} was not copied into the new worktree",
                self.free_bytes.map_or_else(|| "unknown".to_string(), gib),
            ),
            LowDiskCause::ByteCap => format!(
                "low disk: copying {what} would write more than the {} byte cap, so it was not copied into the new worktree",
                self.cap_bytes.map_or_else(|| "unknown".to_string(), gib),
            ),
        }
    }
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(unix, windows))]
    #[test]
    fn a_real_volume_reads_a_value_and_a_missing_path_does_not() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(free_bytes(dir.path()), Reading::Value(v) if v > 0));
        let (free, total) = volume_bytes(dir.path());
        assert!(matches!((free, total), (Reading::Value(f), Reading::Value(t)) if f > 0 && t >= f));
        assert!(matches!(
            free_bytes(&dir.path().join("absent")),
            Reading::Unavailable(_)
        ));
        let (absent_free, absent_total) = volume_bytes(&dir.path().join("absent"));
        assert!(matches!(
            (absent_free, absent_total),
            (Reading::Unavailable(_), Reading::Unavailable(_))
        ));
    }

    /// Tests read the space the hermetic setup states, not this machine's, and
    /// a volume that cannot be read is still unread.
    #[test]
    fn a_statement_replaces_a_reading_and_never_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let stated = std::env::var(FREE_BYTES_ENV).expect("the hermetic setup states it");
        assert_eq!(
            free_bytes(dir.path()),
            Reading::Value(stated.parse().unwrap())
        );
        let unread = Reading::Unavailable(Why::Unreadable);
        assert_eq!(stated_for_tests(unread, Some("5".into())), unread);
        let real = Reading::Value(7);
        assert_eq!(stated_for_tests(real, None), real);
        assert_eq!(
            stated_for_tests(real, Some("plenty".into())),
            Reading::Unavailable(Why::Failed)
        );
    }

    #[test]
    fn a_zero_fragment_size_falls_back_to_the_block_size() {
        assert_eq!(available_bytes(100, 4096, 512), 100 * 4096);
        assert_eq!(available_bytes(100, 0, 512), 100 * 512);
        assert_eq!(available_bytes(100, 0, 0), 0);
        assert_eq!(available_bytes(u64::MAX, 4096, 4096), u64::MAX);
    }

    #[test]
    fn the_message_names_the_floor_or_the_cap() {
        let below = LowDisk {
            cause: LowDiskCause::BelowFloor,
            free_bytes: Some(1 << 30),
            floor_bytes: LOW_DISK_FLOOR,
            cap_bytes: None,
            skipped: vec!["node_modules".into()],
        };
        assert!(
            below.message().contains("1.0 GiB free"),
            "{}",
            below.message()
        );
        let capped = LowDisk {
            cause: LowDiskCause::ByteCap,
            cap_bytes: Some(4 << 30),
            ..below
        };
        assert!(
            capped.message().contains("4.0 GiB byte cap"),
            "{}",
            capped.message()
        );
    }
}
