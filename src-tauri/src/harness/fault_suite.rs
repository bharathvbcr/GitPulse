// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Repeatable host-plane fault-injection and soak suite for `manvi serve`.
//!
//! Drives a candidate `manvi` binary (and optionally a baseline pinned release
//! binary) through Waylode's real daemon client (`ProfileConnection::new_hosting`,
//! `hosted::HostPaths`, `hosted::HostPlan`, `hosted::connect`) across all seven
//! required host-plane fault classes plus a sustained reconnect/RPC soak mode:
//!
//! 1. `kill`: `SIGKILL` daemon restart, stale-socket recovery, orphan process audit.
//! 2. `disconnect`: abrupt client drop, `serve.takeover` handover, session re-adoption.
//! 3. `restart`: clean `SIGTERM` restart with persisted session and schedule recovery.
//! 4. `slow_client`: stalled unread socket buffer without blocking other host ops.
//! 5. `two_writers`: concurrent daemon RPC and external SQLite writes without conflict.
//! 6. `full_disk`: `RLIMIT_FSIZE` write failure handling and SQLite integrity check.
//! 7. `sleep_wake`: `SIGSTOP`/`SIGCONT` pause/resume with overdue schedule handling.
//! 8. `soak`: sustained reconnects + RPC load measuring RSS, open FDs, and recovery latency.

