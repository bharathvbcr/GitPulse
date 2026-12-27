//! What the filesystem says about a file, and when that is enough to know its
//! bytes have not changed.
//!
//! One owner for the `stat` identity: the daemon's watcher compares two of them
//! to drop an event it already delivered, and the tree scan compares one with
//! the identity a file had when it was last hashed, to skip hashing it again.
//!
//! What it cannot see, and git's index cannot either: a process that writes a
//! file through a shared memory mapping. Readers get the new bytes at once, but
//! APFS moves the timestamps only when the mapping is synced or closed, so until
//! then the file still has the identity it was hashed under.

use std::collections::HashMap;
use std::fs::Metadata;
use std::path::Path;

/// A timestamp exactly as the filesystem reported it: seconds and nanoseconds
/// since the epoch.
pub type FileTime = (i64, i64);

/// How much older than the scan a file's timestamps must be before its identity
/// is evidence. Covers the coarsest timestamp a filesystem in use hands out
/// (FAT's two seconds), so an edit after the hash cannot share the old stamp.
pub const RACY_MARGIN_SECS: i64 = 2;

/// Device, inode, size and both change times of one file.
///
/// `ctime` is the part that makes this usable as evidence: `touch -r`, `cp -p`
/// and an editor that restores `mtime` all leave size and `mtime` alone, and no
/// ordinary call can set `ctime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatIdentity {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime: FileTime,
    pub ctime: FileTime,
}

impl StatIdentity {
    #[cfg(unix)]
    pub fn of(metadata: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            size: metadata.len(),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    /// Without an inode or a change time this still tells two stamps apart, but
    /// [`Self::settled_before`] refuses it, so it never stands in for a hash.
    #[cfg(not(unix))]
    pub fn of(metadata: &Metadata) -> Self {
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|at| {
                Some((
                    i64::try_from(at.as_secs()).ok()?,
                    i64::from(at.subsec_nanos()),
                ))
            })
            .unwrap_or_default();
        Self {
            size: metadata.len(),
            mtime,
            ..Self::default()
        }
    }

    /// Whether both timestamps are real and at least [`RACY_MARGIN_SECS`] older
    /// than `recorded`, a moment no later than the read of the file's bytes.
    ///
    /// Git's racy rule. A file whose stamp is that old when it is hashed cannot
    /// be edited afterwards without getting a different one. A stamp at or after
    /// the recording (an edit in the same tick, a clock that has since moved
    /// back, an `mtime` set into the future) proves nothing, nor does a zero one.
    pub fn settled_before(&self, recorded: FileTime) -> bool {
        self.ino != 0
            && [self.mtime, self.ctime].iter().all(|&(secs, nanos)| {
                secs > 0
                    && secs
                        .checked_add(RACY_MARGIN_SECS)
                        .is_some_and(|secs| (secs, nanos) < recorded)
            })
    }
}

/// The content hash each file had, usable only while the file keeps the
/// identity it had when that hash was computed.
///
/// Holds only entries its builder already judged trustworthy; the scan asks
/// nothing but "is this still that file".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownHashes {
    entries: HashMap<String, (StatIdentity, u64)>,
}

impl KnownHashes {
    pub fn insert(&mut self, path: String, identity: StatIdentity, hash: u64) {
        self.entries.insert(path, (identity, hash));
    }

    /// The hash recorded for `path`, if the file still has that identity.
    pub fn get(&self, path: &str, identity: &StatIdentity) -> Option<u64> {
        self.entries
            .get(path)
            .filter(|(recorded, _)| recorded == identity)
            .map(|(_, hash)| *hash)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &StatIdentity, u64)> {
        self.entries
            .iter()
            .map(|(path, (identity, hash))| (path.as_str(), identity, *hash))
    }
}

/// The wall clock as a [`FileTime`], or `None` when it reads before the epoch.
pub fn wall_clock() -> Option<FileTime> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((
        i64::try_from(now.as_secs()).ok()?,
        i64::from(now.subsec_nanos()),
    ))
}

/// Whether `path` is on a local filesystem whose inode numbers and change times
/// are kept by this kernel, by name. Anything not listed (a network mount, FUSE,
/// FAT, an overlay, a platform with no answer) is `false`: the clock that stamps
/// its files may not be this machine's, or its inodes may not be stable.
pub fn has_kernel_kept_identities(path: &Path) -> bool {
    filesystem_is_listed(path).unwrap_or(false)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn filesystem_is_listed(path: &Path) -> Option<bool> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `path` is NUL-terminated and `stats` is a writable `statfs`; it is
    // plain data, so the zeroed value is initialized whatever the call wrote.
    let stats = unsafe {
        if libc::statfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return None;
        }
        stats.assume_init()
    };
    #[cfg(target_os = "macos")]
    {
        let name: Vec<u8> = stats
            .f_fstypename
            .iter()
            .take_while(|byte| **byte != 0)
            .map(|byte| *byte as u8)
            .collect();
        Some(stats.f_flags & libc::MNT_LOCAL as u32 != 0 && name == b"apfs")
    }
    #[cfg(target_os = "linux")]
    {
        // ext2/3/4, xfs, btrfs, tmpfs, f2fs.
        const LISTED: [u64; 5] = [0xEF53, 0x5846_5342, 0x9123_683E, 0x0102_1994, 0xF2F5_2010];
        Some(LISTED.contains(&(stats.f_type as u64 & 0xFFFF_FFFF)))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn filesystem_is_listed(_: &Path) -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECORDED: FileTime = (1_000, 500);

    fn identity(mtime: FileTime, ctime: FileTime) -> StatIdentity {
        StatIdentity {
            dev: 1,
            ino: 2,
            size: 3,
            mtime,
            ctime,
        }
    }

    #[test]
    fn only_timestamps_older_than_the_recording_by_the_margin_are_settled() {
        let old = (900, 0);
        assert!(identity(old, old).settled_before(RECORDED));
        // The last settled nanosecond and the first that is not.
        assert!(identity(old, (998, 499)).settled_before(RECORDED));
        for unsettled in [
            (998, 500),
            (999, 0),
            RECORDED,
            (1_001, 0),
            (0, 0),
            (0, 999),
            (-5, 0),
            (i64::MAX, 0),
        ] {
            assert!(
                !identity(old, unsettled).settled_before(RECORDED),
                "ctime {unsettled:?}"
            );
            assert!(
                !identity(unsettled, old).settled_before(RECORDED),
                "mtime {unsettled:?}"
            );
        }
        let no_inode = StatIdentity {
            ino: 0,
            ..identity(old, old)
        };
        assert!(!no_inode.settled_before(RECORDED));
    }

    #[test]
    fn a_known_hash_is_lost_when_any_one_field_moves() {
        let recorded = identity((900, 1), (900, 2));
        let mut known = KnownHashes::default();
        known.insert("a.py".to_string(), recorded, 42);
        assert_eq!(known.get("a.py", &recorded), Some(42));
        assert_eq!(known.get("b.py", &recorded), None);
        for moved in [
            StatIdentity { dev: 9, ..recorded },
            StatIdentity { ino: 9, ..recorded },
            StatIdentity {
                size: 9,
                ..recorded
            },
            identity((900, 9), recorded.ctime),
            identity((9, 1), recorded.ctime),
            // The one a size-and-mtime cache has no answer to.
            identity(recorded.mtime, (900, 9)),
            identity(recorded.mtime, (9, 2)),
        ] {
            assert_eq!(known.get("a.py", &moved), None, "{moved:?}");
        }
    }
}
