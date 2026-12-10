//! Verification for heavy-lane exemptions (`mac_heavy.sh` wrapper paths and
//! `MAC_HEAVY_LABEL` active-lock backing).
//!
//! Heavy-lane exemptions exist so a legitimate host-managed heavy job is not
//! double-throttled by the load gate, steward slowdown, or build-lease queue.
//! Neither a basename match (`mac_heavy.sh` anywhere on disk) nor an unbacked
//! `MAC_HEAVY_LABEL` environment variable is sufficient:
//!
//! * A wrapper path is trusted only when it is absolute, resides in a
//!   non-world/group-writable directory owned by the current user or root,
//!   canonicalizes to a regular `mac_heavy.sh` file owned by the current user
//!   or root that is not writable by group or others, and matches one of the
//!   configured or standard host wrapper paths.
//! * `MAC_HEAVY_LABEL` exempts a process only when `<config>/heavy-lane/active.json`
//!   exists as a private user-owned regular file (no symlink), matches the
//!   label, and names a live ancestor PID whose start time matches the live
//!   process table (`sysload::process_start_us`).
//!
//! Every unreadable, missing, stale, or untrusted input fails closed (`false`).

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Subdirectory under the per-user Waylode config directory for heavy-lane
/// wrapper and lock state.
pub(crate) const HEAVY_LANE_SUBDIR: &str = "heavy-lane";

/// Expected canonical basename of the trusted heavy-lane wrapper script.
pub(crate) const WRAPPER_NAME: &str = "mac_heavy.sh";

/// Active heavy-lane lock record file under `<config>/heavy-lane/`.
pub(crate) const ACTIVE_LOCK_FILE: &str = "active.json";

/// Schema version of [`HeavyLaneLockRecord`].
pub(crate) const LOCK_VERSION: u32 = 1;

/// Maximum accepted size of `active.json` in bytes.
const MAX_LOCK_RECORD_BYTES: u64 = 4_096;

/// On-disk record proving an ancestor process currently holds the heavy lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HeavyLaneLockRecord {
    pub version: u32,
    pub label: String,
    pub holder_pid: u32,
    pub holder_start_us: u64,
}

/// Configured and standard host locations where a trusted `mac_heavy.sh`
/// wrapper may be installed.
pub(crate) fn default_trusted_wrapper_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(config) = crate::tool_config::default_config_dir() {
        paths.push(config.join(HEAVY_LANE_SUBDIR).join(WRAPPER_NAME));
    }
    if let Some(home) = crate::env_compat::absolute_base(std::env::var_os("HOME")) {
        paths.push(home.join(".local").join("bin").join(WRAPPER_NAME));
        paths.push(home.join("bin").join(WRAPPER_NAME));
    }
    paths.push(PathBuf::from("/usr/local/bin").join(WRAPPER_NAME));
    paths.push(PathBuf::from("/opt/homebrew/bin").join(WRAPPER_NAME));
    paths
}

/// Returns `true` only when `word` is an absolute path to a verified trusted
/// `mac_heavy.sh` wrapper owned by the current user or root and not writable
/// by group or others.
pub(crate) fn is_trusted_wrapper_path(word: &str) -> bool {
    is_trusted_wrapper_path_with(word, &default_trusted_wrapper_paths())
}

pub(crate) fn is_trusted_wrapper_path_with(word: &str, trusted_candidates: &[PathBuf]) -> bool {
    #[cfg(not(unix))]
    {
        let _ = (word, trusted_candidates);
        false
    }
    #[cfg(unix)]
    {
        let raw = Path::new(word);
        if !raw.is_absolute() {
            return false;
        }
        // Reject wrappers placed in untrusted or world/group-writable
        // directories (such as `/tmp/mac_heavy.sh`), even if they symlink to
        // a trusted binary.
        let Some(raw_parent) = raw.parent() else {
            return false;
        };
        if !is_trusted_dir(raw_parent) {
            return false;
        }
        let Ok(canon) = fs::canonicalize(raw) else {
            return false;
        };
        if canon.file_name() != Some(OsStr::new(WRAPPER_NAME)) {
            return false;
        }
        let Some(canon_parent) = canon.parent() else {
            return false;
        };
        if !is_trusted_dir(canon_parent) || !is_trusted_regular_file(&canon) {
            return false;
        }
        trusted_candidates
            .iter()
            .filter_map(|candidate| fs::canonicalize(candidate).ok())
            .any(|trusted| trusted == canon)
    }
}

#[cfg(unix)]
fn is_trusted_owner_and_mode(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    let owner_ok = meta.uid() == euid || meta.uid() == 0;
    let mode_ok = (meta.mode() & 0o022) == 0;
    owner_ok && mode_ok
}

#[cfg(unix)]
fn is_trusted_dir(dir: &Path) -> bool {
    fs::metadata(dir)
        .map(|meta| meta.is_dir() && is_trusted_owner_and_mode(&meta))
        .unwrap_or(false)
}

#[cfg(unix)]
fn is_trusted_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| {
            !meta.file_type().is_symlink() && meta.is_file() && is_trusted_owner_and_mode(&meta)
        })
        .unwrap_or(false)
}

