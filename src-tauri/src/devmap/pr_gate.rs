//! Local `devcouncil pr-gate --format json` verifier adapter.
//!
//! Invokes an external `devcouncil` binary (strictly outside the repository
//! under analysis) so Waylode's merge-tree candidate verifier, land queue,
//! PR worktree checks, and review gate share the same fail-closed PR gate
//! verdict. Exit code 1 (blocking findings) and exit code 2 (degraded/error)
//! both fail closed.

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(test)]
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::engine::git_cli::git_text;

/// Maximum wall-clock time for a local `devcouncil pr-gate` invocation.
pub const PR_GATE_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum stdout/stderr bytes retained from `devcouncil pr-gate`.
const PR_GATE_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// Test seam: a `devcouncil` binary path returned ahead of env/PATH lookup.
#[cfg(test)]
static TEST_DEVCOUNCIL_BINARY: Mutex<Option<String>> = Mutex::new(None);
#[cfg(test)]
static TEST_DEVCOUNCIL_SERIAL: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) struct TestDevcouncilBinding(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

#[cfg(test)]
impl Drop for TestDevcouncilBinding {
    fn drop(&mut self) {
        *TEST_DEVCOUNCIL_BINARY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Bind a fake or explicit `devcouncil` binary for the duration of a test.
#[cfg(test)]
pub(crate) fn bind_test_devcouncil_binary(path: impl Into<String>) -> TestDevcouncilBinding {
    let serial = TEST_DEVCOUNCIL_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *TEST_DEVCOUNCIL_BINARY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(path.into());
    TestDevcouncilBinding(serial)
}

/// One finding item from `devcouncil.pr_gate/v1` JSON output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrGateFinding {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub gap_type: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub blocking: bool,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub line: Option<u64>,
    #[serde(default)]
    pub message: String,
}

/// One degraded check item from `devcouncil.pr_gate/v1` JSON output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrGateDegraded {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub message: String,
}

/// Subset of the `devcouncil.pr_gate/v1` JSON report consumed by Waylode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrGateReport {
    #[serde(default)]
    pub schema: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub status_description: Option<String>,
    #[serde(default)]
    pub findings: Vec<PrGateFinding>,
    #[serde(default)]
    pub degraded: Vec<PrGateDegraded>,
}

/// Normalized local verdict from running `devcouncil pr-gate --format json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrGateVerdict {
    pub exit_code: i32,
    pub passed: bool,
    pub blocked: bool,
    pub degraded: bool,
    pub report: Option<PrGateReport>,
    pub summary: String,
}

impl PrGateVerdict {
    /// Returns breaking-change findings reported by `pr-gate` (removed symbols,
    /// changed signatures with callers, and API shape mismatches).
    pub fn breaking_findings(&self) -> Vec<&PrGateFinding> {
        let Some(ref report) = self.report else {
            return Vec::new();
        };
        report
            .findings
            .iter()
            .filter(|f| {
                matches!(
                    f.gap_type.as_str(),
                    "breaking_symbol_removed" | "breaking_signature_changed" | "api_shape_mismatch"
                )
            })
            .collect()
    }

    /// Returns all blocking findings from the parsed report.
    pub fn blocking_findings(&self) -> Vec<&PrGateFinding> {
        let Some(ref report) = self.report else {
            return Vec::new();
        };
        report.findings.iter().filter(|f| f.blocking).collect()
    }
}

/// Refuses any executable located inside `repo_root` so an untrusted repository
/// or pull request cannot supply its own verifier binary.
pub fn ensure_outside_repo(repo_root: &Path, bin: &Path, name: &str) -> Result<(), String> {
    let resolved_root = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let resolved_bin = bin.canonicalize().unwrap_or_else(|_| bin.to_path_buf());
    if resolved_bin.starts_with(&resolved_root) {
        return Err(format!(
            "refusing {name} binary {:?} inside repository under analysis {:?}",
            bin, repo_root
        ));
    }
    Ok(())
}

