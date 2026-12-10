//! Silent loopback TCP port radar for live terminal sessions.
//!
//! Queries process file descriptors directly via OS kernel tables (`proc_pidinfo`
//! and `proc_pidfdinfo` on macOS, `/proc/<pid>/net/tcp{,6}` on Linux) without
//! spawning external `lsof` subprocesses, catching dev servers that omit URL
//! stdout lines.

/// Maximum candidate PIDs (session root + descendants/session members) inspected per probe.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const MAX_CANDIDATE_PIDS: usize = 64;

/// How long a host process-table snapshot is reused before rescanning.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const SNAPSHOT_TTL: std::time::Duration = std::time::Duration::from_secs(2);

/// Executable names of the agent CLIs a terminal can host. A port one of them
/// (or something it started) listens on is the agent's own plumbing, such as
/// agy's language server, and never a dev server the user is waiting for.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const AGENT_PROCESS_NAMES: [&str; 5] = ["agy", "claude", "codex", "grok", "manvi"];

/// One process as the probe sees it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Debug, Clone)]
struct ProcRow {
    pid: i32,
    ppid: i32,
    pgid: i32,
    name: String,
}

/// A single-pass snapshot of host process metadata shared across panes and
/// concurrent probes within [`SNAPSHOT_TTL`].
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Debug, Clone, Default)]
struct ProcessSnapshot {
    rows_by_pid: std::collections::HashMap<i32, ProcRow>,
    children_by_ppid: std::collections::HashMap<i32, Vec<i32>>,
    #[cfg(target_os = "macos")]
    pids_by_sid: std::collections::HashMap<i32, Vec<i32>>,
    #[cfg(target_os = "macos")]
    sid_by_pid: std::collections::HashMap<i32, i32>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl ProcessSnapshot {
    fn contains_pid(&self, pid: i32) -> bool {
        self.rows_by_pid.contains_key(&pid)
    }

    fn rows_for_candidates(&self, candidates: &[i32]) -> Vec<ProcRow> {
        candidates
            .iter()
            .filter_map(|pid| self.rows_by_pid.get(pid).cloned())
            .collect()
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn pid_is_alive(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    // SAFETY: signal 0 checks process existence without delivering a signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct SnapshotCacheState {
    snapshot: Option<std::sync::Arc<ProcessSnapshot>>,
    captured_at: Option<std::time::Instant>,
    refreshing: bool,
    generation: u64,
}

/// Short-lived process-table snapshot cache with singleflight coalescing so
/// concurrent or closely spaced probes across split panes perform at most one
/// full-host process scan per TTL window.
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct ProcessSnapshotCache {
    state: std::sync::Mutex<SnapshotCacheState>,
    condvar: std::sync::Condvar,
    ttl: std::time::Duration,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl ProcessSnapshotCache {
    fn new(ttl: std::time::Duration) -> Self {
        Self {
            state: std::sync::Mutex::new(SnapshotCacheState {
                snapshot: None,
                captured_at: None,
                refreshing: false,
                generation: 0,
            }),
            condvar: std::sync::Condvar::new(),
            ttl,
        }
    }

    fn get_or_refresh<F>(
        &self,
        required_live_pids: &[i32],
        scan: F,
    ) -> Option<std::sync::Arc<ProcessSnapshot>>
    where
        F: FnOnce() -> Option<ProcessSnapshot>,
    {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = std::time::Instant::now();
        if let (Some(snap), Some(captured_at)) = (&guard.snapshot, guard.captured_at) {
            if now.saturating_duration_since(captured_at) < self.ttl {
                let missing_live_root = required_live_pids
                    .iter()
                    .any(|&pid| !snap.contains_pid(pid) && pid_is_alive(pid));
                if !missing_live_root {
                    return Some(std::sync::Arc::clone(snap));
                }
            }
        }

        if guard.refreshing {
            let seen_gen = guard.generation;
            while guard.refreshing && guard.generation == seen_gen {
                guard = self
                    .condvar
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            return guard.snapshot.as_ref().map(std::sync::Arc::clone);
        }

        guard.refreshing = true;
        drop(guard);

        struct ResetOnDrop<'a> {
            cache: &'a ProcessSnapshotCache,
            completed: bool,
        }
        impl Drop for ResetOnDrop<'_> {
            fn drop(&mut self) {
                if !self.completed {
                    let mut guard = self
                        .cache
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.refreshing = false;
                    guard.generation = guard.generation.wrapping_add(1);
                    self.cache.condvar.notify_all();
                }
            }
        }

        let mut reset_guard = ResetOnDrop {
            cache: self,
            completed: false,
        };
        let scanned = scan().map(std::sync::Arc::new);

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.snapshot = scanned.as_ref().map(std::sync::Arc::clone);
        guard.captured_at = scanned.as_ref().map(|_| std::time::Instant::now());
        guard.refreshing = false;
        guard.generation = guard.generation.wrapping_add(1);
        reset_guard.completed = true;
        self.condvar.notify_all();
        scanned
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn global_snapshot_cache() -> &'static ProcessSnapshotCache {
    static CACHE: std::sync::OnceLock<ProcessSnapshotCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| ProcessSnapshotCache::new(SNAPSHOT_TTL))
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
static OS_SCAN_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Shells an agent runs its commands through. What starts under one is the
/// user's work (a dev server started with Claude's Bash tool), not the agent's.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const SHELL_PROCESS_NAMES: [&str; 10] = [
    "sh", "bash", "zsh", "dash", "ksh", "fish", "tcsh", "csh", "nu", "pwsh",
];

/// The pids in `rows` that belong to an agent CLI: the CLI itself, what it
/// spawns directly and their descendants, and a reparented helper still in a
/// process group the CLI leads. Ownership stops at a shell: an agent runs the
/// user's commands through `sh -c`, and a non-interactive shell does no job
/// control, so a dev server it starts sits in the agent's group yet is exactly
/// the port the tab's radar exists to find.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn agent_owned_pids(rows: &[ProcRow]) -> std::collections::HashSet<i32> {
    use std::collections::HashSet;
    let named = |row: &ProcRow, names: &[&str]| {
        names.iter().any(|name| row.name.eq_ignore_ascii_case(name))
    };
    let mut owned: HashSet<i32> = rows
        .iter()
        .filter(|r| named(r, &AGENT_PROCESS_NAMES))
        .map(|r| r.pid)
        .collect();
    let leaders: HashSet<i32> = owned.clone();
    loop {
        let before = owned.len();
        for row in rows {
            if named(row, &SHELL_PROCESS_NAMES) {
                continue;
            }
            let reparented_helper = row.ppid <= 1 && row.pgid > 1 && leaders.contains(&row.pgid);
            if owned.contains(&row.ppid) || reparented_helper {
                owned.insert(row.pid);
            }
        }
        if owned.len() == before {
            return owned;
        }
    }
}

/// Returns sorted, deduplicated TCP ports in `LISTEN` state bound to loopback
/// (`127.0.0.0/8`, `::1`) or wildcard (`0.0.0.0`, `::`) owned by `root_pid` or
/// its live session/descendant processes.
pub fn listening_loopback_ports_for_root_pid(root_pid: u32) -> Vec<u16> {
    if root_pid <= 1 {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    {
        macos::listening_ports(root_pid, global_snapshot_cache())
    }
    #[cfg(target_os = "linux")]
    {
        linux::listening_ports(root_pid, global_snapshot_cache())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = root_pid;
        Vec::new()
    }
}

/// Batched counterpart to [`listening_loopback_ports_for_root_pid`]: probes
/// multiple root PIDs using one shared host process-table snapshot.
pub fn listening_loopback_ports_for_root_pids(
    root_pids: &[u32],
) -> std::collections::HashMap<u32, Vec<u16>> {
    #[cfg(target_os = "macos")]
    {
        macos::listening_ports_batch(root_pids, global_snapshot_cache())
    }
    #[cfg(target_os = "linux")]
    {
        linux::listening_ports_batch(root_pids, global_snapshot_cache())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        root_pids.iter().map(|&pid| (pid, Vec::new())).collect()
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{ProcessSnapshot, ProcessSnapshotCache, MAX_CANDIDATE_PIDS};
    use crate::listeners::macos::{
        bound_addrs, for_each_listener, list_all_pids, short_bsdinfo, InSockInfo,
    };
    use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
    use std::net::IpAddr;

    pub(super) fn scan_os_snapshot() -> Option<ProcessSnapshot> {
        #[cfg(test)]
        super::OS_SCAN_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        let all_pids = list_all_pids()?;
        let mut rows_by_pid = HashMap::with_capacity(all_pids.len());
        let mut children_by_ppid: HashMap<i32, Vec<i32>> = HashMap::new();
        let mut pids_by_sid: HashMap<i32, Vec<i32>> = HashMap::new();
        let mut sid_by_pid: HashMap<i32, i32> = HashMap::with_capacity(all_pids.len());

        for pid in all_pids {
            if pid <= 1 {
                continue;
            }
            // SAFETY: `getsid` takes an integer PID and touches no memory.
            let sid = unsafe { libc::getsid(pid) };
            if sid > 1 {
                sid_by_pid.insert(pid, sid);
                pids_by_sid.entry(sid).or_default().push(pid);
            }
            if let Some(info) = short_bsdinfo(pid) {
                if let (Ok(ppid), Ok(pgid)) =
                    (i32::try_from(info.pbsi_ppid), i32::try_from(info.pbsi_pgid))
                {
                    if ppid > 1 {
                        children_by_ppid.entry(ppid).or_default().push(pid);
                    }
                    let name: Vec<u8> = info
                        .pbsi_comm
                        .iter()
                        .take_while(|c| **c != 0)
                        .map(|c| *c as u8)
                        .collect();
                    rows_by_pid.insert(
                        pid,
                        super::ProcRow {
                            pid,
                            ppid,
                            pgid,
                            name: String::from_utf8_lossy(&name).into_owned(),
                        },
                    );
                }
            }
        }

        Some(ProcessSnapshot {
            rows_by_pid,
            children_by_ppid,
            pids_by_sid,
            sid_by_pid,
        })
    }

    fn collect_candidate_pids_from_snapshot(
        snapshot: Option<&ProcessSnapshot>,
        root_pid: i32,
    ) -> Vec<i32> {
        let Some(snapshot) = snapshot else {
            return vec![root_pid];
        };

        let mut seen = HashSet::with_capacity(MAX_CANDIDATE_PIDS);
        let mut queue = VecDeque::with_capacity(MAX_CANDIDATE_PIDS);
        seen.insert(root_pid);
        queue.push_back(root_pid);

        let root_sid = snapshot
            .sid_by_pid
            .get(&root_pid)
            .copied()
            .unwrap_or_else(|| {
                // SAFETY: `getsid` takes an integer PID and touches no memory.
                unsafe { libc::getsid(root_pid) }
            });
        if root_sid == root_pid && root_sid > 1 {
            if let Some(members) = snapshot.pids_by_sid.get(&root_sid) {
                for &pid in members {
                    if seen.len() < MAX_CANDIDATE_PIDS && seen.insert(pid) {
                        queue.push_back(pid);
                    }
                }
            }
        }

        let mut ordered = Vec::with_capacity(seen.len().min(MAX_CANDIDATE_PIDS));
        while let Some(pid) = queue.pop_front() {
            ordered.push(pid);
            if ordered.len() >= MAX_CANDIDATE_PIDS {
                break;
            }
            if let Some(kids) = snapshot.children_by_ppid.get(&pid) {
                for &kid in kids {
                    if seen.len() < MAX_CANDIDATE_PIDS && seen.insert(kid) {
                        queue.push_back(kid);
                    }
                }
            }
        }
        ordered
    }

    fn is_loopback_or_wildcard_tcp(ini: &InSockInfo) -> bool {
        bound_addrs(ini).into_iter().any(|addr| match addr {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6
                        .to_ipv4_mapped()
                        .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
            }
        })
    }

    fn inspect_pid_sockets(pid: i32, out: &mut BTreeSet<u16>) {
        for_each_listener(pid, &mut |ini, port| {
            if is_loopback_or_wildcard_tcp(ini) {
                out.insert(port);
            }
        });
    }

    fn listening_ports_with_snapshot(root: i32, snapshot: Option<&ProcessSnapshot>) -> Vec<u16> {
        let mut ports = BTreeSet::new();
        let candidates = collect_candidate_pids_from_snapshot(snapshot, root);
        let rows = match snapshot {
            Some(snap) => snap.rows_for_candidates(&candidates),
            None => Vec::new(),
        };
        let agent_owned = super::agent_owned_pids(&rows);
        for pid in candidates {
            if !agent_owned.contains(&pid) {
                inspect_pid_sockets(pid, &mut ports);
            }
        }
        ports.into_iter().collect()
    }

    pub(super) fn listening_ports(root_pid: u32, cache: &ProcessSnapshotCache) -> Vec<u16> {
        let Ok(root) = i32::try_from(root_pid) else {
            return Vec::new();
        };
        if root <= 1 {
            return Vec::new();
        }
        let snapshot = cache.get_or_refresh(&[root], scan_os_snapshot);
        listening_ports_with_snapshot(root, snapshot.as_deref())
    }

    pub(super) fn listening_ports_batch(
        root_pids: &[u32],
        cache: &ProcessSnapshotCache,
    ) -> HashMap<u32, Vec<u16>> {
        let mut results = HashMap::with_capacity(root_pids.len());
        let mut valid_roots = Vec::with_capacity(root_pids.len());
        let mut seen = HashSet::with_capacity(root_pids.len());
        for &pid in root_pids {
            if !seen.insert(pid) {
                continue;
            }
            if let Ok(root) = i32::try_from(pid) {
                if root > 1 {
                    valid_roots.push(root);
                    continue;
                }
            }
            results.insert(pid, Vec::new());
        }
        if valid_roots.is_empty() {
            return results;
        }
        let snapshot = cache.get_or_refresh(&valid_roots, scan_os_snapshot);
        for root in valid_roots {
            if let Ok(pid) = u32::try_from(root) {
                results.insert(
                    pid,
                    listening_ports_with_snapshot(root, snapshot.as_deref()),
                );
            }
        }
        results
    }
}

#[cfg(any(target_os = "linux", all(unix, test)))]
use crate::listeners::MAX_FDS_PER_PID;

#[cfg(any(target_os = "linux", all(unix, test)))]
fn collect_socket_inodes_from_dir(
    fd_dir: &std::path::Path,
    inodes: &mut std::collections::HashSet<u64>,
) {
    const MAX_FD_DIR_ENTRIES: usize = 65_536;
    let Ok(entries) = std::fs::read_dir(fd_dir) else {
        return;
    };
    let mut inspected_sockets = 0usize;
    for entry in entries.flatten().take(MAX_FD_DIR_ENTRIES) {
        let Ok(target) = std::fs::read_link(entry.path()) else {
            continue;
        };
        let s = target.to_string_lossy();
        if let Some(ino_str) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
            inspected_sockets += 1;
            if inspected_sockets > MAX_FDS_PER_PID {
                break;
            }
            if let Ok(ino) = ino_str.parse::<u64>() {
                if ino > 0 {
                    inodes.insert(ino);
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{ProcessSnapshot, ProcessSnapshotCache, MAX_CANDIDATE_PIDS};
    use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
    use std::fs;
    use std::net::Ipv4Addr;

    fn parse_proc_stat(pid: u32) -> Option<super::ProcRow> {
        let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let open = text.find('(')?;
        let close = text.rfind(')')?;
        let mut rest = text.get(close + 2..)?.split_whitespace().skip(1);
        Some(super::ProcRow {
            pid: i32::try_from(pid).ok()?,
            ppid: rest.next()?.parse().ok()?,
            pgid: rest.next()?.parse().ok()?,
            name: text.get(open + 1..close)?.to_owned(),
        })
    }

    pub(super) fn scan_os_snapshot() -> Option<ProcessSnapshot> {
        #[cfg(test)]
        super::OS_SCAN_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        let mut rows_by_pid = HashMap::new();
        let mut children_by_ppid: HashMap<i32, Vec<i32>> = HashMap::new();
        if let Ok(entries) = fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                    continue;
                };
                if pid <= 1 {
                    continue;
                }
                if let Some(row) = parse_proc_stat(pid) {
                    if row.ppid > 1 {
                        children_by_ppid.entry(row.ppid).or_default().push(row.pid);
                    }
                    rows_by_pid.insert(row.pid, row);
                }
            }
        }
        Some(ProcessSnapshot {
            rows_by_pid,
            children_by_ppid,
        })
    }

    fn collect_candidate_pids_from_snapshot(
        snapshot: Option<&ProcessSnapshot>,
        root_pid: i32,
    ) -> Vec<i32> {
        let mut seen = HashSet::with_capacity(MAX_CANDIDATE_PIDS);
        let mut queue = VecDeque::with_capacity(MAX_CANDIDATE_PIDS);
        seen.insert(root_pid);
        queue.push_back(root_pid);

        let mut ordered = Vec::new();
        while let Some(pid) = queue.pop_front() {
            ordered.push(pid);
            if ordered.len() >= MAX_CANDIDATE_PIDS {
                break;
            }
            if let Some(kids) = snapshot.and_then(|snap| snap.children_by_ppid.get(&pid)) {
                for &kid in kids {
                    if seen.len() < MAX_CANDIDATE_PIDS && seen.insert(kid) {
                        queue.push_back(kid);
                    }
                }
            }
        }
        ordered
    }

    fn collect_socket_inodes(pids: &[u32]) -> HashSet<u64> {
        let mut inodes = HashSet::new();
        for &pid in pids {
            super::collect_socket_inodes_from_dir(
                std::path::Path::new(&format!("/proc/{pid}/fd")),
                &mut inodes,
            );
        }
        inodes
    }

    fn is_loopback_or_wildcard_hex_v4(hex_ip: &str) -> bool {
        let Ok(raw) = u32::from_str_radix(hex_ip, 16) else {
            return false;
        };
        let addr = Ipv4Addr::from(u32::from_be(raw.to_be()));
        // `/proc/net/tcp` stores IPv4 in host-endian hex (`0100007F` on LE for `127.0.0.1`).
        let host_bytes = raw.to_ne_bytes();
        let host_addr = Ipv4Addr::from(host_bytes);
        let _ = addr;
        host_addr.is_loopback() || host_addr.is_unspecified()
    }

    fn is_loopback_or_wildcard_hex_v6(hex_ip: &str) -> bool {
        if hex_ip.len() != 32 {
            return false;
        }
        if hex_ip.chars().all(|c| c == '0') {
            return true;
        }
        // `::1` in `/proc/net/tcp6` on little-endian is `00000000000000000000000001000000`
        // and on big-endian is `00000000000000000000000000000001`.
        let lower = hex_ip.to_ascii_lowercase();
        if lower == "00000000000000000000000001000000"
            || lower == "00000000000000000000000000000001"
        {
            return true;
        }
        // IPv4-mapped `::ffff:x.x.x.x`
        if let Some(v4) = lower.strip_prefix("0000000000000000ffff0000") {
            return is_loopback_or_wildcard_hex_v4(v4);
        }
        false
    }

    fn scan_proc_net_tcp(path: &str, ipv6: bool, inodes: &HashSet<u64>, out: &mut BTreeSet<u16>) {
        let Ok(content) = fs::read_to_string(path) else {
            return;
        };
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                continue;
            }
            // State `0A` == TCP_LISTEN
            if !cols[3].eq_ignore_ascii_case("0a") {
                continue;
            }
            let Ok(inode) = cols[9].parse::<u64>() else {
                continue;
            };
            if !inodes.contains(&inode) {
                continue;
            }
            let Some((hex_ip, hex_port)) = cols[1].split_once(':') else {
                continue;
            };
            let Ok(port) = u16::from_str_radix(hex_port, 16) else {
                continue;
            };
            if port == 0 {
                continue;
            }
            let ok = if ipv6 {
                is_loopback_or_wildcard_hex_v6(hex_ip)
            } else {
                is_loopback_or_wildcard_hex_v4(hex_ip)
            };
            if ok {
                out.insert(port);
            }
        }
    }

    fn listening_ports_with_snapshot(
        root_pid: u32,
        snapshot: Option<&ProcessSnapshot>,
    ) -> Vec<u16> {
        let Ok(root) = i32::try_from(root_pid) else {
            return Vec::new();
        };
        if root <= 1 {
            return Vec::new();
        }
        let candidates = collect_candidate_pids_from_snapshot(snapshot, root);
        let rows = match snapshot {
            Some(snap) => snap.rows_for_candidates(&candidates),
            None => Vec::new(),
        };
        let agent_owned = super::agent_owned_pids(&rows);
        let pids: Vec<u32> = candidates
            .into_iter()
            .filter(|pid| !agent_owned.contains(pid))
            .filter_map(|pid| u32::try_from(pid).ok())
            .collect();
        let inodes = collect_socket_inodes(&pids);
        if inodes.is_empty() {
            return Vec::new();
        }
        let mut ports = BTreeSet::new();
        scan_proc_net_tcp(
            &format!("/proc/{root_pid}/net/tcp"),
            false,
            &inodes,
            &mut ports,
        );
        scan_proc_net_tcp(
            &format!("/proc/{root_pid}/net/tcp6"),
            true,
            &inodes,
            &mut ports,
        );
        ports.into_iter().collect()
    }

    pub(super) fn listening_ports(root_pid: u32, cache: &ProcessSnapshotCache) -> Vec<u16> {
        let Ok(root) = i32::try_from(root_pid) else {
            return Vec::new();
        };
        if root <= 1 {
            return Vec::new();
        }
        let snapshot = cache.get_or_refresh(&[root], scan_os_snapshot);
        listening_ports_with_snapshot(root_pid, snapshot.as_deref())
    }

    pub(super) fn listening_ports_batch(
        root_pids: &[u32],
        cache: &ProcessSnapshotCache,
    ) -> HashMap<u32, Vec<u16>> {
        let mut results = HashMap::with_capacity(root_pids.len());
        let mut valid_roots = Vec::with_capacity(root_pids.len());
        let mut seen = HashSet::with_capacity(root_pids.len());
        for &pid in root_pids {
            if !seen.insert(pid) {
                continue;
            }
            if let Ok(root) = i32::try_from(pid) {
                if root > 1 {
                    valid_roots.push(root);
                    continue;
                }
            }
            results.insert(pid, Vec::new());
        }
        if valid_roots.is_empty() {
            return results;
        }
        let snapshot = cache.get_or_refresh(&valid_roots, scan_os_snapshot);
        for root in valid_roots {
            if let Ok(pid) = u32::try_from(root) {
                results.insert(pid, listening_ports_with_snapshot(pid, snapshot.as_deref()));
            }
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use super::listening_loopback_ports_for_root_pid;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use crate::procguard::LockedSpawn;
    // The tests that bind sockets run on macOS and Linux only.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use std::net::{TcpListener, UdpSocket};

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn detects_live_loopback_and_wildcard_tcp_listeners_and_drops_closed_ports() {
        let lo = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let lo_port = lo.local_addr().expect("loopback addr").port();

        let any = TcpListener::bind("0.0.0.0:0").expect("bind wildcard listener");
        let any_port = any.local_addr().expect("wildcard addr").port();

        let v6 = TcpListener::bind("[::1]:0").ok();
        let v6_port = v6
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port());

        let ports = listening_loopback_ports_for_root_pid(std::process::id());
        assert!(
            ports.contains(&lo_port),
            "expected loopback port {lo_port} in {ports:?}"
        );
        assert!(
            ports.contains(&any_port),
            "expected wildcard port {any_port} in {ports:?}"
        );
        if let Some(p6) = v6_port {
            assert!(
                ports.contains(&p6),
                "expected IPv6 loopback port {p6} in {ports:?}"
            );
        }
        let mut sorted = ports.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(ports, sorted, "ports must be sorted and deduplicated");

        drop(lo);
        let after_drop = listening_loopback_ports_for_root_pid(std::process::id());
        assert!(
            !after_drop.contains(&lo_port),
            "closed port {lo_port} must no longer appear in {after_drop:?}"
        );
        assert!(
            after_drop.contains(&any_port),
            "still-open port {any_port} must remain in {after_drop:?}"
        );
    }

    /// Not a test on its own: the child the next test starts (a hard link of
    /// this test binary under another name) runs it to hold a listener open.
    #[test]
    #[ignore = "child-process helper, started by the test below"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn port_probe_listener_helper() {
        let Some(path) = std::env::var_os("GITPULSE_PORT_PROBE_HELPER_FILE") else {
            return;
        };
        let listener = TcpListener::bind("127.0.0.1:0").expect("helper listener");
        let port = listener.local_addr().unwrap().port();
        std::fs::write(&path, port.to_string()).expect("helper port file");
        std::thread::sleep(std::time::Duration::from_secs(120));
        drop(listener);
    }

    /// Starts this test binary, linked under `program`, holding a listener.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn start_listener_named(program: &str) -> (std::process::Child, u16, tempfile::TempDir) {
        let exe = std::env::current_exe().expect("test exe");
        // Beside the test binary, so the hard link stays on its filesystem.
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).expect("link dir");
        let linked = dir.path().join(program);
        std::fs::hard_link(&exe, &linked).expect("hard link test binary");
        let port_file = dir.path().join("port");
        let child = std::process::Command::new(&linked)
            .args([
                "--exact",
                "terminal::port_probe::tests::port_probe_listener_helper",
                "--ignored",
                "--test-threads=1",
            ])
            .env("GITPULSE_PORT_PROBE_HELPER_FILE", &port_file)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn_locked()
            .expect("start listener child");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        let port = loop {
            if let Some(port) = std::fs::read_to_string(&port_file)
                .ok()
                .and_then(|text| text.trim().parse::<u16>().ok())
            {
                break port;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the listener child never reported its port"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        (child, port, dir)
    }

    /// The incident's shape: the tab's root is a shell, agy was typed into it,
    /// and agy holds a listener of its own. Probed from the shell, as the tab
    /// is, agy's port is not a dev server; a server the same shell started is.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn from_a_shell_root_agys_own_listener_is_not_a_dev_server_but_the_shells_server_is() {
        let exe = std::env::current_exe().expect("test exe");
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).expect("link dir");
        for name in ["agy", "devsrv"] {
            std::fs::hard_link(&exe, dir.path().join(name)).expect("hard link test binary");
        }
        let helper = "--exact terminal::port_probe::tests::port_probe_listener_helper --ignored --test-threads=1";
        // `; wait` keeps the shell as the parent of both, as a tab's shell is.
        let script = format!(
            "GITPULSE_PORT_PROBE_HELPER_FILE=\"$1/agy.port\" \"$1/agy\" {helper} >/dev/null 2>&1 & \
             GITPULSE_PORT_PROBE_HELPER_FILE=\"$1/devsrv.port\" \"$1/devsrv\" {helper} >/dev/null 2>&1 & wait"
        );
        use std::os::unix::process::CommandExt;
        // Its own process group, as a tab's shell has, so it and both
        // listeners end together below.
        let mut shell = std::process::Command::new("/bin/sh")
            .args(["-c", &script, "sh"])
            .arg(dir.path())
            .process_group(0)
            .spawn_locked()
            .expect("start the tab's shell");
        let port_of = |name: &str| {
            std::fs::read_to_string(dir.path().join(format!("{name}.port")))
                .ok()
                .and_then(|text| text.trim().parse::<u16>().ok())
        };
        let ready = crate::test_support::wait_until(std::time::Duration::from_secs(90), || {
            port_of("agy").is_some() && port_of("devsrv").is_some()
        });
        let (agy_port, server_port) = (port_of("agy"), port_of("devsrv"));
        let seen = listening_loopback_ports_for_root_pid(shell.id());
        let group = i32::try_from(shell.id()).unwrap();
        // SAFETY: a signal to the process group this test created; it holds
        // only the shell and the two listeners it started.
        unsafe {
            libc::kill(-group, libc::SIGTERM);
        }
        let _ = shell.kill();
        let _ = shell.wait();
        assert!(ready, "the listeners never reported their ports");
        let (agy_port, server_port) = (agy_port.unwrap(), server_port.unwrap());
        assert!(
            seen.contains(&server_port),
            "the shell's server {server_port} is a dev server: {seen:?}"
        );
        assert!(
            !seen.contains(&agy_port),
            "agy's own port {agy_port} was offered as a dev server: {seen:?}"
        );
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn a_listener_owned_by_an_agent_cli_is_not_a_dev_server_port() {
        let (mut agent, agent_port, _agent_dir) = start_listener_named("agy");
        let (mut server, server_port, _server_dir) = start_listener_named("devsrv");
        let seen_agent = listening_loopback_ports_for_root_pid(agent.id());
        let seen_server = listening_loopback_ports_for_root_pid(server.id());
        let _ = agent.kill();
        let _ = server.kill();
        let _ = agent.wait();
        let _ = server.wait();
        assert_eq!(
            seen_server,
            vec![server_port],
            "a dev server by any other name is still one"
        );
        assert!(
            !seen_agent.contains(&agent_port),
            "agy's own port {agent_port} was offered as a dev server: {seen_agent:?}"
        );
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn agent_ownership_follows_name_descent_and_the_agents_process_group() {
        let row = |pid, ppid, pgid, name: &str| super::ProcRow {
            pid,
            ppid,
            pgid,
            name: name.to_owned(),
        };
        let rows = [
            row(10, 1, 10, "zsh"),
            row(20, 10, 20, "agy"),
            row(21, 20, 20, "language_server"),
            // Reparented to launchd but still in agy's group.
            row(22, 1, 20, "helper"),
            row(23, 21, 23, "deeper"),
            row(30, 10, 30, "node"),
        ];
        let owned = super::agent_owned_pids(&rows);
        let mut owned: Vec<i32> = owned.into_iter().collect();
        owned.sort_unstable();
        assert_eq!(owned, vec![20, 21, 22, 23]);
    }

    /// What an agent runs through a shell is the user's work, not the agent's
    /// plumbing: a dev server Claude starts with its Bash tool (`zsh -c "npm
    /// run dev"`, in Claude's process group because a non-interactive shell
    /// does no job control) is exactly what the tab's port radar exists to
    /// find. Only what the agent spawns directly, or a reparented helper left
    /// in its group, is the agent's own.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn what_an_agent_runs_through_a_shell_is_not_agent_owned() {
        let row = |pid, ppid, pgid, name: &str| super::ProcRow {
            pid,
            ppid,
            pgid,
            name: name.to_owned(),
        };
        let rows = [
            row(10, 1, 10, "zsh"),
            row(20, 10, 20, "claude"),
            row(21, 20, 20, "language_server"),
            row(40, 20, 20, "zsh"),
            row(41, 40, 20, "node"),
            row(42, 41, 20, "esbuild"),
            row(50, 20, 20, "bash"),
            row(51, 50, 51, "vite"),
        ];
        let mut owned: Vec<i32> = super::agent_owned_pids(&rows).into_iter().collect();
        owned.sort_unstable();
        assert_eq!(owned, vec![20, 21]);
    }