/// Returns `true` only when `MAC_HEAVY_LABEL` is set and non-empty AND
/// `<config>/heavy-lane/active.json` records a matching, live ancestor PID
/// whose process start time matches the live process table.
pub(crate) fn is_heavy_lane_exempt() -> bool {
    let Ok(label) = std::env::var("MAC_HEAVY_LABEL") else {
        return false;
    };
    if label.is_empty() {
        return false;
    }
    let config_dir = crate::tool_config::default_config_dir();
    is_heavy_lane_exempt_with(
        Some(label.as_str()),
        config_dir.as_deref(),
        std::process::id(),
        &|pid| crate::sysload::procscan::probe_one(pid).map(|f| (f.ppid, f.start_us)),
        &crate::sysload::process_start_us,
    )
}

pub(crate) fn is_heavy_lane_exempt_with(
    env_label: Option<&str>,
    config_dir: Option<&Path>,
    my_pid: u32,
    probe: &dyn Fn(i32) -> Option<(i32, u64)>,
    start_us_of: &dyn Fn(u32) -> Option<u64>,
) -> bool {
    let Some(env_label) = env_label.filter(|l| !l.is_empty()) else {
        return false;
    };
    let Some(config_dir) = config_dir else {
        return false;
    };
    let Some(record) = read_active_lock(config_dir) else {
        return false;
    };
    if record.version != LOCK_VERSION
        || record.label.is_empty()
        || record.label != env_label
        || record.holder_pid <= 1
        || record.holder_start_us == 0
    {
        return false;
    }
    // Live-PID start-time verification (matching `harness::steward`): a dead
    // process or recycled PID must never grant an exemption.
    let alive = start_us_of(record.holder_pid)
        .is_some_and(|live_start| live_start == record.holder_start_us);
    if !alive {
        return false;
    }
    if record.holder_pid == my_pid {
        return true;
    }
    let (Ok(my_i32), Ok(holder_i32)) = (i32::try_from(my_pid), i32::try_from(record.holder_pid))
    else {
        return false;
    };
    let Some((ppid, start_us)) = probe(my_i32) else {
        return false;
    };
    crate::sysload::procscan::agent_ancestor_of(my_i32, ppid, start_us, probe, &|at| {
        at == holder_i32
    })
    .is_some()
}