/// Resolves the `devcouncil` binary strictly outside `repo_root`.
///
/// Order: test override -> `WAYLODE_DEVCOUNCIL_BIN` / `GITPULSE_DEVCOUNCIL_BIN`
/// / `DEVCOUNCIL_BIN` -> `PATH`.
pub fn resolve_devcouncil_binary(repo_root: &Path) -> Result<PathBuf, String> {
    #[cfg(test)]
    {
        if let Some(explicit) = TEST_DEVCOUNCIL_BINARY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            let path = PathBuf::from(&explicit);
            ensure_outside_repo(repo_root, &path, "devcouncil")?;
            return Ok(path);
        }
    }

    for key in [
        "WAYLODE_DEVCOUNCIL_BIN",
        "GITPULSE_DEVCOUNCIL_BIN",
        "DEVCOUNCIL_BIN",
    ] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                let path = PathBuf::from(trimmed);
                if !path.is_file() {
                    return Err(format!("{key} points to missing binary: {trimmed}"));
                }
                ensure_outside_repo(repo_root, &path, "devcouncil")?;
                return Ok(path);
            }
        }
    }

    if let Some(path) = find_in_path("devcouncil") {
        ensure_outside_repo(repo_root, &path, "devcouncil")?;
        return Ok(path);
    }

    Err("devcouncil binary not found on PATH or via WAYLODE_DEVCOUNCIL_BIN".to_string())
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let candidates = [format!("{program}.exe"), program.to_string()];
    #[cfg(not(windows))]
    let candidates = [program.to_string()];

    for dir in std::env::split_paths(&path_var) {
        for name in &candidates {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_sha40(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn degraded_verdict(exit_code: i32, summary: impl Into<String>) -> PrGateVerdict {
    PrGateVerdict {
        exit_code,
        passed: false,
        blocked: false,
        degraded: true,
        report: None,
        summary: summary.into(),
    }
}

/// Runs `devcouncil pr-gate --format json` locally against `repo_dir` for
/// `base_sha..head_sha`. Exit code 0 with `outcome == "success"` passes;
/// exit code 1 blocks; exit code 2 (or any timeout/exec/decode failure)
/// degrades and fails closed.
pub fn run_pr_gate(repo_dir: &Path, base_sha: &str, head_sha: Option<&str>) -> PrGateVerdict {
    if !is_sha40(base_sha) {
        return degraded_verdict(
            2,
            format!("invalid base commit SHA for pr-gate: {base_sha:?}"),
        );
    }
    if let Some(head) = head_sha {
        if !is_sha40(head) {
            return degraded_verdict(2, format!("invalid head commit SHA for pr-gate: {head:?}"));
        }
    }

    let devcouncil_bin = match resolve_devcouncil_binary(repo_dir) {
        Ok(bin) => bin,
        Err(reason) => return degraded_verdict(2, reason),
    };

    let mut cmd = Command::new(&devcouncil_bin);
    cmd.arg("pr-gate")
        .arg("--repo")
        .arg(repo_dir)
        .arg("--base")
        .arg(base_sha)
        .arg("--format")
        .arg("json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(head) = head_sha {
        cmd.arg("--head").arg(head);
    }
    if let Ok(resolved_dm) = crate::devmap::cli::resolve_binary() {
        let dm_path = PathBuf::from(&resolved_dm.path);
        if ensure_outside_repo(repo_dir, &dm_path, "devmap").is_ok() {
            cmd.arg("--devmap").arg(dm_path);
        }
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return degraded_verdict(2, format!("failed to spawn devcouncil pr-gate: {err}"));
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_handle =
        std::thread::spawn(move || read_bounded(stdout_pipe, PR_GATE_MAX_OUTPUT_BYTES));
    let stderr_handle = std::thread::spawn(move || read_bounded(stderr_pipe, 64 * 1024));

    let deadline = Instant::now() + PR_GATE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err("devcouncil pr-gate timed out".to_string());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("failed waiting on devcouncil pr-gate: {err}"));
            }
        }
    };

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    let status = match status {
        Ok(s) => s,
        Err(reason) => return degraded_verdict(2, reason),
    };
    let exit_code = status.code().unwrap_or(2);
    let report: Option<PrGateReport> = serde_json::from_slice(&stdout_bytes).ok();

    match exit_code {
        0 => {
            let Some(rep) = report else {
                return degraded_verdict(
                    2,
                    "devcouncil pr-gate exited 0 but emitted invalid JSON".to_string(),
                );
            };
            if rep.outcome == "success" || rep.outcome == "skipped" {
                let summary = rep
                    .status_description
                    .clone()
                    .unwrap_or_else(|| "devcouncil pr-gate passed".to_string());
                PrGateVerdict {
                    exit_code: 0,
                    passed: true,
                    blocked: false,
                    degraded: false,
                    report: Some(rep),
                    summary,
                }
            } else {
                degraded_verdict(
                    2,
                    format!(
                        "devcouncil pr-gate exited 0 with unexpected outcome {:?}",
                        rep.outcome
                    ),
                )
            }
        }
        1 => {
            let summary = summarize_failure(report.as_ref(), &stderr_bytes, exit_code);
            PrGateVerdict {
                exit_code: 1,
                passed: false,
                blocked: true,
                degraded: false,
                report,
                summary,
            }
        }
        code => {
            let summary = summarize_failure(report.as_ref(), &stderr_bytes, code);
            PrGateVerdict {
                exit_code: code,
                passed: false,
                blocked: false,
                degraded: true,
                report,
                summary,
            }
        }
    }
}

