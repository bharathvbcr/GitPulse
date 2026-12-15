//! Managed `devmap` CLI sidecar client for diagnostics and MCP parity.
//!
//! Delegates structural diagnostics (`diagnostics`, `architecture`, `bloat`,
//! `dead`, `clones`, `intel`) to the installed `devmap` binary so Waylode
//! desktop views and `waylode-mcp` clients always receive the full upstream
//! JSON payload without vendored crate drift or manual Rust adapter stripping.
//!
//! Security & reliability invariants:
//! - Repository validation (`validate_repo_git_safe`) and repository trust
//!   approval (`repository_trust::require`) are enforced BEFORE binary
//!   discovery or subprocess execution.
//! - Active index builds (`is_build_in_flight`) refuse concurrent sidecar reads
//!   rather than racing the store writer.
//! - Strict wall-clock timeouts (`SIDECAR_DEADLINE`), bounded stdout capture
//!   (`STDOUT_CAP`), and `ProcessObserver` cancellation hooks guarantee a slow
//!   or hung `devmap` subprocess never blocks the Tauri IPC pool.
//! - Missing binaries, untrusted repositories, timeouts, cancellations,
//!   version-incompatible subcommands, and non-JSON stdout ALWAYS return an
//!   explicit `available: false` envelope with a reason — never zero findings.

use super::cli::{is_build_in_flight, resolve_binary, DevmapLookup, ResolvedDevmap, STDOUT_CAP};
use crate::engine::git_cli::validate_repo_git_safe;
use crate::engine::process::{self, BoundedRun, OutputStream, ProcessObserver};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Wall-clock budget for one `devmap` sidecar diagnostic invocation.
pub const SIDECAR_DEADLINE: Duration = Duration::from_secs(60);

/// Envelope returned by Tauri IPC commands backed by the `devmap` sidecar.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarResult {
    pub available: bool,
    pub reason: Option<String>,
    pub binary: Option<String>,
    pub lookup: Option<DevmapLookup>,
    #[serde(default)]
    pub cancelled: bool,
    /// Unmodified structured JSON payload emitted by `devmap --json`.
    pub payload: Option<Value>,
}

impl SidecarResult {
    pub fn unavailable(
        reason: impl Into<String>,
        binary: Option<&ResolvedDevmap>,
        cancelled: bool,
    ) -> Self {
        Self {
            available: false,
            reason: Some(reason.into()),
            binary: binary.map(|b| b.path.clone()),
            lookup: binary.map(|b| b.lookup.clone()),
            cancelled,
            payload: None,
        }
    }

    pub fn ok(binary: &ResolvedDevmap, payload: Value) -> Self {
        Self {
            available: true,
            reason: None,
            binary: Some(binary.path.clone()),
            lookup: Some(binary.lookup.clone()),
            cancelled: false,
            payload: Some(payload),
        }
    }
}

/// Raw subprocess outcome used by the testable runner seam.
#[derive(Debug, Clone)]
pub(crate) struct RawSubprocessOutput {
    pub success: bool,
    pub status_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub cancelled: bool,
}

/// Observer forwarding a caller cancellation flag into `process::run_observed`.
struct SidecarObserver<F: Fn() -> bool> {
    is_cancelled: F,
}

impl<F: Fn() -> bool> ProcessObserver for SidecarObserver<F> {
    fn cancelled(&self) -> bool {
        (self.is_cancelled)()
    }

    fn cancellation(&self) -> Option<CommandError> {
        Some(CommandError::plain("devmap sidecar query cancelled"))
    }

    fn output(&mut self, _stream: OutputStream, _bytes: &[u8]) {}
}

/// Detects CLI argument/subcommand rejection from an older `devmap` binary.
pub fn is_version_incompatible_error(stderr: &str, stdout: &str) -> bool {
    let combined = format!("{stderr}\n{stdout}").to_ascii_lowercase();
    combined.contains("unrecognized subcommand")
        || combined.contains("unexpected argument")
        || combined.contains("unknown subcommand")
        || combined.contains("wasn't expected, or isn't valid in this context")
}

