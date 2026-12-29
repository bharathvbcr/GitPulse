// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Local OS process-group registry for shimmed non-interactive agent commands.
//!
//! # Why a registry under `<config>/relief/pgroups/`
//!
//! Claude Code's Bash tool leaves an argv marker (`shell-snapshots/snapshot-`)
//! that `sysload::relief` used to identify tool shells, but Codex, Antigravity,
//! Cursor, and Gemini CLI do not. Worse, a build tool (`pytest`, `vitest`,
//! `cmake`) that forks daemonized workers which reparent to PID 1 escapes a
//! pure parent-child tree walk.
//!
//! When the `waylode-lease-env` shim starts a non-interactive agent command, it
//! places the command in a dedicated OS process group (`setpgid(0, 0)` on Unix,
//! plus an unprivileged Linux cgroup v2 leaf when delegation is available) and
//! records its metadata here before `exec`, tagged with `WAYLODE_SESSION_ID`.
//! `sysload::relief` reads these records first so it can freeze and thaw the
//! entire command process group deterministically without scanning shell
//! arguments, while preserving every `Screen` exemption (MCP, Git, live
//! `index.lock`, build-lease waiters, `MAC_HEAVY_LABEL`).
//!
//! # Crash safety
//!
//! Stale records left behind by crashed or completed commands are pruned using
//! PID start-time verification (preventing PID-reuse misattribution) and group
//! liveness checks.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Current on-disk schema version for process-group registry entries.
pub const RECORD_VERSION: u32 = 1;

/// Subdirectory under `<config>/relief/` holding active process-group records.
pub const PGROUPS_DIR: &str = "pgroups";

/// Maximum size of one registry record file on disk.
const RECORD_MAX_BYTES: u64 = 16 * 1024;

/// Maximum number of files scanned per registry read.
const MAX_SCAN_FILES: usize = 512;

/// Maximum age before an unverifiable record is pruned (24 hours).
const STALE_FALLBACK_MS: u64 = 24 * 60 * 60 * 1000;

/// Metadata recorded by `waylode-lease-env` before `exec`ing a non-interactive
/// command in its own OS process group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgroupRecord {
    pub version: u32,
    /// Leader process ID.
    pub pid: i32,
    /// OS process group ID (equals `pid` on Unix after `setpgid(0, 0)`).
    pub pgid: i32,
    /// Leader process start time in microseconds (for PID-reuse protection).
    pub start_us: u64,
    /// Waylode terminal/agent session ID (`WAYLODE_SESSION_ID`).
    pub session_id: String,
    /// Command basename or short label.
    pub command: String,
    /// Optional unprivileged Linux cgroup v2 leaf directory path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup_path: Option<String>,
    /// Unix epoch timestamp in milliseconds when the record was written.
    pub created_unix_ms: u64,
}

impl PgroupRecord {
    /// Returns whether the record passes basic safety validation against
    /// impossible IDs (`<= 1`) and oversized strings.
    pub fn is_valid(&self) -> bool {
        self.version == RECORD_VERSION
            && self.pid > 1
            && self.pgid > 1
            && !self.session_id.is_empty()
            && self.session_id.len() <= 128
            && !self.command.is_empty()
            && self.command.len() <= 256
    }
}

/// Directory storing process-group registry records: `<config>/relief/pgroups`.
pub fn registry_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("relief").join(PGROUPS_DIR)
}

/// Deterministic filename for a registered process group.
pub fn record_filename(pgid: i32, start_us: u64) -> String {
    format!("pg-{pgid}-{start_us}.json")
}