fn read_bounded<R: std::io::Read>(pipe: Option<R>, limit: usize) -> Vec<u8> {
    let Some(reader) = pipe else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    let _ = std::io::Read::take(reader, limit as u64).read_to_end(&mut buf);
    buf
}

fn summarize_failure(report: Option<&PrGateReport>, stderr_bytes: &[u8], exit_code: i32) -> String {
    if let Some(rep) = report {
        let mut parts: Vec<String> = Vec::new();
        for f in rep.findings.iter().filter(|f| f.blocking).take(5) {
            let loc = match (&f.path, f.line) {
                (Some(p), Some(l)) if !p.is_empty() && l > 0 => format!(" ({p}:{l})"),
                (Some(p), _) if !p.is_empty() => format!(" ({p})"),
                _ => String::new(),
            };
            parts.push(format!("{}{}: {}", f.gap_type, loc, f.message));
        }
        if !parts.is_empty() {
            return format!(
                "devcouncil pr-gate blocked (exit {exit_code}): {}",
                parts.join("; ")
            );
        }
        for d in rep.degraded.iter().take(5) {
            parts.push(format!("{}: {}", d.code, d.message));
        }
        if !parts.is_empty() {
            return format!(
                "devcouncil pr-gate degraded (exit {exit_code}): {}",
                parts.join("; ")
            );
        }
        if let Some(ref desc) = rep.status_description {
            if !desc.trim().is_empty() {
                return desc.clone();
            }
        }
        if let Some(ref code) = rep.error_code {
            if !code.trim().is_empty() {
                return format!("devcouncil pr-gate error ({code}, exit {exit_code})");
            }
        }
    }
    let stderr_text = String::from_utf8_lossy(stderr_bytes).trim().to_string();
    if !stderr_text.is_empty() {
        format!("devcouncil pr-gate failed (exit {exit_code}): {stderr_text}")
    } else {
        format!("devcouncil pr-gate failed with exit code {exit_code}")
    }
}

