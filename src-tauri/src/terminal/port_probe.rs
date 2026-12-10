//! Silent loopback TCP port radar for live terminal sessions.
//!
//! Queries process file descriptors directly via OS kernel tables (`proc_pidinfo`
//! and `proc_pidfdinfo` on macOS, `/proc/<pid>/net/tcp{,6}` on Linux) without
//! spawning external `lsof` subprocesses, catching dev servers that omit URL
//! stdout lines.

/// Maximum candidate PIDs (session root + descendants/session members) inspected per probe.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const MAX_CANDIDATE_PIDS: usize = 64;

/// Lifetime of a cached host process-table snapshot shared across concurrent
/// and closely timed pane probes. Socket descriptor inspection stays live per
/// probe so newly bound or closed ports are never masked by stale socket data.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const PROC_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2);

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

/// Cached snapshot of the host process table captured from a single OS scan.
///
/// Shared across concurrent and closely timed `listening_loopback_ports_for_root_pid`
/// calls within [`PROC_CACHE_TTL`] so multi-pane split layouts do not repeat
/// full-host process scans on every port radar tick.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Debug)]
struct ProcTableSnapshot {
    captured_at: std::time::Instant,
    rows_by_pid: std::collections::HashMap<i32, ProcRow>,
    children_by_ppid: std::collections::HashMap<i32, Vec<i32>>,
    #[cfg(target_os = "macos")]
    sid_by_pid: std::collections::HashMap<i32, i32>,
    #[cfg(target_os = "macos")]
    pids_by_sid: std::collections::HashMap<i32, Vec<i32>>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct ProcCacheState {
    snapshot: Option<std::sync::Arc<ProcTableSnapshot>>,
    in_flight: bool,
}

/// In-process singleflight cache for [`ProcTableSnapshot`].
///
/// At most one thread scans the host process table at a time; concurrent
/// callers wait on the condition variable and reuse the published snapshot
/// once it completes. If a requested `root_pid` is absent from a cached
/// snapshot (for example, a freshly spawned session), the cache triggers a
/// fresh scan so new processes are not hidden behind the TTL.
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct ProcTableCache {
    state: std::sync::Mutex<ProcCacheState>,
    condvar: std::sync::Condvar,
    ttl: std::time::Duration,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl ProcTableCache {
    fn new(ttl: std::time::Duration) -> Self {
        Self {
            state: std::sync::Mutex::new(ProcCacheState {
                snapshot: None,
                in_flight: false,
            }),
            condvar: std::sync::Condvar::new(),
            ttl,
        }
    }

    fn get_or_scan<F>(
        &self,
        required_pid: i32,
        mut scan: F,
    ) -> Option<std::sync::Arc<ProcTableSnapshot>>
    where
        F: FnMut() -> Option<ProcTableSnapshot>,
    {
        use std::sync::Arc;
        use std::time::Instant;

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let now = Instant::now();
            if let Some(ref snap) = guard.snapshot {
                let fresh = now.saturating_duration_since(snap.captured_at) < self.ttl;
                if fresh && snap.rows_by_pid.contains_key(&required_pid) {
                    return Some(Arc::clone(snap));
                }
            }
            if guard.in_flight {
                guard = self
                    .condvar
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            }

            // Become the singleflight leader for this host scan.
            guard.in_flight = true;
            drop(guard);

            // Ensure `in_flight` is always cleared and waiting threads are
            // notified even if `scan` panics.
            struct InFlightGuard<'a> {
                cache: &'a ProcTableCache,
                completed: bool,
            }
            impl Drop for InFlightGuard<'_> {
                fn drop(&mut self) {
                    if !self.completed {
                        let mut g = self
                            .cache
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        g.in_flight = false;
                        self.cache.condvar.notify_all();
                    }
                }
            }

            let mut reset_guard = InFlightGuard {
                cache: self,
                completed: false,
            };
            let scanned = scan().map(Arc::new);

            let mut g = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(ref snap) = scanned {
                g.snapshot = Some(Arc::clone(snap));
            }
            g.in_flight = false;
            reset_guard.completed = true;
            self.condvar.notify_all();
            return scanned;
        }
    }

    #[cfg(test)]
    fn clear(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.snapshot = None;
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn global_proc_cache() -> &'static ProcTableCache {
    static CACHE: std::sync::OnceLock<ProcTableCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| ProcTableCache::new(PROC_CACHE_TTL))
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
static HOST_PROC_SCAN_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn cached_proc_snapshot<F>(
    required_pid: i32,
    mut scan: F,
) -> Option<std::sync::Arc<ProcTableSnapshot>>
where
    F: FnMut() -> Option<ProcTableSnapshot>,
{
    global_proc_cache().get_or_scan(required_pid, || {
        #[cfg(test)]
        HOST_PROC_SCAN_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        scan()
    })
}