/// Current Unix epoch time in milliseconds.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Writes `record` atomically into `<config>/relief/pgroups/`.
///
/// Refuses invalid IDs (`<= 1`) or host process-tree IDs on Unix to uphold
/// `procguard::signal` invariants.
pub fn register(config_dir: &Path, record: &PgroupRecord) -> Result<PathBuf, String> {
    if !record.is_valid() {
        return Err(format!(
            "refusing to register invalid pgroup record (pid={}, pgid={})",
            record.pid, record.pgid
        ));
    }
    let dir = registry_dir(config_dir);
    ensure_private_dir(&dir)?;
    let bytes =
        serde_json::to_vec(record).map_err(|e| format!("cannot serialize pgroup record: {e}"))?;
    let final_path = dir.join(record_filename(record.pgid, record.start_us));
    let tmp_path = dir.join(format!(
        ".pg-{}-{}.{}.tmp",
        record.pgid,
        record.start_us,
        std::process::id()
    ));
    write_private_file(&tmp_path, &bytes)?;
    if let Err(e) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "cannot commit pgroup record {}: {e}",
            final_path.display()
        ));
    }
    Ok(final_path)
}

/// Removes a specific process-group record, ignoring `NotFound`.
pub fn unregister(config_dir: &Path, pgid: i32, start_us: u64) -> Result<(), String> {
    let path = registry_dir(config_dir).join(record_filename(pgid, start_us));
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove {}: {e}", path.display())),
    }
}

/// Lists all valid process-group records currently stored under `config_dir`.
pub fn list_all(config_dir: &Path) -> Vec<PgroupRecord> {
    let dir = registry_dir(config_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.take(MAX_SCAN_FILES).flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Some(rec) = read_record(&path) {
            out.push(rec);
        }
    }
    out.sort_by_key(|r| (r.created_unix_ms, r.pgid, r.pid));
    out
}

/// Lists all valid process-group records tagged with `session_id`.
pub fn list_for_session(config_dir: &Path, session_id: &str) -> Vec<PgroupRecord> {
    if session_id.is_empty() {
        return Vec::new();
    }
    list_all(config_dir)
        .into_iter()
        .filter(|r| r.session_id == session_id)
        .collect()
}

/// Prunes stale process-group records using PID start-time verification and
/// process-group liveness checks. Returns the number of records removed.
///
/// A record is kept if:
/// - its leader PID is still alive with the exact same `start_us`, OR
/// - `pgid_alive(record.pgid)` is true (e.g. leader exited after spawning
///   a background worker that still belongs to `record.pgid`) AND the leader
///   PID has not been recycled to an unrelated process whose `start_us` differs.
pub fn prune_stale(
    config_dir: &Path,
    live_start_us: &dyn Fn(i32) -> Option<u64>,
    pgid_alive: &dyn Fn(i32) -> bool,
) -> usize {
    let dir = registry_dir(config_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    let now_ms = now_unix_ms();
    let mut removed = 0usize;
    for entry in entries.take(MAX_SCAN_FILES).flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(rec) = read_record(&path) else {
            if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
            continue;
        };
        let leader_alive = match live_start_us(rec.pid) {
            Some(actual) => actual == rec.start_us,
            None => false,
        };
        let group_has_survivors = !leader_alive
            && live_start_us(rec.pid).is_none()
            && pgid_alive(rec.pgid)
            && now_ms.saturating_sub(rec.created_unix_ms) <= STALE_FALLBACK_MS;
        if !leader_alive && !group_has_survivors {
            if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
            if let Some(cg) = &rec.cgroup_path {
                let _ = fs::remove_dir(cg);
            }
        }
    }
    removed
}