/// `CandidateVerifier`-compatible function that runs `devcouncil pr-gate --format json`
/// in a detached scratch worktree for `candidate` against its first parent (`candidate^1`).
pub(crate) fn verify_candidate_with_pr_gate(scratch: &Path, candidate: &str) -> Result<(), String> {
    let base_sha = git_text(
        scratch,
        &["rev-parse", "--verify", &format!("{candidate}^1")],
    )
    .map_err(|e| {
        format!(
            "devcouncil pr-gate could not resolve base parent for candidate {candidate}: {}",
            e.message()
        )
    })?;
    let base_sha = base_sha.trim();
    let verdict = run_pr_gate(scratch, base_sha, Some(candidate));
    if verdict.passed {
        Ok(())
    } else {
        Err(format!(
            "devcouncil pr-gate rejected candidate {candidate} (exit {}): {}",
            verdict.exit_code, verdict.summary
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;

    #[cfg(unix)]
    fn write_fake_devcouncil(dir: &Path, exit_code: i32, stdout_json: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("devcouncil");
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{stdout_json}'\nexit {exit_code}\n");
        std::fs::write(&bin, script).unwrap();
        let mut perms = std::fs::metadata(&bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin, perms).unwrap();
        bin
    }

    #[test]
    fn refuses_binary_inside_repository_under_test() {
        let repo = tempfile::tempdir().unwrap();
        let inner = repo.path().join("bin").join("devcouncil");
        std::fs::create_dir_all(inner.parent().unwrap()).unwrap();
        std::fs::write(&inner, "#!/bin/sh\nexit 0\n").unwrap();
        let err = ensure_outside_repo(repo.path(), &inner, "devcouncil").unwrap_err();
        assert!(err.contains("inside repository"), "unexpected error: {err}");
    }

    #[cfg(unix)]
    #[test]
    fn run_pr_gate_maps_exit_codes_0_1_2() {
        let repo = crate::test_support::git_repo();
        std::fs::write(repo.path().join("a.rs"), "fn a() {}\n").unwrap();
        git_in(repo.path(), &["add", "."]);
        git_in(repo.path(), &["commit", "-q", "-m", "base"]);
        let base = git_text(repo.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(repo.path().join("a.rs"), "fn b() {}\n").unwrap();
        git_in(repo.path(), &["add", "."]);
        git_in(repo.path(), &["commit", "-q", "-m", "head"]);
        let head = git_text(repo.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let bin_dir = tempfile::tempdir().unwrap();

        // Exit 0 -> passed
        let bin0 = write_fake_devcouncil(
            bin_dir.path(),
            0,
            r#"{"schema":"devcouncil.pr_gate/v1","outcome":"success","exit_code":0,"findings":[],"degraded":[]}"#,
        );
        {
            let _g = bind_test_devcouncil_binary(bin0.to_string_lossy());
            let v = run_pr_gate(repo.path(), &base, Some(&head));
            assert!(v.passed && !v.blocked && !v.degraded && v.exit_code == 0);
        }

        // Exit 1 -> blocked with breaking findings
        let bin1 = write_fake_devcouncil(
            bin_dir.path(),
            1,
            r#"{"schema":"devcouncil.pr_gate/v1","outcome":"failure","exit_code":1,"findings":[{"id":"f1","gap_type":"breaking_symbol_removed","severity":"high","blocking":true,"path":"a.rs","message":"Removed symbol may break callers."}],"degraded":[]}"#,
        );
        {
            let _g = bind_test_devcouncil_binary(bin1.to_string_lossy());
            let v = run_pr_gate(repo.path(), &base, Some(&head));
            assert!(!v.passed && v.blocked && !v.degraded && v.exit_code == 1);
            assert_eq!(v.breaking_findings().len(), 1);
            assert!(verify_candidate_with_pr_gate(repo.path(), &head).is_err());
        }

        // Exit 2 -> degraded
        let bin2 = write_fake_devcouncil(
            bin_dir.path(),
            2,
            r#"{"schema":"devcouncil.pr_gate/v1","outcome":"error","exit_code":2,"error_code":"degraded","findings":[],"degraded":[{"code":"preview_parse_failed","path":"a.rs","message":"DevMap preview failed to parse."}]}"#,
        );
        {
            let _g = bind_test_devcouncil_binary(bin2.to_string_lossy());
            let v = run_pr_gate(repo.path(), &base, Some(&head));
            assert!(!v.passed && !v.blocked && v.degraded && v.exit_code == 2);
            assert!(verify_candidate_with_pr_gate(repo.path(), &head).is_err());
        }
    }
}