    #[test]
    fn returns_empty_for_zero_or_nonexistent_pid() {
        assert!(listening_loopback_ports_for_root_pid(0).is_empty());
        assert!(listening_loopback_ports_for_root_pid(u32::MAX).is_empty());
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn detects_listener_beyond_256_open_sockets() {
        let mut filler = Vec::with_capacity(300);
        for _ in 0..300 {
            let Ok(sock) = UdpSocket::bind("127.0.0.1:0") else {
                break;
            };
            filler.push(sock);
        }
        assert!(
            filler.len() >= 260,
            "test must hold >256 open sockets before binding TCP listener (opened {})",
            filler.len()
        );
        let listener =
            TcpListener::bind("127.0.0.1:0").expect("bind TCP listener after >256 sockets");
        let port = listener.local_addr().expect("listener addr").port();

        let ports = listening_loopback_ports_for_root_pid(std::process::id());
        assert!(
            ports.contains(&port),
            "expected high-FD loopback port {port} in {ports:?} with {} open sockets",
            filler.len()
        );
        drop(listener);
        drop(filler);
    }

    #[test]
    #[cfg(unix)]
    fn collect_socket_inodes_counts_sockets_not_non_socket_fds() {
        let dir = tempfile::tempdir().expect("temp fd dir");
        for idx in 0..(super::MAX_FDS_PER_PID + 32) {
            std::os::unix::fs::symlink("/dev/null", dir.path().join(format!("{idx:05}")))
                .expect("non-socket fd symlink");
        }
        std::os::unix::fs::symlink("socket:[424242]", dir.path().join("99999"))
            .expect("socket fd symlink");
        let mut inodes = std::collections::HashSet::new();
        super::collect_socket_inodes_from_dir(dir.path(), &mut inodes);
        assert!(
            inodes.contains(&424242),
            "socket beyond MAX_FDS_PER_PID non-socket FDs must still be found: {inodes:?}"
        );
    }

    /// The listener lives in a separate process of the same user, as a real
    /// model server does: the lookup must say Ours, or the owner check would
    /// turn local AI off for everyone.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn a_listener_in_a_separate_same_user_process_is_ours() {
        let (mut child, port, _dir) = start_listener_named("ollama-stand-in");
        let owner = crate::listeners::listener_owner("127.0.0.1".parse().unwrap(), port);
        let _ = child.kill();
        let _ = child.wait();
        match owner {
            crate::listeners::ListenerOwner::Ours(pid) => {
                if cfg!(target_os = "macos") {
                    assert_eq!(pid, Some(child.id()), "named the child's pid");
                }
            }
            other => panic!("a same-user child's listener must be Ours, got {other:?}"),
        }
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn batched_probe_performs_only_one_os_scan_per_ttl_window() {
        let (mut srv_a, port_a, _dir_a) = start_listener_named("devsrv-a");
        let (mut srv_b, port_b, _dir_b) = start_listener_named("devsrv-b");
        let (mut agent, agent_port, _dir_agent) = start_listener_named("agy");

        let cache = super::ProcessSnapshotCache::new(std::time::Duration::from_secs(10));
        let pids = [srv_a.id(), srv_b.id(), agent.id()];
        let before = super::OS_SCAN_COUNT.load(std::sync::atomic::Ordering::SeqCst);

        #[cfg(target_os = "macos")]
        let first = super::macos::listening_ports_batch(&pids, &cache);
        #[cfg(target_os = "linux")]
        let first = super::linux::listening_ports_batch(&pids, &cache);

        let after_first = super::OS_SCAN_COUNT.load(std::sync::atomic::Ordering::SeqCst);

        #[cfg(target_os = "macos")]
        let second = super::macos::listening_ports_batch(&pids, &cache);
        #[cfg(target_os = "linux")]
        let second = super::linux::listening_ports_batch(&pids, &cache);

        let after_second = super::OS_SCAN_COUNT.load(std::sync::atomic::Ordering::SeqCst);

        let _ = srv_a.kill();
        let _ = srv_b.kill();
        let _ = agent.kill();
        let _ = srv_a.wait();
        let _ = srv_b.wait();
        let _ = agent.wait();

        assert_eq!(
            after_first - before,
            1,
            "batched probe across 3 live sessions must perform exactly one OS process scan"
        );
        assert_eq!(
            after_second - before,
            1,
            "second batched probe within the TTL window must reuse the cached snapshot"
        );
        assert_eq!(first.get(&srv_a.id()), Some(&vec![port_a]));
        assert_eq!(first.get(&srv_b.id()), Some(&vec![port_b]));
        assert!(
            !first
                .get(&agent.id())
                .is_some_and(|ports| ports.contains(&agent_port)),
            "agent-owned port {agent_port} must still be excluded in batched probes: {first:?}"
        );
        assert_eq!(first, second);
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn snapshot_cache_coalesces_concurrent_singleflight_and_refreshes_after_ttl() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};
        use std::time::Duration;

        let cache = Arc::new(super::ProcessSnapshotCache::new(Duration::from_millis(60)));
        let scan_count = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(4));
        let self_pid = i32::try_from(std::process::id()).unwrap();

