//! Local policy daemon (`wayloded --policy-daemon`) server and MDM policy engine.

use super::ipc::{
    PolicyDaemonRequest, PolicyDaemonResponse, PolicyDaemonStatus, MAX_IPC_LINE_BYTES,
};
use super::mdm::{
    load_mdm_artifacts_from_dir, ORG_POLICY_BUNDLE_FILE, PINNED_KEYS_FILE, REVOCATIONS_FILE,
};
use super::state::AntiRollbackState;
use crate::daemon_lock::{self, Acquire};
use crate::harness::policy::{HostScope, PolicyStatus, PolicyVerdict};
use crate::harness::protocol::{RawDecision, OP_POLICY_CHECK_COMMAND, OP_POLICY_CHECK_FILE};
use crate::harness::sidecar::{self, DEFAULT_CALL_TIMEOUT};
use crate::remote::config::OrgPolicyBundle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Single-owner lock file for `wayloded --policy-daemon`, stored in `state_dir`.
pub const POLICY_DAEMON_LOCK_FILE: &str = "wayloded-policy.lock";

#[derive(Debug, Clone)]
pub struct PolicyDaemonConfig {
    pub mdm_dir: PathBuf,
    pub state_dir: PathBuf,
    pub socket_path: PathBuf,
    pub require_root: bool,
}