/// Format a bounded failure reason from stderr/stdout, highlighting version
/// incompatibility when an older `devmap` binary rejects a newer subcommand or flag.
fn format_failure_reason(subcommand: &str, status_code: i32, stdout: &str, stderr: &str) -> String {
    let msg = stderr.trim();
    let detail = if msg.is_empty() { stdout.trim() } else { msg };
    if is_version_incompatible_error(stderr, stdout) {
        let snippet: String = detail.chars().take(240).collect();
        return format!(
            "installed devmap binary does not support `{subcommand}` or its flags (upgrade devmap): {snippet}"
        );
    }
    if detail.is_empty() {
        format!("devmap {subcommand} exited {status_code}")
    } else {
        detail.chars().take(512).collect()
    }
}

/// Execute `devmap` via the shared bounded process runner with cancellation support.
fn run_sidecar_process<F>(
    binary: &ResolvedDevmap,
    repo: &Path,
    args: &[String],
    deadline: Duration,
    is_cancelled: F,
) -> Result<RawSubprocessOutput, CommandError>
where
    F: Fn() -> bool,
{
    if is_cancelled() {
        return Ok(RawSubprocessOutput {
            success: false,
            status_code: -1,
            stdout: Vec::new(),
            stderr: b"devmap sidecar query cancelled".to_vec(),
            cancelled: true,
        });
    }
    let mut cmd = Command::new(&binary.path);
    cmd.current_dir(repo);
    cmd.args(args);
    let mut observer = SidecarObserver { is_cancelled };
    let run: BoundedRun = process::with_unmetered_spawn_rate(|| {
        process::run_observed(
            &mut cmd,
            "devmap",
            deadline,
            None,
            STDOUT_CAP,
            &mut observer,
        )
    })?;
    if run.cancelled {
        return Ok(RawSubprocessOutput {
            success: false,
            status_code: run.status_code,
            stdout: Vec::new(),
            stderr: b"devmap sidecar query cancelled".to_vec(),
            cancelled: true,
        });
    }
    let complete = run.require_complete("devmap")?;
    Ok(RawSubprocessOutput {
        success: complete.success,
        status_code: complete.status_code,
        stdout: complete.stdout,
        stderr: complete.stderr,
        cancelled: false,
    })
}

/// Shared execution core for both Tauri commands and MCP parity proxies.
///
/// Enforces:
/// 1. Git-safe repository validation (`validate_repo_git_safe`)
/// 2. Explicit repository trust approval (`repository_trust::require`)
/// 3. Build-in-flight guard (`is_build_in_flight`)
/// 4. Binary resolution (`resolve_binary`) or caller-provided resolver
/// 5. Bounded subprocess execution with timeout & cancellation
/// 6. Strict JSON object parsing & error/version-incompatibility checks
pub(crate) fn invoke_sidecar_with<R, E>(
    tool_label: &str,
    subcommand: &str,
    repo_path: &str,
    extra_args: &[String],
    deadline: Duration,
    resolve_bin: R,
    runner: E,
) -> SidecarResult
where
    R: FnOnce() -> Result<ResolvedDevmap, String>,
    E: FnOnce(
        &ResolvedDevmap,
        &Path,
        &[String],
        Duration,
    ) -> Result<RawSubprocessOutput, CommandError>,
{
    let repo = match validate_repo_git_safe(repo_path) {
        Ok(repo) => repo,
        Err(e) => return SidecarResult::unavailable(e.into_message(), None, false),
    };
    if crate::repository_trust::require(&repo).is_err() {
        return SidecarResult::unavailable(
            format!(
                "{tool_label} runs the devmap program, which Waylode starts only in a repository a person approved; \
                 approve it in Waylode or with {}, or run `devmap {subcommand}` yourself",
                crate::repository_trust::trust_command(&repo)
            ),
            None,
            false,
        );
    }
    let repo_str = repo.to_string_lossy().into_owned();
    if is_build_in_flight(&repo_str) {
        return SidecarResult::unavailable(
            format!(
                "a devmap build is running for {repo_str}; {tool_label} refused until it finishes"
            ),
            None,
            false,
        );
    }
    let binary = match resolve_bin() {
        Ok(b) => b,
        Err(reason) => return SidecarResult::unavailable(reason, None, false),
    };

    let mut args: Vec<String> = Vec::with_capacity(extra_args.len() + 6);
    args.push(subcommand.to_string());
    args.push("--root".to_string());
    args.push(repo_str);
    args.push("--json".to_string());
    args.push("--progress".to_string());
    args.push("never".to_string());
    args.extend(extra_args.iter().cloned());

    let out = match runner(&binary, &repo, &args, deadline) {
        Ok(out) => out,
        Err(e) => {
            let msg = e.into_message();
            let cancelled = msg.to_ascii_lowercase().contains("cancelled");
            return SidecarResult::unavailable(msg, Some(&binary), cancelled);
        }
    };
    if out.cancelled {
        return SidecarResult::unavailable(
            format!("{tool_label} cancelled before completion"),
            Some(&binary),
            true,
        );
    }

    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let stderr_str = String::from_utf8_lossy(&out.stderr);
    if !out.success {
        let reason = format_failure_reason(subcommand, out.status_code, &stdout_str, &stderr_str);
        return SidecarResult::unavailable(reason, Some(&binary), false);
    }

    let trimmed = stdout_str.trim();
    if trimmed.is_empty() {
        return SidecarResult::unavailable(
            format!("devmap {subcommand} returned empty stdout"),
            Some(&binary),
            false,
        );
    }

    let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
        return SidecarResult::unavailable(
            format!("devmap {subcommand} returned non-JSON stdout"),
            Some(&binary),
            false,
        );
    };
    let Value::Object(obj) = parsed else {
        return SidecarResult::unavailable(
            format!("devmap {subcommand} returned a JSON value instead of an object"),
            Some(&binary),
            false,
        );
    };
    if let Some(err) = obj.get("error").and_then(Value::as_str) {
        if !err.trim().is_empty() {
            return SidecarResult::unavailable(err, Some(&binary), false);
        }
    }
    if obj.get("ok") == Some(&Value::Bool(false)) {
        let reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("devmap returned ok=false despite exit 0");
        return SidecarResult::unavailable(reason, Some(&binary), false);
    }

    SidecarResult::ok(&binary, Value::Object(obj))
}