use std::fmt::Write as _;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Configuration for `wl manvi-fault-suite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultSuiteConfig {
    pub candidate: PathBuf,
    pub baseline: Option<PathBuf>,
    pub soak_seconds: u64,
    pub json_out: Option<PathBuf>,
    pub markdown_out: Option<PathBuf>,
    pub platform_override: Option<String>,
}

/// Metrics and verdict for one fault scenario.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScenarioReport {
    pub name: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub recovery_ms: Option<u64>,
    pub lost_work: u64,
    pub duplicated_work: u64,
    pub stuck_jobs: u64,
    pub conflicting_saves: u64,
    pub orphaned_processes: u64,
    pub detail: String,
}

/// Metrics and verdict for the sustained soak run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SoakReport {
    pub duration_ms: u64,
    pub reconnect_cycles: u64,
    pub rpc_calls: u64,
    pub rpc_errors: u64,
    pub rss_start_kb: Option<u64>,
    pub rss_peak_kb: Option<u64>,
    pub rss_end_kb: Option<u64>,
    pub rss_growth_kb: Option<i64>,
    pub fd_start: Option<u64>,
    pub fd_peak: Option<u64>,
    pub fd_end: Option<u64>,
    pub fd_growth: Option<i64>,
    pub recovery_p50_ms: u64,
    pub recovery_p95_ms: u64,
    pub recovery_max_ms: u64,
    pub orphaned_processes: u64,
    pub passed: bool,
    pub detail: String,
}

/// Full fault + soak report for one `manvi` binary (candidate or baseline).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BinarySuiteReport {
    pub role: String,
    pub binary_path: String,
    pub version: String,
    pub platform: String,
    pub scenarios: Vec<ScenarioReport>,
    pub soak: SoakReport,
    pub passed: bool,
}

/// One regression detected when comparing candidate against invariants or baseline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegressionFinding {
    pub metric: String,
    pub scenario: String,
    pub candidate: String,
    pub baseline: Option<String>,
    pub reason: String,
}

/// Top-level JSON report emitted by `wl manvi-fault-suite`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FaultSuiteReport {
    pub schema_version: u32,
    pub platform: String,
    pub arch: String,
    pub candidate: BinarySuiteReport,
    pub baseline: Option<BinarySuiteReport>,
    pub regressions: Vec<RegressionFinding>,
    pub passed: bool,
}

/// Validates that the target OS is supported (`linux` or `macos`), failing
/// explicitly on any unsupported operating system.
pub fn ensure_supported_platform(os: &str) -> Result<String, String> {
    let normalized = os.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "linux" | "macos" => Ok(normalized),
        other => Err(format!(
            "unsupported platform '{other}': manvi host-plane fault suite is supported only on linux and macos"
        )),
    }
}

/// Evaluates candidate invariants and optional baseline regressions.
pub fn evaluate_regressions(
    candidate: &BinarySuiteReport,
    baseline: Option<&BinarySuiteReport>,
) -> Vec<RegressionFinding> {
    let mut findings = Vec::new();

    for sc in &candidate.scenarios {
        if !sc.passed {
            findings.push(RegressionFinding {
                metric: "scenario_passed".into(),
                scenario: sc.name.clone(),
                candidate: "false".into(),
                baseline: baseline
                    .and_then(|b| b.scenarios.iter().find(|s| s.name == sc.name))
                    .map(|s| s.passed.to_string()),
                reason: format!("fault scenario '{}' failed: {}", sc.name, sc.detail),
            });
        }
        if sc.lost_work > 0 {
            findings.push(RegressionFinding {
                metric: "lost_work".into(),
                scenario: sc.name.clone(),
                candidate: sc.lost_work.to_string(),
                baseline: None,
                reason: format!("lost work detected ({}) in '{}'", sc.lost_work, sc.name),
            });
        }
        if sc.duplicated_work > 0 {
            findings.push(RegressionFinding {
                metric: "duplicated_work".into(),
                scenario: sc.name.clone(),
                candidate: sc.duplicated_work.to_string(),
                baseline: None,
                reason: format!(
                    "duplicated work detected ({}) in '{}'",
                    sc.duplicated_work, sc.name
                ),
            });
        }
        if sc.stuck_jobs > 0 {
            findings.push(RegressionFinding {
                metric: "stuck_jobs".into(),
                scenario: sc.name.clone(),
                candidate: sc.stuck_jobs.to_string(),
                baseline: None,
                reason: format!("stuck jobs detected ({}) in '{}'", sc.stuck_jobs, sc.name),
            });
        }
        if sc.conflicting_saves > 0 {
            findings.push(RegressionFinding {
                metric: "conflicting_saves".into(),
                scenario: sc.name.clone(),
                candidate: sc.conflicting_saves.to_string(),
                baseline: None,
                reason: format!(
                    "conflicting saves detected ({}) in '{}'",
                    sc.conflicting_saves, sc.name
                ),
            });
        }
        if sc.orphaned_processes > 0 {
            findings.push(RegressionFinding {
                metric: "orphaned_processes".into(),
                scenario: sc.name.clone(),
                candidate: sc.orphaned_processes.to_string(),
                baseline: None,
                reason: format!(
                    "orphaned processes detected ({}) in '{}'",
                    sc.orphaned_processes, sc.name
                ),
            });
        }

        if let Some(base_sc) = baseline.and_then(|b| b.scenarios.iter().find(|s| s.name == sc.name))
        {
            if let (Some(cand_ms), Some(base_ms)) = (sc.recovery_ms, base_sc.recovery_ms) {
                let threshold = (base_ms.saturating_mul(5) / 2).max(base_ms.saturating_add(500));
                if cand_ms > threshold && cand_ms > 1500 {
                    findings.push(RegressionFinding {
                        metric: "recovery_ms".into(),
                        scenario: sc.name.clone(),
                        candidate: format!("{cand_ms}ms"),
                        baseline: Some(format!("{base_ms}ms")),
                        reason: format!(
                            "recovery latency regressed in '{}': candidate {cand_ms}ms > threshold {threshold}ms (baseline {base_ms}ms)",
                            sc.name
                        ),
                    });
                }
            }
        }
    }

    if !candidate.soak.passed {
        findings.push(RegressionFinding {
            metric: "soak_passed".into(),
            scenario: "soak".into(),
            candidate: "false".into(),
            baseline: baseline.map(|b| b.soak.passed.to_string()),
            reason: format!("soak test failed: {}", candidate.soak.detail),
        });
    }
    if candidate.soak.orphaned_processes > 0 {
        findings.push(RegressionFinding {
            metric: "orphaned_processes".into(),
            scenario: "soak".into(),
            candidate: candidate.soak.orphaned_processes.to_string(),
            baseline: baseline.map(|b| b.soak.orphaned_processes.to_string()),
            reason: format!(
                "orphaned processes detected ({}) after soak",
                candidate.soak.orphaned_processes
            ),
        });
    }
    if let Some(growth_kb) = candidate.soak.rss_growth_kb {
        const ABSOLUTE_RSS_GROWTH_CAP_KB: i64 = 64 * 1024;
        const RELATIVE_RSS_GROWTH_MARGIN_KB: i64 = 32 * 1024;
        if growth_kb > ABSOLUTE_RSS_GROWTH_CAP_KB {
            findings.push(RegressionFinding {
                metric: "rss_growth_kb".into(),
                scenario: "soak".into(),
                candidate: format!("{growth_kb} KB"),
                baseline: baseline
                    .and_then(|b| b.soak.rss_growth_kb)
                    .map(|v| format!("{v} KB")),
                reason: format!(
                    "soak RSS growth ({growth_kb} KB) exceeded absolute cap ({ABSOLUTE_RSS_GROWTH_CAP_KB} KB)"
                ),
            });
        } else if let Some(base_growth) = baseline.and_then(|b| b.soak.rss_growth_kb) {
            let allowed = base_growth.max(0) + RELATIVE_RSS_GROWTH_MARGIN_KB;
            if growth_kb > allowed {
                findings.push(RegressionFinding {
                    metric: "rss_growth_kb".into(),
                    scenario: "soak".into(),
                    candidate: format!("{growth_kb} KB"),
                    baseline: Some(format!("{base_growth} KB")),
                    reason: format!(
                        "soak RSS growth regressed: candidate {growth_kb} KB > baseline {base_growth} KB + {RELATIVE_RSS_GROWTH_MARGIN_KB} KB"
                    ),
                });
            }
        }
    }
    if let Some(fd_growth) = candidate.soak.fd_growth {
        const ABSOLUTE_FD_GROWTH_CAP: i64 = 32;
        const RELATIVE_FD_GROWTH_MARGIN: i64 = 16;
        if fd_growth > ABSOLUTE_FD_GROWTH_CAP {
            findings.push(RegressionFinding {
                metric: "fd_growth".into(),
                scenario: "soak".into(),
                candidate: fd_growth.to_string(),
                baseline: baseline
                    .and_then(|b| b.soak.fd_growth)
                    .map(|v| v.to_string()),
                reason: format!(
                    "soak open FD growth ({fd_growth}) exceeded absolute cap ({ABSOLUTE_FD_GROWTH_CAP})"
                ),
            });
        } else if let Some(base_fd) = baseline.and_then(|b| b.soak.fd_growth) {
            let allowed = base_fd.max(0) + RELATIVE_FD_GROWTH_MARGIN;
            if fd_growth > allowed {
                findings.push(RegressionFinding {
                    metric: "fd_growth".into(),
                    scenario: "soak".into(),
                    candidate: fd_growth.to_string(),
                    baseline: Some(base_fd.to_string()),
                    reason: format!(
                        "soak open FD growth regressed: candidate {fd_growth} > baseline {base_fd} + {RELATIVE_FD_GROWTH_MARGIN}"
                    ),
                });
            }
        }
    }

    findings
}

/// Renders a human-readable Markdown summary suitable for `$GITHUB_STEP_SUMMARY`.
pub fn render_markdown_summary(report: &FaultSuiteReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "### Manvi Host-Plane Fault Suite ({} / {}) — **{}**\n",
        report.platform, report.arch, verdict
    );
    let _ = writeln!(
        out,
        "- **Candidate**: `{}` (`{}`)",
        report.candidate.binary_path, report.candidate.version
    );
    if let Some(base) = &report.baseline {
        let _ = writeln!(
            out,
            "- **Baseline**: `{}` (`{}`)",
            base.binary_path, base.version
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Fault Class | Candidate | Recovery (ms) | Baseline (ms) | Orphans | Lost/Dup | Conflicts |"
    );
    let _ = writeln!(out, "|---|---|---|---|---|---|---|");
    for sc in &report.candidate.scenarios {
        let base_ms = report
            .baseline
            .as_ref()
            .and_then(|b| b.scenarios.iter().find(|s| s.name == sc.name))
            .and_then(|s| s.recovery_ms)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into());
        let cand_ms = sc
            .recovery_ms
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into());
        let status = if sc.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | {} | {}/{} | {} |",
            sc.name,
            status,
            cand_ms,
            base_ms,
            sc.orphaned_processes,
            sc.lost_work,
            sc.duplicated_work,
            sc.conflicting_saves
        );
    }
    let _ = writeln!(out);
    let soak = &report.candidate.soak;
    let _ = writeln!(out, "#### Soak Summary\n");
    let _ = writeln!(out, "| Metric | Candidate | Baseline |\n|---|---|---|");
    let base_soak = report.baseline.as_ref().map(|b| &b.soak);
    let _ = writeln!(
        out,
        "| Reconnect cycles | {} | {} |",
        soak.reconnect_cycles,
        base_soak
            .map(|b| b.reconnect_cycles.to_string())
            .unwrap_or_else(|| "-".into())
    );
    let _ = writeln!(
        out,
        "| RPC calls (errors) | {} ({}) | {} |",
        soak.rpc_calls,
        soak.rpc_errors,
        base_soak
            .map(|b| format!("{} ({})", b.rpc_calls, b.rpc_errors))
            .unwrap_or_else(|| "-".into())
    );
    let _ = writeln!(
        out,
        "| RSS growth (KB) | {} | {} |",
        soak.rss_growth_kb
            .map(|v| v.to_string())
            .unwrap_or_else(|| "n/a".into()),
        base_soak
            .and_then(|b| b.rss_growth_kb)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into())
    );
    let _ = writeln!(
        out,
        "| Open FD growth | {} | {} |",
        soak.fd_growth
            .map(|v| v.to_string())
            .unwrap_or_else(|| "n/a".into()),
        base_soak
            .and_then(|b| b.fd_growth)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into())
    );
    let _ = writeln!(
        out,
        "| Recovery latency p50/p95/max (ms) | {}/{}/{} | {} |",
        soak.recovery_p50_ms,
        soak.recovery_p95_ms,
        soak.recovery_max_ms,
        base_soak
            .map(|b| format!(
                "{}/{}/{}",
                b.recovery_p50_ms, b.recovery_p95_ms, b.recovery_max_ms
            ))
            .unwrap_or_else(|| "-".into())
    );

    if !report.regressions.is_empty() {
        let _ = writeln!(out, "\n#### Regressions / Failures\n");
        for r in &report.regressions {
            let _ = writeln!(out, "- **{}** (`{}`): {}", r.scenario, r.metric, r.reason);
        }
    }
    out
}

/// Runs the fault suite for the given configuration and optionally writes JSON
/// and Markdown reports.
pub fn run_suite(config: &FaultSuiteConfig) -> Result<FaultSuiteReport, String> {
    let target_os = config
        .platform_override
        .as_deref()
        .unwrap_or(std::env::consts::OS);
    let platform = ensure_supported_platform(target_os)?;

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (config, platform);
        return Err(format!(
            "unsupported platform '{}': manvi host-plane fault suite is supported only on linux and macos",
            std::env::consts::OS
        ));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let candidate = unix_impl::run_for_binary(
            "candidate",
            &config.candidate,
            &platform,
            config.soak_seconds,
        )?;
        let baseline = match &config.baseline {
            Some(base_path) => Some(unix_impl::run_for_binary(
                "baseline",
                base_path,
                &platform,
                config.soak_seconds,
            )?),
            None => None,
        };

        let regressions = evaluate_regressions(&candidate, baseline.as_ref());
        let passed = candidate.passed && regressions.is_empty();
        let report = FaultSuiteReport {
            schema_version: 1,
            platform,
            arch: std::env::consts::ARCH.to_string(),
            candidate,
            baseline,
            regressions,
            passed,
        };

        if let Some(json_path) = &config.json_out {
            if let Some(parent) = json_path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("create {}: {e}", parent.display()))?;
                }
            }
            let body = serde_json::to_string_pretty(&report)
                .map_err(|e| format!("serialize report: {e}"))?;
            std::fs::write(json_path, format!("{body}\n"))
                .map_err(|e| format!("write {}: {e}", json_path.display()))?;
        }
        if let Some(md_path) = &config.markdown_out {
            if let Some(parent) = md_path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("create {}: {e}", parent.display()))?;
                }
            }
            let md = render_markdown_summary(&report);
            std::fs::write(md_path, md).map_err(|e| format!("write {}: {e}", md_path.display()))?;
        }

        Ok(report)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_impl {
    use super::*;
    use crate::harness::hosted::{self, HostPaths, HostPlan};
    use crate::harness::protocol::{
        OP_HELLO, OP_SERVE_STATUS, OP_SERVE_TAKEOVER, OP_WORK_ENHANCEMENTS_CONFIGURATION,
    };
    use crate::harness::sidecar::ProfileConnection;
    use serde_json::{json, Value};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn read_binary_version(binary: &Path) -> String {
        match Command::new(binary).arg("--version").output() {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                text.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" | ")
            }
            Ok(out) => format!("exit {}", out.status),
            Err(e) => format!("error: {e}"),
        }
    }

    const SESSIONS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions (
    id            TEXT PRIMARY KEY,
    generation    INTEGER NOT NULL,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL,
    turns         INTEGER NOT NULL,
    trimmed_turns INTEGER NOT NULL,
    oversize      INTEGER NOT NULL,
    last_seq      INTEGER NOT NULL,
    event_bytes   INTEGER NOT NULL,
    event_count   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS events (
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq         INTEGER NOT NULL,
    type        TEXT NOT NULL,
    at          TEXT NOT NULL,
    turn        INTEGER NOT NULL,
    step        INTEGER NOT NULL,
    data        BLOB,
    encoded_len INTEGER NOT NULL,
    checksum    TEXT NOT NULL,
    PRIMARY KEY (session_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_events_session_turn ON events(session_id, turn, seq);
CREATE INDEX IF NOT EXISTS idx_sessions_updated_at ON sessions(updated_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS schedules (
    id                TEXT PRIMARY KEY,
    session_id        TEXT NOT NULL,
    prompt            TEXT NOT NULL,
    run_at            TEXT NOT NULL,
    status            TEXT NOT NULL,
    work_dir          TEXT NOT NULL DEFAULT '',
    permission_mode   TEXT NOT NULL DEFAULT '',
    weakened_settings TEXT NOT NULL DEFAULT '',
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL,
    started_at        TEXT NOT NULL DEFAULT '',
    finished_at       TEXT NOT NULL DEFAULT '',
    last_error        TEXT NOT NULL DEFAULT '',
    approval_id       TEXT NOT NULL DEFAULT ''
);
";

    struct ShortTempDir {
        path: PathBuf,
    }

    impl ShortTempDir {
        fn new(prefix: &str) -> Result<Self, String> {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let base = std::env::temp_dir()
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from("/tmp"));
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("{prefix}{}_{n}", std::process::id());
            let path = base.join(name);
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path)
                .map_err(|e| format!("create temp dir {}: {e}", path.display()))?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for ShortTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    struct EnvBinaryGuard {
        prev_waylode: Option<std::ffi::OsString>,
        prev_gitpulse: Option<std::ffi::OsString>,
    }

    impl EnvBinaryGuard {
        fn set(binary: &Path) -> Self {
            let prev_waylode = std::env::var_os("WAYLODE_MANVI_BIN");
            let prev_gitpulse = std::env::var_os("GITPULSE_MANVI_BIN");
            std::env::set_var("WAYLODE_MANVI_BIN", binary);
            std::env::set_var("GITPULSE_MANVI_BIN", binary);
            Self {
                prev_waylode,
                prev_gitpulse,
            }
        }
    }

    impl Drop for EnvBinaryGuard {
        fn drop(&mut self) {
            match &self.prev_waylode {
                Some(v) => std::env::set_var("WAYLODE_MANVI_BIN", v),
                None => std::env::remove_var("WAYLODE_MANVI_BIN"),
            }
            match &self.prev_gitpulse {
                Some(v) => std::env::set_var("GITPULSE_MANVI_BIN", v),
                None => std::env::remove_var("GITPULSE_MANVI_BIN"),
            }
        }
    }

    struct ChildGuard(Option<Child>);

    impl ChildGuard {
        fn new(child: Child) -> Self {
            Self(Some(child))
        }

        fn pid(&self) -> u32 {
            self.0.as_ref().map(|c| c.id()).unwrap_or(0)
        }

        fn stop_gracefully(&mut self, timeout: Duration) {
            if let Some(mut child) = self.0.take() {
                let pid = child.id() as i32;
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
                let deadline = Instant::now() + timeout;
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => return,
                        Ok(None) if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return;
                        }
                    }
                }
            }
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            self.stop_gracefully(Duration::from_secs(2));
        }
    }

    fn pid_alive(pid: u32) -> bool {
        if pid <= 1 {
            return false;
        }
        let rc = unsafe { libc::kill(pid as i32, 0) };
        if rc == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error();
        err.raw_os_error() == Some(libc::EPERM)
    }

    fn wait_pid_dead(pid: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !pid_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        !pid_alive(pid)
    }

    fn kill_and_wait(pid: u32, sig: libc::c_int, timeout: Duration) -> bool {
        if pid <= 1 {
            return true;
        }
        unsafe {
            libc::kill(pid as i32, sig);
        }
        wait_pid_dead(pid, timeout)
    }

    /// Counts any live child processes of `parent_pid` (orphan audit).
    fn count_child_processes(parent_pid: u32) -> u64 {
        if parent_pid <= 1 {
            return 0;
        }
        let output = Command::new("ps")
            .args(["-o", "pid=,ppid="])
            .arg("-ax")
            .output();
        let Ok(out) = output else {
            return 0;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let mut count = 0u64;
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(pid_s) = parts.next() else { continue };
            let Some(ppid_s) = parts.next() else { continue };
            if let (Ok(pid), Ok(ppid)) = (pid_s.parse::<u32>(), ppid_s.parse::<u32>()) {
                if ppid == parent_pid && pid != parent_pid {
                    count += 1;
                }
            }
        }
        count
    }

    fn sample_rss_kb(pid: u32) -> Option<u64> {
        #[cfg(target_os = "linux")]
        {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    return rest.split_whitespace().next()?.parse::<u64>().ok();
                }
            }
            None
        }
        #[cfg(target_os = "macos")]
        {
            let out = Command::new("ps")
                .args(["-o", "rss=", "-p", &pid.to_string()])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<u64>()
                .ok()
        }
    }

    fn sample_open_fds(pid: u32) -> Option<u64> {
        #[cfg(target_os = "linux")]
        {
            let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
            Some(entries.count() as u64)
        }
        #[cfg(target_os = "macos")]
        {
            let out = Command::new("lsof")
                .args(["-p", &pid.to_string()])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let lines = String::from_utf8_lossy(&out.stdout).lines().count();
            Some(lines.saturating_sub(1) as u64)
        }
    }

    fn seed_session_db(state_dir: &Path, session_id: &str) -> Result<PathBuf, String> {
        let sessions_dir = state_dir.join("sessions");
        std::fs::create_dir_all(&sessions_dir).map_err(|e| format!("create sessions dir: {e}"))?;
        let db_path = sessions_dir.join("sessions.sqlite");
        let conn = rusqlite::Connection::open(&db_path)
            .map_err(|e| format!("open sessions.sqlite: {e}"))?;
        conn.execute_batch(SESSIONS_SCHEMA)
            .map_err(|e| format!("init sessions schema: {e}"))?;
        let now = "2027-01-01T00:00:00Z";
        conn.execute(
            "INSERT OR REPLACE INTO sessions (id, generation, created_at, updated_at, turns, trimmed_turns, oversize, last_seq, event_bytes, event_count)
             VALUES (?1, 1, ?2, ?2, 0, 0, 0, 0, 0, 0)",
            rusqlite::params![session_id, now],
        )
        .map_err(|e| format!("seed session row: {e}"))?;
        Ok(db_path)
    }

    fn check_sqlite_integrity(db_path: &Path) -> Result<(), String> {
        let conn = rusqlite::Connection::open(db_path)
            .map_err(|e| format!("open {} for integrity_check: {e}", db_path.display()))?;
        let result: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .map_err(|e| format!("PRAGMA integrity_check failed: {e}"))?;
        if result == "ok" {
            Ok(())
        } else {
            Err(format!("PRAGMA integrity_check returned: {result}"))
        }
    }

    fn spawn_schedule_daemon(
        binary: &Path,
        socket: &Path,
        state_dir: &Path,
        rlimit_fsize: Option<u64>,
    ) -> Result<ChildGuard, String> {
        if let Some(parent) = socket.parent() {
            crate::local_socket::private_dir(parent)?;
        }
        let mut cmd = Command::new(binary);
        cmd.args([
            "serve",
            "--listen",
            &socket.display().to_string(),
            "--schedules",
            "--idle-exit",
            "5m",
        ])
        .env("MANVI_STATE_DIR", state_dir)
        .env("MANVI_HARNESS_INIT_ENABLED", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

        if let Some(limit) = rlimit_fsize {
            unsafe {
                cmd.pre_exec(move || {
                    // Ignore SIGXFSZ so write() returns EFBIG instead of killing the process.
                    libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                    let rl = libc::rlimit {
                        rlim_cur: limit as libc::rlim_t,
                        rlim_max: limit as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_FSIZE, &rl) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        let child = cmd
            .spawn()
            .map_err(|e| format!("spawn manvi serve --listen --schedules: {e}"))?;
        let guard = ChildGuard::new(child);

        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if hosted::connect(socket).is_ok() {
                return Ok(guard);
            }
            if !pid_alive(guard.pid()) {
                return Err("manvi serve --schedules exited before opening socket".into());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Err("timed out waiting for manvi serve --schedules socket".into())
    }

    fn raw_rpc(
        stream: &mut UnixStream,
        reader: &mut BufReader<UnixStream>,
        id: &str,
        op: &str,
        params: Value,
    ) -> Result<Value, String> {
        let req = json!({"id": id, "op": op, "params": params});
        writeln!(stream, "{req}").map_err(|e| format!("write {op}: {e}"))?;
        stream.flush().map_err(|e| format!("flush {op}: {e}"))?;
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("read {op}: {e}"))?;
        if n == 0 {
            return Err(format!("EOF reading response for {op}"));
        }
        serde_json::from_str::<Value>(&line)
            .map_err(|e| format!("parse response for {op}: {e} ({line})"))
    }

    fn connect_raw(
        socket: &Path,
        timeout: Duration,
    ) -> Result<(UnixStream, BufReader<UnixStream>), String> {
        let stream =
            hosted::connect(socket).map_err(|e| format!("connect {}: {e:?}", socket.display()))?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| format!("set_read_timeout: {e}"))?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|e| format!("set_write_timeout: {e}"))?;
        let reader_stream = stream.try_clone().map_err(|e| format!("try_clone: {e}"))?;
        Ok((stream, BufReader::new(reader_stream)))
    }

    fn percentile(sorted: &[u64], pct: usize) -> u64 {
        if sorted.is_empty() {
            return 0;
        }
        let idx = ((sorted.len() - 1) * pct) / 100;
        sorted[idx]
    }

    pub fn run_for_binary(
        role: &str,
        binary: &Path,
        platform: &str,
        soak_seconds: u64,
    ) -> Result<BinarySuiteReport, String> {
        if !binary.is_file() {
            return Err(format!(
                "{role} binary does not exist or is not a file: {}",
                binary.display()
            ));
        }
        let canonical = binary
            .canonicalize()
            .unwrap_or_else(|_| binary.to_path_buf());
        let version = read_binary_version(&canonical);
        let _env_guard = EnvBinaryGuard::set(&canonical);

        let scenarios = vec![
            scenario_kill(&canonical),
            scenario_disconnect(&canonical),
            scenario_restart(&canonical),
            scenario_slow_client(&canonical),
            scenario_two_writers(&canonical),
            scenario_full_disk(&canonical),
            scenario_sleep_wake(&canonical),
        ];
        let soak = run_soak(&canonical, soak_seconds);
        let passed = scenarios.iter().all(|s| s.passed) && soak.passed;

        Ok(BinarySuiteReport {
            role: role.to_string(),
            binary_path: canonical.display().to_string(),
            version,
            platform: platform.to_string(),
            scenarios,
            soak,
            passed,
        })
    }

    fn hosted_record(paths: &HostPaths) -> Result<hosted::Record, String> {
        hosted::read_record(paths)?
            .ok_or_else(|| format!("missing hosted record at {}", paths.record.display()))
    }

    /// 1. Kill: SIGKILL daemon restart, stale-socket recovery, orphan process audit.
    fn scenario_kill(_binary: &Path) -> ScenarioReport {
        let start = Instant::now();
        let res: Result<(u64, u64, String), String> = (|| {
            let tmp = ShortTempDir::new("mfk")?;
            let host_dir = tmp.path().join("h");
            let profile_db = tmp.path().join("profile.sqlite");
            let paths = HostPaths::under(&host_dir);
            let plan = HostPlan::detached(paths.clone());

            let conn1 =
                ProfileConnection::new_hosting(profile_db.clone(), None, Some(plan.clone()))
                    .map_err(|e| format!("new_hosting conn1: {}", e.message()))?;
            conn1
                .handshake()
                .map_err(|e| format!("handshake 1: {}", e.message()))?;
            let rec1 = hosted_record(&paths)?;
            let pid1 = rec1.process_id;
            let owner1 = rec1.owner_id.clone();

            // Inject SIGKILL directly to hosted daemon.
            if !kill_and_wait(pid1, libc::SIGKILL, Duration::from_secs(5)) {
                return Err(format!("pid {pid1} survived SIGKILL"));
            }
            drop(conn1);

            let orphans_after_kill = count_child_processes(pid1);

            // Recover through a fresh Waylode ProfileConnection (stale-socket recovery).
            let rec_start = Instant::now();
            let conn2 = ProfileConnection::new_hosting(profile_db, None, Some(plan))
                .map_err(|e| format!("new_hosting conn2: {}", e.message()))?;
            conn2
                .handshake()
                .map_err(|e| format!("handshake 2 after SIGKILL: {}", e.message()))?;
            let _ = conn2
                .call(OP_WORK_ENHANCEMENTS_CONFIGURATION, json!({}))
                .map_err(|e| format!("post-recovery rpc failed: {}", e.message()))?;
            let recovery_ms = rec_start.elapsed().as_millis() as u64;
            let rec2 = hosted_record(&paths)?;
            let pid2 = rec2.process_id;
            let owner2 = rec2.owner_id;

            if pid2 == pid1 || owner2 == owner1 {
                return Err(format!(
                    "expected fresh daemon after SIGKILL, got same pid={pid2} owner={owner2}"
                ));
            }
            drop(conn2);
            kill_and_wait(pid2, libc::SIGTERM, Duration::from_secs(5));
            let orphans = orphans_after_kill + count_child_processes(pid2);
            Ok((
                recovery_ms,
                orphans,
                format!("SIGKILL pid {pid1} -> recovered pid {pid2} in {recovery_ms}ms"),
            ))
        })();

        match res {
            Ok((recovery_ms, orphans, detail)) => ScenarioReport {
                name: "kill".into(),
                passed: orphans == 0,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: Some(recovery_ms),
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: orphans,
                detail,
            },
            Err(detail) => ScenarioReport {
                name: "kill".into(),
                passed: false,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: None,
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: 0,
                detail,
            },
        }
    }

    /// 2. Disconnect: abrupt client drop, handover (`serve.takeover`), and session re-adoption.
    fn scenario_disconnect(_binary: &Path) -> ScenarioReport {
        let start = Instant::now();
        let res: Result<(u64, u64, String), String> = (|| {
            let tmp = ShortTempDir::new("mfd")?;
            let host_dir = tmp.path().join("h");
            let profile_db = tmp.path().join("profile.sqlite");
            let paths = HostPaths::under(&host_dir);
            let plan = HostPlan::detached(paths.clone());

            let conn1 =
                ProfileConnection::new_hosting(profile_db.clone(), None, Some(plan.clone()))
                    .map_err(|e| format!("new_hosting conn1: {}", e.message()))?;
            conn1
                .handshake()
                .map_err(|e| format!("handshake 1: {}", e.message()))?;
            let rec1 = hosted_record(&paths)?;
            let pid1 = rec1.process_id;
            let owner1 = rec1.owner_id.clone();

            // Second client connects while conn1 holds controller -> E_CONTROLLER_BUSY.
            let (mut s2, mut r2) = connect_raw(&paths.socket, Duration::from_secs(5))?;
            let busy = raw_rpc(&mut s2, &mut r2, "busy-1", OP_HELLO, json!({}))?;
            if busy["ok"].as_bool() != Some(false)
                || busy["error"]["code"].as_str() != Some("E_CONTROLLER_BUSY")
            {
                kill_and_wait(pid1, libc::SIGTERM, Duration::from_secs(3));
                return Err(format!("expected E_CONTROLLER_BUSY, got {busy}"));
            }

            // Explicit handover via serve.takeover.
            let takeover = raw_rpc(&mut s2, &mut r2, "take-1", OP_SERVE_TAKEOVER, json!({}))?;
            if takeover["ok"].as_bool() != Some(true) {
                kill_and_wait(pid1, libc::SIGTERM, Duration::from_secs(3));
                return Err(format!("serve.takeover failed: {takeover}"));
            }
            let st_s2 = raw_rpc(&mut s2, &mut r2, "st-s2", OP_SERVE_STATUS, json!({}))?;
            if st_s2["result"]["controller"].as_bool() != Some(true) {
                kill_and_wait(pid1, libc::SIGTERM, Duration::from_secs(3));
                return Err(format!(
                    "second client not controller after takeover: {st_s2}"
                ));
            }

            // Abruptly drop both clients without graceful shutdown.
            drop(r2);
            drop(s2);
            drop(conn1);

            // Re-adopt the live daemon from a brand-new Waylode ProfileConnection.
            let rec_start = Instant::now();
            let conn2 = ProfileConnection::new_hosting(profile_db, None, Some(plan))
                .map_err(|e| format!("new_hosting conn2: {}", e.message()))?;
            conn2
                .handshake()
                .map_err(|e| format!("handshake after disconnect: {}", e.message()))?;
            let _ = conn2
                .call(OP_WORK_ENHANCEMENTS_CONFIGURATION, json!({}))
                .map_err(|e| format!("rpc after re-adoption failed: {}", e.message()))?;
            let recovery_ms = rec_start.elapsed().as_millis() as u64;
            let rec2 = hosted_record(&paths)?;
            let pid2 = rec2.process_id;
            let owner2 = rec2.owner_id;

            drop(conn2);
            kill_and_wait(pid1, libc::SIGTERM, Duration::from_secs(5));
            if pid2 != pid1 {
                kill_and_wait(pid2, libc::SIGTERM, Duration::from_secs(3));
                return Err(format!(
                    "expected re-adoption of pid {pid1} ({owner1}), got new pid {pid2} ({owner2})"
                ));
            }
            if owner2 != owner1 {
                return Err(format!("owner mismatch: {owner2} != {owner1}"));
            }
            let orphans = count_child_processes(pid1);
            Ok((
                recovery_ms,
                orphans,
                format!("handover + abrupt drop -> re-adopted pid {pid1} in {recovery_ms}ms"),
            ))
        })();

        match res {
            Ok((recovery_ms, orphans, detail)) => ScenarioReport {
                name: "disconnect".into(),
                passed: orphans == 0,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: Some(recovery_ms),
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: orphans,
                detail,
            },
            Err(detail) => ScenarioReport {
                name: "disconnect".into(),
                passed: false,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: None,
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: 0,
                detail,
            },
        }
    }

    /// 3. Restart: clean daemon restart with persisted session and schedule recovery.
    fn scenario_restart(binary: &Path) -> ScenarioReport {
        let start = Instant::now();
        let res: Result<(u64, u64, u64, u64, String), String> = (|| {
            let tmp = ShortTempDir::new("mfr")?;
            let state_dir = tmp.path().join("st");
            let sock = tmp.path().join("h").join("serve.sock");
            let session_id = "fault-restart-sess";
            let db_path = seed_session_db(&state_dir, session_id)?;

            let mut d1 = spawn_schedule_daemon(binary, &sock, &state_dir, None)?;
            let pid1 = d1.pid();
            let (mut s1, mut r1) = connect_raw(&sock, Duration::from_secs(5))?;
            let created = raw_rpc(
                &mut s1,
                &mut r1,
                "sched-create",
                "session.schedule.create",
                json!({
                    "session_id": session_id,
                    "prompt": "fault-suite restart recovery check",
                    "delay_ms": 600000,
                    "work_dir": tmp.path().display().to_string(),
                    "permission_mode": "plan"
                }),
            )?;
            if created["ok"].as_bool() != Some(true) {
                return Err(format!("session.schedule.create failed: {created}"));
            }
            let sched_id = created["result"]["schedule"]["id"]
                .as_str()
                .ok_or("missing schedule id")?
                .to_string();
            drop(r1);
            drop(s1);

            // Clean SIGTERM restart.
            let rec_start = Instant::now();
            d1.stop_gracefully(Duration::from_secs(5));
            let orphans1 = count_child_processes(pid1);

            let mut d2 = spawn_schedule_daemon(binary, &sock, &state_dir, None)?;
            let pid2 = d2.pid();
            let (mut s2, mut r2) = connect_raw(&sock, Duration::from_secs(5))?;
            let listed = raw_rpc(
                &mut s2,
                &mut r2,
                "sched-list",
                "session.schedule.list",
                json!({"session_id": session_id}),
            )?;
            let recovery_ms = rec_start.elapsed().as_millis() as u64;
            if listed["ok"].as_bool() != Some(true) {
                return Err(format!(
                    "session.schedule.list after restart failed: {listed}"
                ));
            }
            let schedules = listed["result"]["schedules"]
                .as_array()
                .ok_or("missing schedules array")?;
            let matching = schedules
                .iter()
                .filter(|s| s["id"].as_str() == Some(sched_id.as_str()))
                .count();
            let lost = if matching == 0 { 1 } else { 0 };
            let dup = matching.saturating_sub(1) as u64;

            let _ = raw_rpc(
                &mut s2,
                &mut r2,
                "sched-cancel",
                "session.schedule.cancel",
                json!({"id": sched_id}),
            );
            drop(r2);
            drop(s2);
            d2.stop_gracefully(Duration::from_secs(5));
            check_sqlite_integrity(&db_path)?;
            let orphans = orphans1 + count_child_processes(pid2);
            Ok((
                recovery_ms,
                lost,
                dup,
                orphans,
                format!("clean restart pid {pid1} -> {pid2} recovered schedule {sched_id} in {recovery_ms}ms"),
            ))
        })();

        match res {
            Ok((recovery_ms, lost, dup, orphans, detail)) => ScenarioReport {
                name: "restart".into(),
                passed: lost == 0 && dup == 0 && orphans == 0,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: Some(recovery_ms),
                lost_work: lost,
                duplicated_work: dup,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: orphans,
                detail,
            },
            Err(detail) => ScenarioReport {
                name: "restart".into(),
                passed: false,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: None,
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: 0,
                detail,
            },
        }
    }

    /// 4. Slow client: stalled unread socket buffer without blocking other host ops.
    fn scenario_slow_client(_binary: &Path) -> ScenarioReport {
        let start = Instant::now();
        let res: Result<(u64, u64, String), String> = (|| {
            let tmp = ShortTempDir::new("mfs")?;
            let host_dir = tmp.path().join("h");
            let profile_db = tmp.path().join("profile.sqlite");
            let paths = HostPaths::under(&host_dir);
            let plan = HostPlan::detached(paths.clone());

            let conn = ProfileConnection::new_hosting(profile_db, None, Some(plan))
                .map_err(|e| format!("new_hosting: {}", e.message()))?;
            conn.handshake()
                .map_err(|e| format!("handshake: {}", e.message()))?;
            let pid = hosted_record(&paths)?.process_id;

            // Open a stalled client that writes 64 requests and never reads responses.
            let mut slow = hosted::connect(&paths.socket)
                .map_err(|e| format!("connect slow client: {e:?}"))?;
            let _ = slow.set_write_timeout(Some(Duration::from_secs(2)));
            for i in 0..64 {
                let req = json!({"id": format!("slow-{i}"), "op": OP_SERVE_STATUS, "params": {}});
                if writeln!(slow, "{req}").is_err() {
                    break;
                }
            }
            let _ = slow.flush();

            // Primary Waylode ProfileConnection must stay responsive while slow client is stalled.
            let op_start = Instant::now();
            for i in 0..10 {
                conn.call(OP_WORK_ENHANCEMENTS_CONFIGURATION, json!({}))
                    .map_err(|e| format!("primary conn blocked at iter {i}: {}", e.message()))?;
            }
            let elapsed_ms = op_start.elapsed().as_millis() as u64;

            drop(slow);
            drop(conn);
            kill_and_wait(pid, libc::SIGTERM, Duration::from_secs(5));
            let orphans = count_child_processes(pid);
            Ok((
                elapsed_ms,
                orphans,
                format!(
                    "10 primary host RPCs completed in {elapsed_ms}ms with stalled unread peer"
                ),
            ))
        })();

        match res {
            Ok((elapsed_ms, orphans, detail)) => ScenarioReport {
                name: "slow_client".into(),
                passed: orphans == 0,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: Some(elapsed_ms),
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: orphans,
                detail,
            },
            Err(detail) => ScenarioReport {
                name: "slow_client".into(),
                passed: false,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: None,
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: 0,
                detail,
            },
        }
    }

    /// 5. Two writers: concurrent client RPCs and external SQLite writes without conflicting saves.
    fn scenario_two_writers(binary: &Path) -> ScenarioReport {
        let start = Instant::now();
        let res: Result<(u64, u64, u64, String), String> = (|| {
            let tmp = ShortTempDir::new("mfw")?;
            let state_dir = tmp.path().join("st");
            let sock = tmp.path().join("h").join("serve.sock");
            let session_id = "fault-two-writers-sess";
            let db_path = seed_session_db(&state_dir, session_id)?;

            let mut daemon = spawn_schedule_daemon(binary, &sock, &state_dir, None)?;
            let pid = daemon.pid();

            let ext_db = db_path.clone();
            let ext_conflicts = Arc::new(AtomicU64::new(0));
            let ext_conflicts_clone = ext_conflicts.clone();
            let ext_thread = std::thread::spawn(move || -> Result<u64, String> {
                let conn = rusqlite::Connection::open(&ext_db)
                    .map_err(|e| format!("external open: {e}"))?;
                conn.busy_timeout(Duration::from_secs(5))
                    .map_err(|e| format!("busy_timeout: {e}"))?;
                let _ = conn.pragma_update(None, "journal_mode", "WAL");
                let mut writes = 0u64;
                for i in 0..25u64 {
                    let res = conn.execute(
                        "UPDATE sessions SET generation = generation + 1, updated_at = ?1 WHERE id = ?2",
                        rusqlite::params![format!("2027-01-01T00:00:{:02}Z", i % 60), session_id],
                    );
                    match res {
                        Ok(_) => writes += 1,
                        Err(_) => {
                            ext_conflicts_clone.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(8));
                }
                Ok(writes)
            });

            let (mut s, mut r) = connect_raw(&sock, Duration::from_secs(10))?;
            let mut created_ids = Vec::new();
            let mut rpc_conflicts = 0u64;
            for i in 0..10u64 {
                let resp = raw_rpc(
                    &mut s,
                    &mut r,
                    &format!("tw-create-{i}"),
                    "session.schedule.create",
                    json!({
                        "session_id": session_id,
                        "prompt": format!("two-writer schedule {i}"),
                        "delay_ms": 600000,
                        "work_dir": tmp.path().display().to_string(),
                        "permission_mode": "plan"
                    }),
                )?;
                if resp["ok"].as_bool() == Some(true) {
                    if let Some(id) = resp["result"]["schedule"]["id"].as_str() {
                        created_ids.push(id.to_string());
                    }
                } else {
                    rpc_conflicts += 1;
                }
            }

            let ext_writes = ext_thread
                .join()
                .map_err(|_| "external writer thread panicked".to_string())??;

            let listed = raw_rpc(
                &mut s,
                &mut r,
                "tw-list",
                "session.schedule.list",
                json!({"session_id": session_id}),
            )?;
            let found = listed["result"]["schedules"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0);
            let lost = (created_ids.len() as u64).saturating_sub(found as u64);

            for id in &created_ids {
                let _ = raw_rpc(
                    &mut s,
                    &mut r,
                    "tw-cancel",
                    "session.schedule.cancel",
                    json!({"id": id}),
                );
            }
            drop(r);
            drop(s);
            daemon.stop_gracefully(Duration::from_secs(5));
            check_sqlite_integrity(&db_path)?;
            let conflicts = rpc_conflicts + ext_conflicts.load(Ordering::Relaxed);
            let orphans = count_child_processes(pid);
            Ok((
                conflicts,
                lost,
                orphans,
                format!(
                    "concurrent writes OK (daemon schedules={}, external updates={}, integrity=ok)",
                    created_ids.len(),
                    ext_writes
                ),
            ))
        })();

        match res {
            Ok((conflicts, lost, orphans, detail)) => ScenarioReport {
                name: "two_writers".into(),
                passed: conflicts == 0 && lost == 0 && orphans == 0,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: None,
                lost_work: lost,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: conflicts,
                orphaned_processes: orphans,
                detail,
            },
            Err(detail) => ScenarioReport {
                name: "two_writers".into(),
                passed: false,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: None,
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 1,
                orphaned_processes: 0,
                detail,
            },
        }
    }

    /// 6. Full disk: `RLIMIT_FSIZE` write failure handling and database integrity verification.
    fn scenario_full_disk(binary: &Path) -> ScenarioReport {
        let start = Instant::now();
        let res: Result<(u64, String), String> = (|| {
            let tmp = ShortTempDir::new("mff")?;
            let state_dir = tmp.path().join("st");
            let sock = tmp.path().join("h").join("serve.sock");
            let session_id = "fault-full-disk-sess";
            let db_path = seed_session_db(&state_dir, session_id)?;

            // Set RLIMIT_FSIZE to 128 KiB so large SQLite/WAL writes hit EFBIG.
            let mut daemon = spawn_schedule_daemon(binary, &sock, &state_dir, Some(128 * 1024))?;
            let pid = daemon.pid();
            let (mut s, mut r) = connect_raw(&sock, Duration::from_secs(5))?;

            let big_prompt = "X".repeat(48 * 1024);
            let mut saw_error = false;
            for i in 0..8 {
                let resp = raw_rpc(
                    &mut s,
                    &mut r,
                    &format!("fd-{i}"),
                    "session.schedule.create",
                    json!({
                        "session_id": session_id,
                        "prompt": big_prompt,
                        "delay_ms": 600000,
                        "work_dir": tmp.path().display().to_string(),
                        "permission_mode": "plan"
                    }),
                );
                match resp {
                    Ok(v) if v["ok"].as_bool() == Some(false) => {
                        saw_error = true;
                        break;
                    }
                    Err(_) => {
                        saw_error = true;
                        break;
                    }
                    Ok(_) => {}
                }
            }

            // Daemon must remain responsive to serve.status after write failure.
            let status_ok = raw_rpc(&mut s, &mut r, "fd-st", OP_SERVE_STATUS, json!({}))
                .map(|v| v["ok"].as_bool() == Some(true))
                .unwrap_or(false);

            drop(r);
            drop(s);
            daemon.stop_gracefully(Duration::from_secs(5));

            // Critical invariant: SQLite database must pass PRAGMA integrity_check!
            check_sqlite_integrity(&db_path)?;
            let orphans = count_child_processes(pid);

            if !saw_error {
                return Err("RLIMIT_FSIZE (128 KiB) did not trigger a write failure".into());
            }
            if !status_ok {
                return Err("daemon became unresponsive after RLIMIT_FSIZE write failure".into());
            }
            Ok((
                orphans,
                "RLIMIT_FSIZE write failure handled cleanly; daemon stayed responsive and SQLite integrity=ok".into(),
            ))
        })();

        match res {
            Ok((orphans, detail)) => ScenarioReport {
                name: "full_disk".into(),
                passed: orphans == 0,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: None,
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: orphans,
                detail,
            },
            Err(detail) => ScenarioReport {
                name: "full_disk".into(),
                passed: false,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: None,
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: 0,
                detail,
            },
        }
    }

    /// 7. Sleep and wake: `SIGSTOP` and `SIGCONT` pause/resume with overdue schedule handling.
    fn scenario_sleep_wake(binary: &Path) -> ScenarioReport {
        let start = Instant::now();
        let res: Result<(u64, u64, u64, String), String> = (|| {
            let tmp = ShortTempDir::new("mfz")?;
            let state_dir = tmp.path().join("st");
            let sock = tmp.path().join("h").join("serve.sock");
            let session_id = "fault-sleep-wake-sess";
            let db_path = seed_session_db(&state_dir, session_id)?;

            let mut daemon = spawn_schedule_daemon(binary, &sock, &state_dir, None)?;
            let pid = daemon.pid();
            let (mut s, mut r) = connect_raw(&sock, Duration::from_secs(5))?;

            let created = raw_rpc(
                &mut s,
                &mut r,
                "sw-create",
                "session.schedule.create",
                json!({
                    "session_id": session_id,
                    "prompt": "overdue wake-up check",
                    "delay_ms": 350,
                    "work_dir": tmp.path().display().to_string(),
                    "permission_mode": "plan"
                }),
            )?;
            if created["ok"].as_bool() != Some(true) {
                return Err(format!("session.schedule.create failed: {created}"));
            }
            let sched_id = created["result"]["schedule"]["id"]
                .as_str()
                .ok_or("missing schedule id")?
                .to_string();

            // Simulate host sleep via SIGSTOP past the schedule's run_at deadline.
            unsafe {
                libc::kill(pid as i32, libc::SIGSTOP);
            }
            std::thread::sleep(Duration::from_millis(850));

            // Simulate host wake via SIGCONT.
            let wake_start = Instant::now();
            unsafe {
                libc::kill(pid as i32, libc::SIGCONT);
            }

            let st = raw_rpc(&mut s, &mut r, "sw-status", OP_SERVE_STATUS, json!({}))?;
            let recovery_ms = wake_start.elapsed().as_millis() as u64;
            if st["ok"].as_bool() != Some(true) {
                return Err(format!("serve.status after SIGCONT failed: {st}"));
            }

            // Wait briefly for scheduler to notice overdue schedule (leaves pending or tracked cleanly).
            let mut final_status = String::new();
            let mut matching_count = 0usize;
            let poll_deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < poll_deadline {
                let listed = raw_rpc(
                    &mut s,
                    &mut r,
                    "sw-list",
                    "session.schedule.list",
                    json!({"session_id": session_id}),
                )?;
                if let Some(arr) = listed["result"]["schedules"].as_array() {
                    let matches: Vec<&Value> = arr
                        .iter()
                        .filter(|item| item["id"].as_str() == Some(sched_id.as_str()))
                        .collect();
                    matching_count = matches.len();
                    if let Some(first) = matches.first() {
                        final_status = first["status"].as_str().unwrap_or("").to_string();
                        if final_status != "pending" {
                            break;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }

            let dup = matching_count.saturating_sub(1) as u64;
            let _ = raw_rpc(
                &mut s,
                &mut r,
                "sw-cancel",
                "session.schedule.cancel",
                json!({"id": sched_id}),
            );
            drop(r);
            drop(s);
            daemon.stop_gracefully(Duration::from_secs(5));
            check_sqlite_integrity(&db_path)?;
            let orphans = count_child_processes(pid);

            if matching_count == 0 {
                return Err(format!(
                    "overdue schedule {sched_id} disappeared after wake"
                ));
            }
            Ok((
                recovery_ms,
                dup,
                orphans,
                format!(
                    "SIGSTOP/SIGCONT wake recovered in {recovery_ms}ms; overdue schedule status='{final_status}'"
                ),
            ))
        })();

        match res {
            Ok((recovery_ms, dup, orphans, detail)) => ScenarioReport {
                name: "sleep_wake".into(),
                passed: dup == 0 && orphans == 0,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: Some(recovery_ms),
                lost_work: 0,
                duplicated_work: dup,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: orphans,
                detail,
            },
            Err(detail) => ScenarioReport {
                name: "sleep_wake".into(),
                passed: false,
                duration_ms: start.elapsed().as_millis() as u64,
                recovery_ms: None,
                lost_work: 0,
                duplicated_work: 0,
                stuck_jobs: 0,
                conflicting_saves: 0,
                orphaned_processes: 0,
                detail,
            },
        }
    }

    /// 8. Long-run soak mode: sustained reconnects & RPC load measuring RSS, FDs, and latency.
    fn run_soak(_binary: &Path, soak_seconds: u64) -> SoakReport {
        let start = Instant::now();
        let target_duration = Duration::from_secs(soak_seconds.max(1));

        let res: Result<SoakReport, String> = (|| {
            let tmp = ShortTempDir::new("mfk_soak")?;
            let host_dir = tmp.path().join("h");
            let profile_db = tmp.path().join("profile.sqlite");
            let paths = HostPaths::under(&host_dir);
            let plan = HostPlan::detached(paths.clone());

            // Boot daemon once and record baseline RSS/FD.
            let initial =
                ProfileConnection::new_hosting(profile_db.clone(), None, Some(plan.clone()))
                    .map_err(|e| format!("soak initial new_hosting: {}", e.message()))?;
            initial
                .handshake()
                .map_err(|e| format!("soak initial handshake: {}", e.message()))?;
            let daemon_pid = hosted_record(&paths)?.process_id;
            drop(initial);

            let rss_start = sample_rss_kb(daemon_pid);
            let fd_start = sample_open_fds(daemon_pid);
            let mut rss_peak = rss_start;
            let mut fd_peak = fd_start;

            let mut reconnect_cycles = 0u64;
            let mut rpc_calls = 0u64;
            let mut rpc_errors = 0u64;
            let mut latencies = Vec::new();

            while start.elapsed() < target_duration {
                let cycle_start = Instant::now();
                let conn = match ProfileConnection::new_hosting(
                    profile_db.clone(),
                    None,
                    Some(plan.clone()),
                ) {
                    Ok(c) => c,
                    Err(_) => {
                        rpc_errors += 1;
                        continue;
                    }
                };
                match conn.handshake() {
                    Ok(_) => {
                        rpc_calls += 1;
                        if hosted_record(&paths).map(|r| r.process_id).ok() != Some(daemon_pid) {
                            rpc_errors += 1;
                        }
                    }
                    Err(_) => rpc_errors += 1,
                }
                latencies.push(cycle_start.elapsed().as_millis() as u64);

                for _ in 0..4 {
                    match conn.call(OP_WORK_ENHANCEMENTS_CONFIGURATION, json!({})) {
                        Ok(_) => rpc_calls += 1,
                        Err(_) => rpc_errors += 1,
                    }
                }
                drop(conn);
                reconnect_cycles += 1;

                if let Some(rss) = sample_rss_kb(daemon_pid) {
                    rss_peak = Some(rss_peak.map_or(rss, |p| p.max(rss)));
                }
                if let Some(fd) = sample_open_fds(daemon_pid) {
                    fd_peak = Some(fd_peak.map_or(fd, |p| p.max(fd)));
                }
            }

            let rss_end = sample_rss_kb(daemon_pid);
            let fd_end = sample_open_fds(daemon_pid);
            let rss_growth_kb = match (rss_start, rss_end) {
                (Some(s), Some(e)) => Some(e as i64 - s as i64),
                _ => None,
            };
            let fd_growth = match (fd_start, fd_end) {
                (Some(s), Some(e)) => Some(e as i64 - s as i64),
                _ => None,
            };

            kill_and_wait(daemon_pid, libc::SIGTERM, Duration::from_secs(5));
            let orphans = count_child_processes(daemon_pid);

            latencies.sort_unstable();
            let p50 = percentile(&latencies, 50);
            let p95 = percentile(&latencies, 95);
            let max = latencies.last().copied().unwrap_or(0);
            let passed = rpc_errors == 0 && reconnect_cycles > 0 && orphans == 0;

            Ok(SoakReport {
                duration_ms: start.elapsed().as_millis() as u64,
                reconnect_cycles,
                rpc_calls,
                rpc_errors,
                rss_start_kb: rss_start,
                rss_peak_kb: rss_peak,
                rss_end_kb: rss_end,
                rss_growth_kb,
                fd_start,
                fd_peak,
                fd_end,
                fd_growth,
                recovery_p50_ms: p50,
                recovery_p95_ms: p95,
                recovery_max_ms: max,
                orphaned_processes: orphans,
                passed,
                detail: format!(
                    "{reconnect_cycles} reconnects, {rpc_calls} RPCs ({rpc_errors} errors), p95={p95}ms"
                ),
            })
        })();

        match res {
            Ok(report) => report,
            Err(detail) => SoakReport {
                duration_ms: start.elapsed().as_millis() as u64,
                reconnect_cycles: 0,
                rpc_calls: 0,
                rpc_errors: 1,
                rss_start_kb: None,
                rss_peak_kb: None,
                rss_end_kb: None,
                rss_growth_kb: None,
                fd_start: None,
                fd_peak: None,
                fd_end: None,
                fd_growth: None,
                recovery_p50_ms: 0,
                recovery_p95_ms: 0,
                recovery_max_ms: 0,
                orphaned_processes: 0,
                passed: false,
                detail,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_scenario(name: &str, recovery_ms: Option<u64>) -> ScenarioReport {
        ScenarioReport {
            name: name.into(),
            passed: true,
            duration_ms: 50,
            recovery_ms,
            lost_work: 0,
            duplicated_work: 0,
            stuck_jobs: 0,
            conflicting_saves: 0,
            orphaned_processes: 0,
            detail: "ok".into(),
        }
    }

    fn ok_soak(rss_growth_kb: i64, fd_growth: i64) -> SoakReport {
        SoakReport {
            duration_ms: 5000,
            reconnect_cycles: 10,
            rpc_calls: 50,
            rpc_errors: 0,
            rss_start_kb: Some(16000),
            rss_peak_kb: Some((16000 + rss_growth_kb.max(0)) as u64),
            rss_end_kb: Some((16000 + rss_growth_kb) as u64),
            rss_growth_kb: Some(rss_growth_kb),
            fd_start: Some(12),
            fd_peak: Some((12 + fd_growth.max(0)) as u64),
            fd_end: Some((12 + fd_growth) as u64),
            fd_growth: Some(fd_growth),
            recovery_p50_ms: 15,
            recovery_p95_ms: 40,
            recovery_max_ms: 60,
            orphaned_processes: 0,
            passed: true,
            detail: "ok".into(),
        }
    }

    #[test]
    fn platform_guard_accepts_linux_and_macos_and_rejects_others() {
        assert_eq!(ensure_supported_platform("linux").unwrap(), "linux");
        assert_eq!(ensure_supported_platform("macos").unwrap(), "macos");
        let err = ensure_supported_platform("windows").unwrap_err();
        assert!(err.contains("unsupported platform"), "{err}");
        let err_bsd = ensure_supported_platform("freebsd").unwrap_err();
        assert!(err_bsd.contains("unsupported platform"), "{err_bsd}");
    }

    #[test]
    fn regression_evaluator_flags_orphans_lost_work_and_rss_growth() {
        let base = BinarySuiteReport {
            role: "baseline".into(),
            binary_path: "/base/manvi".into(),
            version: "v0.1.0".into(),
            platform: "linux".into(),
            scenarios: vec![
                ok_scenario("kill", Some(100)),
                ok_scenario("restart", Some(120)),
            ],
            soak: ok_soak(512, 0),
            passed: true,
        };
        let mut cand = base.clone();
        cand.role = "candidate".into();
        cand.scenarios[0].orphaned_processes = 1;
        cand.scenarios[1].lost_work = 1;
        cand.soak.rss_growth_kb = Some(40 * 1024);

        let findings = evaluate_regressions(&cand, Some(&base));
        assert!(findings.iter().any(|f| f.metric == "orphaned_processes"));
        assert!(findings.iter().any(|f| f.metric == "lost_work"));
        assert!(findings.iter().any(|f| f.metric == "rss_growth_kb"));
    }
}