        let handles: Vec<_> = (0..4)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let scan_count = Arc::clone(&scan_count);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    cache.get_or_refresh(&[self_pid], || {
                        scan_count.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(25));
                        let mut snap = super::ProcessSnapshot::default();
                        snap.rows_by_pid.insert(
                            self_pid,
                            super::ProcRow {
                                pid: self_pid,
                                ppid: 1,
                                pgid: self_pid,
                                name: "test".to_owned(),
                            },
                        );
                        Some(snap)
                    })
                })
            })
            .collect();

        for handle in handles {
            let snap = handle.join().expect("thread finished").expect("snapshot");
            assert!(snap.contains_pid(self_pid));
        }
        assert_eq!(
            scan_count.load(Ordering::SeqCst),
            1,
            "four concurrent callers on a cold cache must coalesce into one scan"
        );

        std::thread::sleep(Duration::from_millis(80));
        let refreshed = cache.get_or_refresh(&[self_pid], || {
            scan_count.fetch_add(1, Ordering::SeqCst);
            let mut snap = super::ProcessSnapshot::default();
            snap.rows_by_pid.insert(
                self_pid,
                super::ProcRow {
                    pid: self_pid,
                    ppid: 1,
                    pgid: self_pid,
                    name: "test".to_owned(),
                },
            );
            Some(snap)
        });
        assert!(refreshed.is_some());
        assert_eq!(
            scan_count.load(Ordering::SeqCst),
            2,
            "cache must rescan once TTL has expired"
        );
    }

    #[test]
    fn listening_loopback_ports_for_root_pids_handles_zero_and_deduplicates() {
        let map = super::listening_loopback_ports_for_root_pids(&[0, 1, u32::MAX, 0]);
        assert_eq!(map.get(&0), Some(&Vec::new()));
        assert_eq!(map.get(&1), Some(&Vec::new()));
        assert_eq!(map.get(&u32::MAX), Some(&Vec::new()));
        assert_eq!(map.len(), 3);
    }
}