/// Invoke `devmap <subcommand> --json` for a Tauri command with optional cancellation.
pub fn invoke_json<F>(
    tool_label: &str,
    subcommand: &str,
    repo_path: &str,
    extra_args: &[String],
    deadline: Duration,
    is_cancelled: F,
) -> SidecarResult
where
    F: Fn() -> bool,
{
    invoke_sidecar_with(
        tool_label,
        subcommand,
        repo_path,
        extra_args,
        deadline,
        resolve_binary,
        |binary, repo, args, budget| run_sidecar_process(binary, repo, args, budget, is_cancelled),
    )
}

/// Convert a [`SidecarResult`] into an MCP JSON response envelope that preserves
/// every upstream field unmodified when available, or returns
/// `{"available": false, "reason": "..."}` when unavailable.
pub fn into_mcp_value(result: SidecarResult, extra_fields: &[(&str, Value)]) -> Value {
    if !result.available {
        let mut obj = serde_json::Map::new();
        obj.insert("available".into(), json!(false));
        obj.insert(
            "reason".into(),
            json!(result
                .reason
                .unwrap_or_else(|| "devmap sidecar unavailable".into())),
        );
        for (k, v) in extra_fields {
            obj.entry((*k).to_string()).or_insert_with(|| v.clone());
        }
        return Value::Object(obj);
    }
    let mut obj = match result.payload {
        Some(Value::Object(map)) => map,
        _ => {
            return json!({
                "available": false,
                "reason": "devmap sidecar returned no payload object",
            });
        }
    };
    obj.insert("available".into(), json!(true));
    obj.entry("reason".to_string()).or_insert(Value::Null);
    for (k, v) in extra_fields {
        obj.entry((*k).to_string()).or_insert_with(|| v.clone());
    }
    Value::Object(obj)
}

/// Invoke `devmap diagnostics --json` for Tauri IPC.
pub fn diagnostics<F>(
    repo_path: &str,
    budget: Option<u32>,
    paths: &[String],
    no_churn: bool,
    is_cancelled: F,
) -> SidecarResult
where
    F: Fn() -> bool,
{
    let mut args = Vec::new();
    if let Some(b) = budget {
        args.push("--budget".into());
        args.push(b.to_string());
    }
    for path in paths {
        if !path.trim().is_empty() {
            args.push("--path".into());
            args.push(path.clone());
        }
    }
    if no_churn {
        args.push("--no-churn".into());
    }
    invoke_json(
        "cmd_devmap_diagnostics",
        "diagnostics",
        repo_path,
        &args,
        SIDECAR_DEADLINE,
        is_cancelled,
    )
}