/// Checks whether any process currently belongs to Unix process group `pgid`
/// using `killpg(pgid, 0)` (safe existence probe, delivers no signal).
#[cfg(unix)]
pub fn os_pgid_alive(pgid: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    // SAFETY: signal 0 is an existence probe and delivers no signal; pgid > 1.
    let rc = unsafe { libc::killpg(pgid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
pub fn os_pgid_alive(_pgid: i32) -> bool {
    false
}

/// Attempts to place `pid` into an unprivileged Linux cgroup v2 leaf under the
/// current process's delegated cgroup hierarchy.
///
/// Never requires root privileges or privileged `systemd` units: if cgroup v2
/// delegation is unavailable or unwritable, returns `None` immediately so the
/// caller falls back to standard unprivileged `pgid` tracking.
#[cfg(target_os = "linux")]
pub fn try_join_unprivileged_cgroup(session_id: &str, pid: i32) -> Option<PathBuf> {
    if pid <= 1 {
        return None;
    }
    let self_cg = fs::read_to_string("/proc/self/cgroup").ok()?;
    let rel = self_cg
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?
        .trim();
    let base = Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
    let parent = base.join("waylode-cmds");
    if !parent.exists() && fs::create_dir(&parent).is_err() {
        return None;
    }
    let safe_sess: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let leaf = parent.join(format!("wl-{safe_sess}-{pid}"));
    if fs::create_dir(&leaf).is_err() {
        return None;
    }
    if fs::write(leaf.join("cgroup.procs"), format!("{pid}\n")).is_err() {
        let _ = fs::remove_dir(&leaf);
        return None;
    }
    Some(leaf)
}

#[cfg(not(target_os = "linux"))]
pub fn try_join_unprivileged_cgroup(_session_id: &str, _pid: i32) -> Option<PathBuf> {
    None
}

/// Reads live PIDs from a Linux cgroup v2 leaf's `cgroup.procs` file.
#[cfg(target_os = "linux")]
pub fn read_cgroup_pids(cgroup_path: &str) -> Option<Vec<i32>> {
    let text = fs::read_to_string(Path::new(cgroup_path).join("cgroup.procs")).ok()?;
    let pids: Vec<i32> = text
        .lines()
        .filter_map(|line| line.trim().parse::<i32>().ok())
        .filter(|&pid| pid > 1)
        .collect();
    Some(pids)
}

#[cfg(not(target_os = "linux"))]
pub fn read_cgroup_pids(_cgroup_path: &str) -> Option<Vec<i32>> {
    None
}

fn read_record(path: &Path) -> Option<PgroupRecord> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > RECORD_MAX_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let rec: PgroupRecord = serde_json::from_slice(&bytes).ok()?;
    rec.is_valid().then_some(rec)
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pid: i32, pgid: i32, start_us: u64, session: &str) -> PgroupRecord {
        PgroupRecord {
            version: RECORD_VERSION,
            pid,
            pgid,
            start_us,
            session_id: session.into(),
            command: "pytest".into(),
            cgroup_path: None,
            created_unix_ms: now_unix_ms(),
        }
    }

    #[test]
    fn register_list_and_unregister_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let rec = sample(4200, 4200, 123_456, "sess-codex-1");
        let path = register(temp.path(), &rec).unwrap();
        assert!(path.exists());

        let all = list_all(temp.path());
        assert_eq!(all, vec![rec.clone()]);
        assert_eq!(
            list_for_session(temp.path(), "sess-codex-1"),
            vec![rec.clone()]
        );
        assert!(list_for_session(temp.path(), "other-sess").is_empty());

        unregister(temp.path(), 4200, 123_456).unwrap();
        assert!(list_all(temp.path()).is_empty());
    }

    #[test]
    fn refuses_invalid_ids() {
        let temp = tempfile::tempdir().unwrap();
        for bad in [0, 1, -1] {
            let rec = sample(bad, 500, 10, "sess-1");
            assert!(register(temp.path(), &rec).is_err());
            let rec2 = sample(500, bad, 10, "sess-1");
            assert!(register(temp.path(), &rec2).is_err());
        }
    }

    #[test]
    fn prune_stale_verifies_start_time_and_group_survivors() {
        let temp = tempfile::tempdir().unwrap();
        let alive = sample(2001, 2001, 1000, "sess-a");
        let recycled = sample(2002, 2002, 1000, "sess-a");
        let reparented_survivor = sample(2003, 2003, 1000, "sess-a");
        let dead = sample(2004, 2004, 1000, "sess-a");
        for r in [&alive, &recycled, &reparented_survivor, &dead] {
            register(temp.path(), r).unwrap();
        }

        let pruned = prune_stale(
            temp.path(),
            &|pid| match pid {
                2001 => Some(1000), // exact match
                2002 => Some(9999), // recycled PID!
                _ => None,
            },
            &|pgid| pgid == 2003, // leader exited, worker still in pgid 2003
        );
        assert_eq!(pruned, 2, "recycled and dead records should be pruned");
        let kept: Vec<i32> = list_all(temp.path()).into_iter().map(|r| r.pid).collect();
        assert_eq!(kept, vec![2001, 2003]);
    }
}
