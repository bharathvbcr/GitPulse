//! Room on the disk for a schema upgrade.
//!
//! An upgrade is one transaction, so it writes the store's new tables to the
//! log beside the old ones before it can give anything back. Run out of room
//! partway and the store is whole, but the disk is full for everything else on
//! it, other upgrades included. So it is asked first.

use std::path::Path;

/// Kept free beyond the upgrade itself. Edit hooks start builds in several
/// repositories at once, and each of them sees the same free bytes.
const RESERVE: u64 = 2 << 30;

/// Free bytes an upgrade of a `size` byte store asks for.
///
/// Measured, the log grew to 0.6 to 0.8 of the store; a store old enough to
/// have its documents rewritten too can come near its whole size. The reserve
/// is capped at twice the store, so a small one does not ask for gigabytes.
pub fn upgrade_needs(size: u64) -> u64 {
    size.saturating_add(size.saturating_mul(2).min(RESERVE))
}

/// Where SQLite puts a temporary file: the first of these that is a directory.
pub fn sqlite_temp_dir() -> std::path::PathBuf {
    if cfg!(unix) {
        let named = ["SQLITE_TMPDIR", "TMPDIR"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(std::path::PathBuf::from);
        let usual = ["/var/tmp", "/usr/tmp", "/tmp"].into_iter().map(Into::into);
        if let Some(dir) = named.chain(usual).find(|dir| dir.is_dir()) {
            return dir;
        }
    }
    std::env::temp_dir()
}

/// Free bytes a rewrite of a `size` byte store asks for: SQLite writes the new
/// file once beside the old one and once more to the log.
pub fn rewrite_needs(size: u64) -> u64 {
    upgrade_needs(size).saturating_add(size)
}

/// Bytes this process may still write to the filesystem holding `dir`, or
/// `None` where the filesystem does not say.
pub(crate) fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(answer) = ANSWER.with(|answer| answer.borrow().clone()) {
        return answer(dir);
    }
    measured(dir)
}

#[cfg(unix)]
fn measured(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // `statvfs` counts blocks in 32 bits on macOS, which a large volume
    // exceeds; `statfs` does not.
    #[cfg(target_vendor = "apple")]
    let (blocks, free, unit) = {
        let mut stats = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        // SAFETY: `dir` is NUL-terminated and `stats` is writable storage of
        // the type asked for; it is read only after the call succeeded.
        let stats = unsafe {
            if libc::statfs(dir.as_ptr(), stats.as_mut_ptr()) != 0 {
                return None;
            }
            stats.assume_init()
        };
        (stats.f_blocks, stats.f_bavail, u64::from(stats.f_bsize))
    };
    #[cfg(not(target_vendor = "apple"))]
    #[allow(
        clippy::unnecessary_cast,
        reason = "these fields are narrower than 64 bits on some targets"
    )]
    let (blocks, free, unit) = {
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
        // SAFETY: as above.
        let stats = unsafe {
            if libc::statvfs(dir.as_ptr(), stats.as_mut_ptr()) != 0 {
                return None;
            }
            stats.assume_init()
        };
        (
            stats.f_blocks as u64,
            stats.f_bavail as u64,
            stats.f_frsize as u64,
        )
    };
    // Some network and FUSE filesystems answer with zeros throughout.
    (blocks != 0 && unit != 0).then(|| free.saturating_mul(unit))
}

#[cfg(windows)]
fn measured(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let dir: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: `dir` is NUL-terminated UTF-16, `free` outlives the call, and the
    // two counts not asked for may be null.
    let answered = unsafe {
        GetDiskFreeSpaceExW(
            dir.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (answered != 0).then_some(free)
}

#[cfg(not(any(unix, windows)))]
fn measured(_: &Path) -> Option<u64> {
    None
}

#[cfg(any(test, feature = "test-hooks"))]
type Answer = std::rc::Rc<dyn Fn(&Path) -> Option<u64>>;

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static ANSWER: std::cell::RefCell<Option<Answer>> = const { std::cell::RefCell::new(None) };
}

/// Run `run` on this thread with `free` answering for the disk.
#[cfg(any(test, feature = "test-hooks"))]
pub fn with_free_bytes<T>(
    free: impl Fn(&Path) -> Option<u64> + 'static,
    run: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<Answer>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ANSWER.with(|answer| answer.replace(self.0.take()));
        }
    }
    let _restore = Restore(ANSWER.with(|answer| answer.replace(Some(std::rc::Rc::new(free)))));
    run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reserve_is_twice_a_small_store_and_two_gibibytes_at_most() {
        assert_eq!(upgrade_needs(0), 0);
        assert_eq!(upgrade_needs(1 << 20), 3 << 20);
        assert_eq!(upgrade_needs(10 << 30), 12 << 30);
        assert_eq!(upgrade_needs(u64::MAX), u64::MAX);
        assert_eq!(rewrite_needs(10 << 30), 22 << 30);
        assert_eq!(rewrite_needs(u64::MAX), u64::MAX);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn this_machine_says_how_much_is_free() {
        assert!(free_bytes(&std::env::temp_dir()).is_some_and(|free| free > 0));
        assert_eq!(free_bytes(Path::new("/no/such/directory/here")), None);
    }
}