/// Returns sorted, deduplicated TCP ports in `LISTEN` state bound to loopback
/// (`127.0.0.0/8`, `::1`) or wildcard (`0.0.0.0`, `::`) owned by `root_pid` or
/// its live session/descendant processes.
pub fn listening_loopback_ports_for_root_pid(root_pid: u32) -> Vec<u16> {
    if root_pid == 0 {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    {
        macos::listening_ports(root_pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux::listening_ports(root_pid)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = root_pid;
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{ProcRow, ProcTableSnapshot, MAX_CANDIDATE_PIDS};
    use crate::listeners::macos::{
        bound_addrs, for_each_listener, list_all_pids, short_bsdinfo, InSockInfo, ProcBsdShortInfo,
    };
    use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
    use std::net::IpAddr;
    use std::time::Instant;

    fn proc_row_from_bsdinfo(pid: i32, info: &ProcBsdShortInfo) -> Option<ProcRow> {
        let name: Vec<u8> = info
            .pbsi_comm
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        Some(ProcRow {
            pid,
            ppid: i32::try_from(info.pbsi_ppid).ok()?,
            pgid: i32::try_from(info.pbsi_pgid).ok()?,
            name: String::from_utf8_lossy(&name).into_owned(),
        })
    }

    fn scan_proc_table() -> Option<ProcTableSnapshot> {
        let captured_at = Instant::now();
        let all_pids = list_all_pids()?;
        let mut seen_pids = HashSet::with_capacity(all_pids.len());
        let mut rows_by_pid = HashMap::with_capacity(all_pids.len());
        let mut children_by_ppid: HashMap<i32, Vec<i32>> = HashMap::new();
        let mut sid_by_pid = HashMap::with_capacity(all_pids.len());
        let mut pids_by_sid: HashMap<i32, Vec<i32>> = HashMap::new();

        for pid in all_pids {
            if pid <= 1 || !seen_pids.insert(pid) {
                continue;
            }
            // SAFETY: `getsid` takes an integer PID and touches no memory.
            let sid = unsafe { libc::getsid(pid) };
            if sid > 1 {
                sid_by_pid.insert(pid, sid);
                pids_by_sid.entry(sid).or_default().push(pid);
            }
            if let Some(info) = short_bsdinfo(pid) {
                if let Some(row) = proc_row_from_bsdinfo(pid, &info) {
                    if row.ppid > 1 {
                        children_by_ppid.entry(row.ppid).or_default().push(pid);
                    }
                    rows_by_pid.insert(pid, row);
                }
            }
        }

        Some(ProcTableSnapshot {
            captured_at,
            rows_by_pid,
            children_by_ppid,
            sid_by_pid,
            pids_by_sid,
        })
    }

    fn collect_candidate_pids(snapshot: &ProcTableSnapshot, root_pid: i32) -> Vec<i32> {
        let mut seen = HashSet::with_capacity(MAX_CANDIDATE_PIDS);
        let mut queue = VecDeque::with_capacity(MAX_CANDIDATE_PIDS);
        seen.insert(root_pid);
        queue.push_back(root_pid);

        let match_session = root_pid > 1 && snapshot.sid_by_pid.get(&root_pid) == Some(&root_pid);
        if match_session {
            if let Some(members) = snapshot.pids_by_sid.get(&root_pid) {
                for &pid in members {
                    if seen.len() >= MAX_CANDIDATE_PIDS {
                        break;
                    }
                    if seen.insert(pid) {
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

    pub(super) fn listening_ports(root_pid: u32) -> Vec<u16> {
        let Ok(root) = i32::try_from(root_pid) else {
            return Vec::new();
        };
        if root <= 1 {
            return Vec::new();
        }
        let mut ports = BTreeSet::new();
        let (candidates, rows) =
            if let Some(snapshot) = super::cached_proc_snapshot(root, scan_proc_table) {
                let candidates = collect_candidate_pids(&snapshot, root);
                let rows: Vec<ProcRow> = candidates
                    .iter()
                    .filter_map(|pid| snapshot.rows_by_pid.get(pid).cloned())
                    .collect();
                (candidates, rows)
            } else {
                let rows: Vec<ProcRow> = short_bsdinfo(root)
                    .and_then(|info| proc_row_from_bsdinfo(root, &info))
                    .into_iter()
                    .collect();
                (vec![root], rows)
            };
        let agent_owned = super::agent_owned_pids(&rows);
        for pid in candidates {
            if !agent_owned.contains(&pid) {
                inspect_pid_sockets(pid, &mut ports);
            }
        }
        ports.into_iter().collect()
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
    use super::{ProcRow, ProcTableSnapshot, MAX_CANDIDATE_PIDS};
    use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
    use std::fs;
    use std::net::Ipv4Addr;
    use std::time::Instant;

    fn parse_proc_stat(pid: u32) -> Option<ProcRow> {
        let pid_i32 = i32::try_from(pid).ok()?;
        let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let open = text.find('(')?;
        let close = text.rfind(')')?;
        let name = text.get(open + 1..close)?.to_owned();
        let mut rest = text.get(close + 2..)?.split_whitespace();
        let _state = rest.next()?;
        let ppid = rest.next()?.parse::<i32>().ok()?;
        let pgid = rest.next()?.parse::<i32>().ok()?;
        Some(ProcRow {
            pid: pid_i32,
            ppid,
            pgid,
            name,
        })
    }

    fn scan_proc_table() -> Option<ProcTableSnapshot> {
        let captured_at = Instant::now();
        let entries = fs::read_dir("/proc").ok()?;
        let mut rows_by_pid = HashMap::new();
        let mut children_by_ppid: HashMap<i32, Vec<i32>> = HashMap::new();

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

        Some(ProcTableSnapshot {
            captured_at,
            rows_by_pid,
            children_by_ppid,
        })
    }

    fn collect_candidate_pids(snapshot: &ProcTableSnapshot, root_pid: i32) -> Vec<i32> {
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

    pub(super) fn listening_ports(root_pid: u32) -> Vec<u16> {
        let Ok(root) = i32::try_from(root_pid) else {
            return Vec::new();
        };
        if root <= 1 {
            return Vec::new();
        }
        let (candidates, rows) =
            if let Some(snapshot) = super::cached_proc_snapshot(root, scan_proc_table) {
                let candidates = collect_candidate_pids(&snapshot, root);
                let rows: Vec<ProcRow> = candidates
                    .iter()
                    .filter_map(|pid| snapshot.rows_by_pid.get(pid).cloned())
                    .collect();
                (candidates, rows)
            } else {
                let rows: Vec<ProcRow> = parse_proc_stat(root_pid).into_iter().collect();
                (vec![root], rows)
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
    fn proc_table_cache_coalesces_concurrent_scans_and_refreshes_for_missing_pid_or_expiry() {
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};
        use std::time::{Duration, Instant};

        let make_snapshot = |pids: &[i32]| {
            let mut rows_by_pid = HashMap::new();
            for &pid in pids {
                rows_by_pid.insert(
                    pid,
                    super::ProcRow {
                        pid,
                        ppid: 1,
                        pgid: pid,
                        name: format!("proc-{pid}"),
                    },
                );
            }
            super::ProcTableSnapshot {
                captured_at: Instant::now(),
                rows_by_pid,
                children_by_ppid: HashMap::new(),
                #[cfg(target_os = "macos")]
                sid_by_pid: HashMap::new(),
                #[cfg(target_os = "macos")]
                pids_by_sid: HashMap::new(),
            }
        };

        let cache = Arc::new(super::ProcTableCache::new(Duration::from_secs(2)));
        let scans = Arc::new(AtomicUsize::new(0));
        let threads = 6;
        let barrier = Arc::new(Barrier::new(threads));

        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let cache = Arc::clone(&cache);
            let scans = Arc::clone(&scans);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                cache
                    .get_or_scan(100, || {
                        scans.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(40));
                        Some(make_snapshot(&[100, 200]))
                    })
                    .expect("snapshot must be returned")
            }));
        }
        for handle in handles {
            let snap = handle.join().expect("worker joined");
            assert!(snap.rows_by_pid.contains_key(&100));
        }
        assert_eq!(
            scans.load(Ordering::SeqCst),
            1,
            "concurrent callers within TTL must share a single host scan"
        );

        // Requesting a newly spawned PID absent from the snapshot must force a fresh scan.
        let snap = cache
            .get_or_scan(300, || {
                scans.fetch_add(1, Ordering::SeqCst);
                Some(make_snapshot(&[100, 200, 300]))
            })
            .expect("fresh snapshot for missing pid");
        assert!(snap.rows_by_pid.contains_key(&300));
        assert_eq!(
            scans.load(Ordering::SeqCst),
            2,
            "missing root_pid must trigger a fresh scan"
        );

        // Once the TTL expires, the next call must trigger a fresh scan.
        let short_cache = super::ProcTableCache::new(Duration::from_millis(20));
        let short_scans = AtomicUsize::new(0);
        short_cache.get_or_scan(100, || {
            short_scans.fetch_add(1, Ordering::SeqCst);
            Some(make_snapshot(&[100]))
        });
        std::thread::sleep(Duration::from_millis(35));
        short_cache.get_or_scan(100, || {
            short_scans.fetch_add(1, Ordering::SeqCst);
            Some(make_snapshot(&[100]))
        });
        assert_eq!(
            short_scans.load(Ordering::SeqCst),
            2,
            "expired TTL must trigger a fresh scan"
        );
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn concurrent_listening_port_probes_share_one_scan_and_detect_newly_spawned_root_pid() {
        use std::sync::atomic::Ordering;
        use std::sync::{Arc, Barrier};

        super::global_proc_cache().clear();
        let before = super::HOST_PROC_SCAN_COUNT.load(Ordering::SeqCst);

        let self_pid = std::process::id();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let self_port = listener.local_addr().expect("local addr").port();

        let threads = 4;
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                listening_loopback_ports_for_root_pid(self_pid)
            }));
        }
        for handle in handles {
            let ports = handle.join().expect("probe thread joined");
            assert!(
                ports.contains(&self_port),
                "expected {self_port} in {ports:?}"
            );
        }
        let after_concurrent = super::HOST_PROC_SCAN_COUNT.load(Ordering::SeqCst);
        assert_eq!(
            after_concurrent - before,
            1,
            "concurrent probes within the 2-second TTL must execute only one host PID scan"
        );
        drop(listener);

        // Spawn a brand-new root PID not present in the cached snapshot; probing it
        // immediately (within the 2-second TTL) must trigger a fresh scan and find its port.
        let (mut child, child_port, _dir) = start_listener_named("devsrv");
        let child_ports = listening_loopback_ports_for_root_pid(child.id());
        let _ = child.kill();
        let _ = child.wait();
        let after_child = super::HOST_PROC_SCAN_COUNT.load(Ordering::SeqCst);
        assert!(
            after_child > after_concurrent,
            "newly spawned root_pid absent from cached snapshot must trigger a fresh host scan"
        );
        assert_eq!(
            child_ports,
            vec![child_port],
            "newly spawned server port must be discovered immediately"
        );
    }
}