fn read_active_lock(config_dir: &Path) -> Option<HeavyLaneLockRecord> {
    let path = config_dir.join(HEAVY_LANE_SUBDIR).join(ACTIVE_LOCK_FILE);
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_LOCK_RECORD_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        if meta.uid() != uid || (meta.mode() & 0o077) != 0 {
            return None;
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut raw = Vec::new();
    opts.open(&path)
        .ok()?
        .take(MAX_LOCK_RECORD_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_LOCK_RECORD_BYTES {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn write_lock(dir: &Path, record: &HeavyLaneLockRecord, mode: u32) -> PathBuf {
        let lock_dir = dir.join(HEAVY_LANE_SUBDIR);
        fs::create_dir_all(&lock_dir).unwrap();
        let path = lock_dir.join(ACTIVE_LOCK_FILE);
        fs::write(&path, serde_json::to_vec(record).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn trusted_wrapper_path_accepts_canonical_user_owned_script_and_rejects_bypasses() {
        let root = tempfile::tempdir().unwrap();
        let trusted_dir = root.path().join("trusted");
        fs::create_dir_all(&trusted_dir).unwrap();
        fs::set_permissions(&trusted_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let trusted_wrapper = trusted_dir.join(WRAPPER_NAME);
        fs::write(&trusted_wrapper, "#!/bin/sh\nexec \"$@\"\n").unwrap();
        fs::set_permissions(&trusted_wrapper, fs::Permissions::from_mode(0o755)).unwrap();

        let candidates = vec![trusted_wrapper.clone()];

        // Legitimate canonical trusted wrapper passes.
        assert!(is_trusted_wrapper_path_with(
            trusted_wrapper.to_str().unwrap(),
            &candidates
        ));

        // Relative paths are always rejected.
        assert!(!is_trusted_wrapper_path_with("mac_heavy.sh", &candidates));
        assert!(!is_trusted_wrapper_path_with(
            "./scripts/mac_heavy.sh",
            &candidates
        ));

        // Untrusted directory (e.g. /tmp or another folder) is rejected.
        let other_dir = root.path().join("other");
        fs::create_dir_all(&other_dir).unwrap();
        fs::set_permissions(&other_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let other_wrapper = other_dir.join(WRAPPER_NAME);
        fs::write(&other_wrapper, "#!/bin/sh\nexec \"$@\"\n").unwrap();
        fs::set_permissions(&other_wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!is_trusted_wrapper_path_with(
            other_wrapper.to_str().unwrap(),
            &candidates
        ));

        // Symlink from a world-writable directory to the trusted wrapper is rejected.
        let world_dir = root.path().join("world");
        fs::create_dir_all(&world_dir).unwrap();
        fs::set_permissions(&world_dir, fs::Permissions::from_mode(0o777)).unwrap();
        let world_link = world_dir.join(WRAPPER_NAME);
        symlink(&trusted_wrapper, &world_link).unwrap();
        assert!(!is_trusted_wrapper_path_with(
            world_link.to_str().unwrap(),
            &candidates
        ));

        // Symlink from trusted path to a world-writable file is rejected.
        let bad_target = other_dir.join(WRAPPER_NAME);
        fs::set_permissions(&bad_target, fs::Permissions::from_mode(0o777)).unwrap();
        let trusted_bad_link = trusted_dir.join("link_wrap");
        fs::create_dir_all(&trusted_bad_link).unwrap();
        fs::set_permissions(&trusted_bad_link, fs::Permissions::from_mode(0o755)).unwrap();
        let linked_wrapper = trusted_bad_link.join(WRAPPER_NAME);
        symlink(&bad_target, &linked_wrapper).unwrap();
        assert!(!is_trusted_wrapper_path_with(
            linked_wrapper.to_str().unwrap(),
            std::slice::from_ref(&linked_wrapper)
        ));

        // Symlink from trusted path to a non-wrapper script name is rejected.
        let evil = other_dir.join("evil.sh");
        fs::write(&evil, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&evil, fs::Permissions::from_mode(0o755)).unwrap();
        let non_wrapper_dir = root.path().join("trusted-non-wrapper");
        fs::create_dir_all(&non_wrapper_dir).unwrap();
        fs::set_permissions(&non_wrapper_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let non_wrapper_link = non_wrapper_dir.join(WRAPPER_NAME);
        symlink(&evil, &non_wrapper_link).unwrap();
        assert!(!is_trusted_wrapper_path_with(
            non_wrapper_link.to_str().unwrap(),
            std::slice::from_ref(&non_wrapper_link)
        ));
    }

    #[test]
    fn active_lock_requires_matching_label_private_file_live_start_and_ancestor_pid() {
        let dir = tempfile::tempdir().unwrap();
        let probe = |pid: i32| -> Option<(i32, u64)> {
            match pid {
                500 => Some((400, 5_000)), // hook process
                400 => Some((300, 4_000)), // shell
                300 => Some((1, 3_000)),   // mac_heavy.sh ancestor
                600 => Some((1, 6_000)),   // unrelated live sibling
                _ => None,
            }
        };
        let start_us = |pid: u32| -> Option<u64> {
            match pid {
                500 => Some(5_000),
                400 => Some(4_000),
                300 => Some(3_000),
                600 => Some(6_000),
                _ => None,
            }
        };

        // No lock file => not exempt.
        assert!(!is_heavy_lane_exempt_with(
            Some("lane-1"),
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));

        // Valid lock owned by ancestor PID 300 => exempt.
        let valid = HeavyLaneLockRecord {
            version: LOCK_VERSION,
            label: "lane-1".into(),
            holder_pid: 300,
            holder_start_us: 3_000,
        };
        let lock_path = write_lock(dir.path(), &valid, 0o600);
        assert!(is_heavy_lane_exempt_with(
            Some("lane-1"),
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));

        // Missing or mismatched MAC_HEAVY_LABEL => not exempt.
        assert!(!is_heavy_lane_exempt_with(
            None,
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));
        assert!(!is_heavy_lane_exempt_with(
            Some(""),
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));
        assert!(!is_heavy_lane_exempt_with(
            Some("other-lane"),
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));

        // Group/world-accessible lock file => not exempt.
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_heavy_lane_exempt_with(
            Some("lane-1"),
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));

        // Recycled PID (start_us mismatch) => not exempt.
        let recycled = HeavyLaneLockRecord {
            holder_start_us: 2_999,
            ..valid.clone()
        };
        write_lock(dir.path(), &recycled, 0o600);
        assert!(!is_heavy_lane_exempt_with(
            Some("lane-1"),
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));

        // Live PID that is NOT an ancestor (sibling 600) => not exempt.
        let sibling = HeavyLaneLockRecord {
            holder_pid: 600,
            holder_start_us: 6_000,
            ..valid.clone()
        };
        write_lock(dir.path(), &sibling, 0o600);
        assert!(!is_heavy_lane_exempt_with(
            Some("lane-1"),
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));

        // Dead PID => not exempt.
        let dead = HeavyLaneLockRecord {
            holder_pid: 999,
            holder_start_us: 9_000,
            ..valid.clone()
        };
        write_lock(dir.path(), &dead, 0o600);
        assert!(!is_heavy_lane_exempt_with(
            Some("lane-1"),
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));

        // Symlinked lock file => not exempt.
        let real_file = dir.path().join("real.json");
        fs::write(&real_file, serde_json::to_vec(&valid).unwrap()).unwrap();
        fs::set_permissions(&real_file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(&lock_path).unwrap();
        symlink(&real_file, &lock_path).unwrap();
        assert!(!is_heavy_lane_exempt_with(
            Some("lane-1"),
            Some(dir.path()),
            500,
            &probe,
            &start_us
        ));
    }
}