/// Invoke `devmap intel --json` (graph health: `god_nodes`, `circular_imports`,
/// `hotspots`, and provenance flags) for Tauri IPC.
pub fn graph_health<F>(
    repo_path: &str,
    budget: Option<u32>,
    path: Option<&str>,
    is_cancelled: F,
) -> SidecarResult
where
    F: Fn() -> bool,
{
    let mut args = Vec::new();
    if let Some(b) = budget {
        args.push("--budget".into());
        args.push(b.to_string());
    }
    if let Some(p) = path.filter(|p| !p.trim().is_empty()) {
        args.push("--path".into());
        args.push(p.to_string());
    }
    invoke_json(
        "cmd_devmap_graph_health",
        "intel",
        repo_path,
        &args,
        SIDECAR_DEADLINE,
        is_cancelled,
    )
}

/// Invoke a `devmap` sidecar subcommand for MCP parity and return the raw
/// upstream JSON object (with `available: true`) or `available: false`.
pub fn invoke_mcp(
    tool_name: &str,
    subcommand: &str,
    repo_path: &str,
    extra_args: &[String],
    extra_fields: &[(&str, Value)],
) -> Value {
    let result = invoke_json(
        tool_name,
        subcommand,
        repo_path,
        extra_args,
        SIDECAR_DEADLINE,
        || false,
    );
    into_mcp_value(result, extra_fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_repo(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("waylode-sidecar-{label}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        crate::test_support::git_in(&dir, &["init", "-q"]);
        dir
    }

    fn fake_binary() -> ResolvedDevmap {
        ResolvedDevmap {
            path: "/fake/bin/devmap".into(),
            lookup: DevmapLookup::TestOverride,
        }
    }

    #[test]
    fn untrusted_repo_is_refused_before_spawning_sidecar() {
        let repo = scratch_repo("untrusted");
        let spawned = Arc::new(AtomicBool::new(false));
        let spawned_clone = Arc::clone(&spawned);

        let res = invoke_sidecar_with(
            "devmap_diagnostics",
            "diagnostics",
            repo.to_str().unwrap(),
            &[],
            Duration::from_secs(5),
            || Ok(fake_binary()),
            move |_, _, _, _| {
                spawned_clone.store(true, Ordering::SeqCst);
                unreachable!("must not spawn for untrusted repo")
            },
        );
        assert!(!res.available);
        assert!(!spawned.load(Ordering::SeqCst));
        let reason = res.reason.unwrap_or_default();
        assert!(
            reason.contains("approved") || reason.contains("trust"),
            "expected trust reason, got: {reason}"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn missing_binary_returns_available_false_with_reason() {
        let repo = scratch_repo("missing-bin");
        let _trust = crate::repository_trust::test_allow(&repo);

        let res = invoke_sidecar_with(
            "devmap_diagnostics",
            "diagnostics",
            repo.to_str().unwrap(),
            &[],
            Duration::from_secs(5),
            || Err("devmap binary not found on PATH".into()),
            |_, _, _, _| unreachable!("must not run when binary missing"),
        );
        assert!(!res.available);
        assert!(res.payload.is_none());
        assert_eq!(
            res.reason.as_deref(),
            Some("devmap binary not found on PATH")
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn timeout_returns_available_false_with_reason() {
        let repo = scratch_repo("timeout");
        let _trust = crate::repository_trust::test_allow(&repo);

        let res = invoke_sidecar_with(
            "devmap_diagnostics",
            "diagnostics",
            repo.to_str().unwrap(),
            &[],
            Duration::from_millis(50),
            || Ok(fake_binary()),
            |_, _, _, _| Err(CommandError::plain("devmap timed out after 0.05s")),
        );
        assert!(!res.available);
        assert!(!res.cancelled);
        assert!(res.reason.as_deref().unwrap_or("").contains("timed out"));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn cancellation_token_short_circuits_before_spawn() {
        let repo = scratch_repo("cancel");
        let _trust = crate::repository_trust::test_allow(&repo);

        let res = invoke_sidecar_with(
            "cmd_devmap_diagnostics",
            "diagnostics",
            repo.to_str().unwrap(),
            &[],
            Duration::from_secs(5),
            || Ok(fake_binary()),
            |_, _, _, _| {
                Ok(RawSubprocessOutput {
                    success: false,
                    status_code: -1,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    cancelled: true,
                })
            },
        );
        assert!(!res.available);
        assert!(res.cancelled);
        assert!(res.reason.as_deref().unwrap_or("").contains("cancelled"));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn non_json_stdout_returns_available_false() {
        let repo = scratch_repo("non-json");
        let _trust = crate::repository_trust::test_allow(&repo);

        let res = invoke_sidecar_with(
            "devmap_clones",
            "clones",
            repo.to_str().unwrap(),
            &[],
            Duration::from_secs(5),
            || Ok(fake_binary()),
            |_, _, _, _| {
                Ok(RawSubprocessOutput {
                    success: true,
                    status_code: 0,
                    stdout: b"not valid json at all".to_vec(),
                    stderr: Vec::new(),
                    cancelled: false,
                })
            },
        );
        assert!(!res.available);
        assert!(res
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("non-JSON stdout"));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn version_incompatible_subcommand_reports_upgrade_hint() {
        let repo = scratch_repo("old-version");
        let _trust = crate::repository_trust::test_allow(&repo);

        let res = invoke_sidecar_with(
            "devmap_bloat",
            "bloat",
            repo.to_str().unwrap(),
            &[],
            Duration::from_secs(5),
            || Ok(fake_binary()),
            |_, _, _, _| {
                Ok(RawSubprocessOutput {
                    success: false,
                    status_code: 2,
                    stdout: Vec::new(),
                    stderr: b"error: unrecognized subcommand 'bloat'".to_vec(),
                    cancelled: false,
                })
            },
        );
        assert!(!res.available);
        let reason = res.reason.unwrap_or_default();
        assert!(reason.contains("upgrade devmap"), "got: {reason}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn raw_json_passthrough_preserves_all_upstream_fields() {
        let repo = scratch_repo("passthrough");
        let _trust = crate::repository_trust::test_allow(&repo);

        let upstream = json!({
            "items": [{
                "symbol_name": "orphan_fn",
                "file_path": "src/orphan.rs",
                "confidence": 0.8,
                "is_exempt": false,
                "evidence": { "sites": 2, "first_path": "src/caller.rs", "first_line": 42 }
            }],
            "dead_clusters": [{
                "cluster_id": 1,
                "members": ["src/a.rs::foo", "src/b.rs::bar"],
                "size": 2,
                "confidence": 0.7,
                "reason": "only referenced within cycle"
            }],
            "dead_clusters_truncated": 0,
            "excluded": { "not_examined": 5, "exempt": 1, "languages": [] },
            "future_upstream_field": { "nested": true }
        });
        let bytes = serde_json::to_vec(&upstream).unwrap();

        let res = invoke_sidecar_with(
            "devmap_dead_symbols",
            "dead",
            repo.to_str().unwrap(),
            &["--budget".into(), "4000".into()],
            Duration::from_secs(5),
            || Ok(fake_binary()),
            move |_, _, args, _| {
                assert_eq!(args[0], "dead");
                assert!(args.contains(&"--json".to_string()));
                assert!(args.contains(&"--budget".to_string()));
                assert!(args.contains(&"4000".to_string()));
                Ok(RawSubprocessOutput {
                    success: true,
                    status_code: 0,
                    stdout: bytes,
                    stderr: Vec::new(),
                    cancelled: false,
                })
            },
        );
        assert!(res.available, "{:?}", res.reason);
        let mcp = into_mcp_value(res, &[]);
        assert_eq!(mcp["available"], true);
        assert_eq!(mcp["dead_clusters"][0]["cluster_id"], 1);
        assert_eq!(mcp["excluded"]["not_examined"], 5);
        assert_eq!(mcp["items"][0]["evidence"]["first_line"], 42);
        assert_eq!(mcp["future_upstream_field"]["nested"], true);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn real_process_runner_respects_cancellation_flag() {
        let repo = scratch_repo("real-cancel");
        let _trust = crate::repository_trust::test_allow(&repo);

        let cancel = Arc::new(AtomicBool::new(true));
        let binary = fake_binary();
        let out = run_sidecar_process(
            &binary,
            &repo,
            &["diagnostics".into(), "--json".into()],
            Duration::from_secs(5),
            move || cancel.load(Ordering::Relaxed),
        )
        .expect("cancelled before spawn returns cancelled outcome");
        assert!(out.cancelled);
        assert!(!out.success);
        let _ = std::fs::remove_dir_all(&repo);
    }
}