impl PolicyDaemonConfig {
    pub fn system_default() -> Self {
        Self {
            mdm_dir: super::mdm::default_mdm_policy_dir(),
            state_dir: super::mdm::default_policy_state_dir(),
            socket_path: super::mdm::default_policy_socket_path(),
            require_root: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    exists: bool,
    len: u64,
    mtime_nanos: u128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MdmDirStamp {
    keys: FileStamp,
    bundle: FileStamp,
    revocations: FileStamp,
}

fn file_stamp(path: &Path) -> FileStamp {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            let mtime_nanos = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            FileStamp {
                exists: true,
                len: meta.len(),
                mtime_nanos,
            }
        }
        Err(_) => FileStamp {
            exists: false,
            len: 0,
            mtime_nanos: 0,
        },
    }
}

fn mdm_dir_stamp(mdm_dir: &Path) -> MdmDirStamp {
    MdmDirStamp {
        keys: file_stamp(&mdm_dir.join(PINNED_KEYS_FILE)),
        bundle: file_stamp(&mdm_dir.join(ORG_POLICY_BUNDLE_FILE)),
        revocations: file_stamp(&mdm_dir.join(REVOCATIONS_FILE)),
    }
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// Builds a fail-closed hard-blocking [`PolicyVerdict`] attributed to the MDM
/// policy daemon.
pub fn fail_closed_verdict(target: &str, rule: &str, reason: impl Into<String>) -> PolicyVerdict {
    let reason = reason.into();
    PolicyVerdict {
        status: PolicyStatus::Blocked,
        checked: false,
        target: target.to_string(),
        rule: rule.to_string(),
        severity: "hard".to_string(),
        reason: reason.clone(),
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: String::new(),
        detail: reason,
        detail_code: "mdm_fail_closed".to_string(),
    }
}

/// Evaluates verified MDM policy bundles and delegates file/command checks to
/// `manvi serve` with `enforce_allowlist: true`.
pub struct PolicyEngine {
    config: PolicyDaemonConfig,
    last_stamp: Option<MdmDirStamp>,
    active_bundle: Option<OrgPolicyBundle>,
    anti_rollback: Option<AntiRollbackState>,
    last_error: Option<String>,
}

impl PolicyEngine {
    pub fn new(config: PolicyDaemonConfig) -> Self {
        Self {
            config,
            last_stamp: None,
            active_bundle: None,
            anti_rollback: None,
            last_error: None,
        }
    }

    /// Reloads MDM artifacts on startup or whenever files change, verifies
    /// signature, `key_id`, `issued_at`, `expires_at`, revocations, and
    /// anti-rollback state, and persists updated anti-rollback state.
    pub fn refresh_and_verify(&mut self, now_secs: i64) -> Result<&OrgPolicyBundle, String> {
        let stamp = mdm_dir_stamp(&self.config.mdm_dir);
        let needs_reload = self.last_stamp.as_ref() != Some(&stamp)
            || self.active_bundle.is_none()
            || self.anti_rollback.is_none();

        if needs_reload {
            let mut state =
                AntiRollbackState::load_from_dir(&self.config.state_dir, self.config.require_root)
                    .map_err(|e| {
                        self.active_bundle = None;
                        self.last_error = Some(e.clone());
                        e
                    })?;

            let artifacts =
                load_mdm_artifacts_from_dir(&self.config.mdm_dir, self.config.require_root)
                    .map_err(|e| {
                        self.active_bundle = None;
                        self.last_stamp = Some(stamp.clone());
                        self.last_error = Some(e.clone());
                        e
                    })?;

            let verifying_key = artifacts
                .key_set
                .key_for(&artifacts.bundle.key_id)
                .map_err(|e| {
                    self.active_bundle = None;
                    self.last_stamp = Some(stamp.clone());
                    self.last_error = Some(e.clone());
                    e
                })?;

            let mut external_revoked = state.revoked_ids_for(&artifacts.bundle.org_id);
            external_revoked.extend(artifacts.revocations.revoked_bundle_ids.iter().cloned());

            artifacts
                .bundle
                .verify_with_revocations(verifying_key, now_secs, &external_revoked)
                .map_err(|e| {
                    self.active_bundle = None;
                    self.last_stamp = Some(stamp.clone());
                    self.last_error = Some(e.clone());
                    e
                })?;

            let changed = state
                .verify_and_record(
                    &artifacts.bundle,
                    &artifacts.bundle_sha256,
                    &artifacts.revocations.revoked_bundle_ids,
                )
                .map_err(|e| {
                    self.active_bundle = None;
                    self.last_stamp = Some(stamp.clone());
                    self.last_error = Some(e.clone());
                    e
                })?;

            if changed {
                state.save_to_dir(&self.config.state_dir).map_err(|e| {
                    self.active_bundle = None;
                    self.last_error = Some(e.clone());
                    e
                })?;
            }

            self.last_stamp = Some(stamp);
            self.anti_rollback = Some(state);
            self.active_bundle = Some(artifacts.bundle);
            self.last_error = None;
        } else if let Some(bundle) = &self.active_bundle {
            // Re-check expiration on every request even if no files changed.
            if now_secs >= bundle.expires_at {
                let err = "enterprise policy bundle is expired".to_string();
                self.active_bundle = None;
                self.last_error = Some(err.clone());
                return Err(err);
            }
        }

        self.active_bundle.as_ref().ok_or_else(|| {
            self.last_error
                .clone()
                .unwrap_or_else(|| "no valid MDM org policy bundle loaded".into())
        })
    }

    pub fn status(&mut self, now_secs: i64) -> PolicyDaemonStatus {
        let sidecar_available = sidecar::resolve_binary().is_some();
        match self.refresh_and_verify(now_secs) {
            Ok(bundle) => PolicyDaemonStatus {
                ok: sidecar_available,
                org_id: Some(bundle.org_id.clone()),
                bundle_id: if bundle.bundle_id.is_empty() {
                    None
                } else {
                    Some(bundle.bundle_id.clone())
                },
                key_id: Some(bundle.key_id.clone()),
                expires_at: Some(bundle.expires_at),
                sidecar_available,
                error: if sidecar_available {
                    None
                } else {
                    Some("manvi sidecar binary is unavailable".into())
                },
            },
            Err(err) => PolicyDaemonStatus {
                ok: false,
                org_id: None,
                bundle_id: None,
                key_id: None,
                expires_at: None,
                sidecar_available,
                error: Some(err),
            },
        }
    }

    /// Evaluates a file write in both bound and unbound checkouts through the
    /// daemon's `manvi serve` sidecar with MDM `forbidden_changes` enforced.
    pub fn evaluate_file(
        &mut self,
        root: &str,
        path: &str,
        op: &str,
        scope: Option<&HostScope>,
        now_secs: i64,
    ) -> PolicyVerdict {
        let bundle = match self.refresh_and_verify(now_secs) {
            Ok(b) => b.clone(),
            Err(err) => return fail_closed_verdict(path, "mdm.policy_invalid", err),
        };

        let effective_scope = merge_mdm_scope(root, scope, &bundle, false);
        let mut params = serde_json::json!({ "root": root, "path": path, "op": op });
        if let Some(effective) = effective_scope {
            params["scope"] = serde_json::to_value(effective).unwrap_or(serde_json::Value::Null);
        }

        match sidecar::call_policy::<RawDecision>(
            OP_POLICY_CHECK_FILE,
            params,
            DEFAULT_CALL_TIMEOUT,
        ) {
            Ok(d) => PolicyVerdict::from_decision(path, d),
            Err(e) => fail_closed_verdict(
                path,
                "mdm.sidecar_unavailable",
                format!("MDM policy daemon could not reach manvi sidecar: {e}"),
            ),
        }
    }

    /// Evaluates a shell command through the daemon's `manvi serve` sidecar with
    /// MDM `forbidden_changes`, `allowed_commands`, and `enforce_allowlist: true`.
    pub fn evaluate_command(
        &mut self,
        root: &str,
        command: &str,
        scope: Option<&HostScope>,
        _caller_allowed: &[String],
        now_secs: i64,
    ) -> PolicyVerdict {
        let bundle = match self.refresh_and_verify(now_secs) {
            Ok(b) => b.clone(),
            Err(err) => return fail_closed_verdict(command, "mdm.policy_invalid", err),
        };

        let effective_scope = merge_mdm_scope(root, scope, &bundle, true);
        let mut params = serde_json::json!({
            "command": command,
            "root": root,
            "enforce_allowlist": true,
        });
        if let Some(effective) = effective_scope {
            params["scope"] = serde_json::to_value(effective).unwrap_or(serde_json::Value::Null);
        }
        if !bundle.allowed_commands.is_empty() {
            params["allowed_commands"] =
                serde_json::to_value(&bundle.allowed_commands).unwrap_or(serde_json::Value::Null);
        }

        match sidecar::call_policy::<RawDecision>(
            OP_POLICY_CHECK_COMMAND,
            params,
            DEFAULT_CALL_TIMEOUT,
        ) {
            Ok(d) => PolicyVerdict::from_decision(command, d),
            Err(e) => fail_closed_verdict(
                command,
                "mdm.sidecar_unavailable",
                format!("MDM policy daemon could not reach manvi sidecar: {e}"),
            ),
        }
    }

    pub fn handle_request(
        &mut self,
        req: PolicyDaemonRequest,
        now_secs: i64,
    ) -> PolicyDaemonResponse {
        match req {
            PolicyDaemonRequest::CheckFile {
                root,
                path,
                op,
                scope,
            } => PolicyDaemonResponse::Verdict {
                verdict: self.evaluate_file(&root, &path, &op, scope.as_ref(), now_secs),
            },
            PolicyDaemonRequest::CheckCommand {
                root,
                command,
                scope,
                allowed_commands,
            } => PolicyDaemonResponse::Verdict {
                verdict: self.evaluate_command(
                    &root,
                    &command,
                    scope.as_ref(),
                    &allowed_commands,
                    now_secs,
                ),
            },
            PolicyDaemonRequest::Status => PolicyDaemonResponse::Status {
                status: self.status(now_secs),
            },
        }
    }
}

/// Merges an MDM [`OrgPolicyBundle`] into an optional caller [`HostScope`].
///
/// - `forbidden_changes` is always unioned into `HostScope::forbidden_changes`.
///   When no caller scope is present (unbound checkout), a bundle scope with
///   `planned_files: ["**"]` is synthesized so `manvi serve` evaluates
///   `forbidden_changes` without blocking unrelated files as `scope.unplanned`.
/// - For commands, `scope.allowed_commands` is cleared so a user-writable task
///   scope can never widen the MDM bundle's `allowed_commands` (which are passed
///   at the top level with `enforce_allowlist: true`).
/// Merges MDM organization policy rules (`forbidden_changes` and command
/// allowlist restrictions) into the caller's [`HostScope`].
///
/// For unbound checkouts (`scope == None`), synthesizes a permissive
/// `planned_files: ["**"]` scope carrying the org's `forbidden_changes` so
/// enterprise write restrictions apply everywhere. For command checks, clears
/// any caller-supplied `allowed_commands` so callers cannot widen the org
/// allowlist.
pub fn merge_mdm_scope(
    root: &str,
    scope: Option<&HostScope>,
    bundle: &OrgPolicyBundle,
    for_command: bool,
) -> Option<HostScope> {
    match scope {
        Some(existing) => {
            let mut merged = existing.clone();
            for pattern in &bundle.forbidden_changes {
                if !merged.forbidden_changes.iter().any(|p| p == pattern) {
                    merged.forbidden_changes.push(pattern.clone());
                }
            }
            if for_command {
                // Never allow caller/task scope to widen the MDM org allowlist.
                merged.allowed_commands.clear();
            }
            Some(merged)
        }
        None => {
            if bundle.forbidden_changes.is_empty() && !for_command {
                return None;
            }
            let task_id = if bundle.bundle_id.is_empty() {
                format!("mdm:{}", bundle.org_id)
            } else {
                format!("mdm:{}:{}", bundle.org_id, bundle.bundle_id)
            };
            Some(HostScope {
                task_id,
                planned_files: vec!["**".to_string()],
                forbidden_changes: bundle.forbidden_changes.clone(),
                worktree: root.to_string(),
                allowed_commands: Vec::new(),
            })
        }
    }
}

/// Runs `wayloded --policy-daemon`.
///
/// When `once` is true, verifies the MDM bundle + anti-rollback state once,
/// prints JSON status to stdout, and returns exit code `0` (valid) or `1` (invalid).
pub fn run_policy_daemon(config: PolicyDaemonConfig, once: bool) -> i32 {
    if let Err(e) = std::fs::create_dir_all(&config.state_dir) {
        log::error!(
            target: "wayloded-policy",
            "cannot create state dir {}: {e}",
            config.state_dir.display()
        );
        return 1;
    }

    let _lock = match daemon_lock::acquire_named(
        &config.state_dir,
        POLICY_DAEMON_LOCK_FILE,
        env!("CARGO_PKG_VERSION"),
    ) {
        Acquire::Held(lock) => lock,
        Acquire::Occupied(owner) => {
            log::error!(
                target: "wayloded-policy",
                "another wayloded --policy-daemon already runs (pid {}, version {})",
                owner.pid.map_or("unknown".into(), |p| p.to_string()),
                owner.version.as_deref().unwrap_or("unknown"),
            );
            return 3;
        }
        Acquire::Unavailable(reason) => {
            log::error!(
                target: "wayloded-policy",
                "cannot take policy daemon lock: {reason}"
            );
            return 1;
        }
    };

    let mut engine = PolicyEngine::new(config.clone());
    let status = engine.status(now_unix_secs());

    if once {
        if let Ok(line) = serde_json::to_string(&status) {
            println!("{line}");
        }
        return if status.ok { 0 } else { 1 };
    }

    #[cfg(unix)]
    {
        let stop = Arc::new(AtomicBool::new(false));
        match serve_unix_socket(&mut engine, &config.socket_path, stop) {
            Ok(()) => 0,
            Err(e) => {
                log::error!(target: "wayloded-policy", "policy daemon socket failed: {e}");
                1
            }
        }
    }
    #[cfg(not(unix))]
    {
        log::error!(
            target: "wayloded-policy",
            "local policy daemon IPC listener is not yet implemented on this platform"
        );
        1
    }
}

/// Binds the policy daemon Unix domain socket and serves requests until `stop`
/// is set.
#[cfg(unix)]
pub fn serve_unix_socket(
    engine: &mut PolicyEngine,
    socket_path: &Path,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::os::unix::net::UnixListener;

    if !crate::local_socket::peer_identity_is_checkable() {
        return Err("platform cannot verify socket peer credentials".into());
    }
    let limit = crate::local_socket::max_path_bytes();
    if socket_path.as_os_str().len() > limit {
        return Err(format!(
            "policy socket path {} exceeds platform limit {limit}",
            socket_path.display()
        ));
    }
    let dir = socket_path
        .parent()
        .ok_or_else(|| format!("policy socket has no parent dir: {}", socket_path.display()))?;
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("create socket dir {}: {e}", dir.display()))?;
    // Socket dir is 0755 (root-owned in production) so non-admin users can
    // connect to the socket without being able to unlink or replace it.
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod socket dir {}: {e}", dir.display()))?;

    match std::fs::symlink_metadata(socket_path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(format!(
                    "{} exists and is not a socket",
                    socket_path.display()
                ));
            }
            std::fs::remove_file(socket_path)
                .map_err(|e| format!("remove stale socket {}: {e}", socket_path.display()))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("stat {}: {e}", socket_path.display())),
    }

    let listener = crate::procguard::with_inheritance_lock(|| UnixListener::bind(socket_path))
        .map_err(|e| format!("bind {}: {e}", socket_path.display()))?;
    // Socket is 0666 so non-admin local developer hooks can query the daemon;
    // the parent directory is root-owned 0755 so non-admin users cannot delete
    // or replace the socket.
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o666))
        .map_err(|e| format!("chmod socket {}: {e}", socket_path.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking: {e}"))?;

    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

                let peer = match super::ipc::read_peer_identity(&stream) {
                    Ok(id) => id,
                    Err(e) => {
                        let resp = PolicyDaemonResponse::Error {
                            message: format!("peer authentication failed: {e}"),
                        };
                        if let Ok(line) = serde_json::to_string(&resp) {
                            let _ = stream.write_all(format!("{line}\n").as_bytes());
                        }
                        continue;
                    }
                };
                log::debug!(
                    target: "wayloded-policy",
                    "policy request from uid={} pid={:?}",
                    peer.uid,
                    peer.pid
                );

                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                let resp = match reader.read_line(&mut line) {
                    Ok(0) => continue,
                    Ok(n) if n > MAX_IPC_LINE_BYTES => PolicyDaemonResponse::Error {
                        message: "request exceeds maximum IPC line length".into(),
                    },
                    Ok(_) => match serde_json::from_str::<PolicyDaemonRequest>(line.trim()) {
                        Ok(req) => engine.handle_request(req, now_unix_secs()),
                        Err(e) => PolicyDaemonResponse::Error {
                            message: format!("invalid policy daemon request: {e}"),
                        },
                    },
                    Err(e) => PolicyDaemonResponse::Error {
                        message: format!("failed to read policy daemon request: {e}"),
                    },
                };

                if let Ok(out) = serde_json::to_string(&resp) {
                    let _ = stream.write_all(format!("{out}\n").as_bytes());
                    let _ = stream.flush();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                log::warn!(target: "wayloded-policy", "accept error: {e}");
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    let _ = std::fs::remove_file(socket_path);
    Ok(())
}
