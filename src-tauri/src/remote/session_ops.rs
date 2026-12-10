//! Host-side read-only snapshot diff summaries, on-demand diff hunk serving,
//! and hardware-signed standalone agent lifecycle controls (`interrupt`, `stop`, `resume`).
//!
//! Security & scope invariants:
//! - Every Git read delegates to [`GitReader::get_status`] / [`GitReader::get_file_diff`]
//!   (the same read-only path as `commands::inspect`). Mutating Git operations are
//!   intentionally absent.
//! - [`WorkspaceSummary`] and [`SessionDiffResp`] enforce strict byte budgets so
//!   frames never exceed `MAX_CONTROL_FRAME_BYTES`.
//! - Every [`AgentLifecycleReq`] MUST pass [`AgentLifecycleIngressGate`] (hardware P-256
//!   verification + `DeviceCertificate` + mandatory `RevocationPolicy::Enforced` +
//!   single-use nonce replay guard) before touching any runner, terminal, or Codex session.

use crate::engine::git_reader::{FileStatus, GitReader};
use crate::ipc_error::CommandError;
use crate::remote::codex_app_server::CodexAppServerClient;
use crate::remote::pty_gate::{BoundedNonceSet, MAX_USED_NONCES};
use crate::remote::revocations::RevocationCache;
use crate::remote::tunnel::now_unix_ms;
use crate::runner::service::RunnerService;
use crate::terminal::{self, KillOrigin, TerminalSessions};
use std::path::{Component, Path};
use std::sync::{Arc, Mutex};
use waylode_protocol::crypto::verify_agent_lifecycle;
use waylode_protocol::wire::{
    AgentLifecycleAction, AgentLifecycleReq, AgentLifecycleResp, AgentLifecycleStatus,
    BlastRadiusSummary, DeviceCertificate, DiffHunkFile, SessionDiffReq, SessionDiffResp,
    SignedAgentLifecycle, WorkspaceFileSummary, WorkspaceSummary, MAX_SESSION_DIFF_RESP_BYTES,
    MAX_WORKSPACE_SUMMARY_BYTES,
};
use waylode_protocol::ProtocolError;

/// Default maximum number of files returned per paginated `SessionDiffReq` when `file_path` is omitted.
const DEFAULT_DIFF_PAGE_LIMIT: usize = 6;

/// Builds a strictly size-bounded [`WorkspaceSummary`] from read-only `GitReader::get_status`.
pub fn build_workspace_summary(
    repo_path: &str,
    blast_radius: Option<BlastRadiusSummary>,
) -> Result<WorkspaceSummary, String> {
    let statuses = GitReader::get_status(repo_path).map_err(CommandError::into_message)?;
    Ok(workspace_summary_from_statuses(&statuses, blast_radius))
}

/// Pure projection from `FileStatus` entries into a budget-enforced [`WorkspaceSummary`].
pub fn workspace_summary_from_statuses(
    statuses: &[FileStatus],
    blast_radius: Option<BlastRadiusSummary>,
) -> WorkspaceSummary {
    let mut staged_files: u32 = 0;
    let mut unstaged_files: u32 = 0;
    let mut untracked_files: u32 = 0;

    let mut ranked: Vec<WorkspaceFileSummary> = statuses
        .iter()
        .map(|st| {
            let is_untracked = st.status_code == "??" || st.status_code == "?";
            if st.is_staged {
                staged_files = staged_files.saturating_add(1);
            } else if is_untracked {
                untracked_files = untracked_files.saturating_add(1);
            } else {
                unstaged_files = unstaged_files.saturating_add(1);
            }
            WorkspaceFileSummary {
                path: st.path.clone(),
                status_code: st.status_code.clone(),
                additions: u32::try_from(st.additions).unwrap_or(u32::MAX),
                deletions: u32::try_from(st.deletions).unwrap_or(u32::MAX),
                staged: st.is_staged,
            }
        })
        .collect();

    ranked.sort_by(|a, b| {
        let churn_a = a.additions.saturating_add(a.deletions);
        let churn_b = b.additions.saturating_add(b.deletions);
        churn_b.cmp(&churn_a).then_with(|| a.path.cmp(&b.path))
    });

    let mut summary = WorkspaceSummary {
        total_dirty_files: u32::try_from(statuses.len()).unwrap_or(u32::MAX),
        staged_files,
        unstaged_files,
        untracked_files,
        top_files: ranked,
        truncated: false,
        blast_radius,
    };
    summary.enforce_budget(MAX_WORKSPACE_SUMMARY_BYTES);
    summary
}

/// Validates a repository-relative path from a remote `SessionDiffReq` (rejects traversal/NUL/absolute).
fn validate_relative_diff_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.contains('\0') {
        return Err("file_path must be non-empty and contain no NUL bytes".to_string());
    }
    let p = Path::new(path);
    if p.is_absolute() {
        return Err("file_path must be repository-relative".to_string());
    }
    for comp in p.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err("file_path must not contain parent traversal components".to_string());
        }
    }
    Ok(())
}

/// Truncates a unified diff string on a UTF-8 boundary and drops any partial trailing line.
fn truncate_diff_text(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = &text[..end];
    let clean = match prefix.rfind('\n') {
        Some(idx) => &prefix[..=idx],
        None => prefix,
    };
    (clean.to_string(), true)
}

/// Serves a read-only [`SessionDiffReq`] using [`GitReader::get_status`] and
/// [`GitReader::get_file_diff`], enforcing the strict byte budget (`<= MAX_SESSION_DIFF_RESP_BYTES`).
pub fn handle_session_diff_req(repo_path: &str, req: &SessionDiffReq) -> SessionDiffResp {
    let budget_bytes = req
        .max_bytes
        .map(|b| b as usize)
        .unwrap_or(MAX_SESSION_DIFF_RESP_BYTES)
        .clamp(1024, MAX_SESSION_DIFF_RESP_BYTES);

    // Reserve headroom for JSON metadata envelope around diff strings.
    let diff_text_budget = budget_bytes.saturating_sub(1024);

    if let Some(file_path) = req.file_path.as_deref() {
        if let Err(err) = validate_relative_diff_path(file_path) {
            return SessionDiffResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                files: Vec::new(),
                total_files: 0,
                page_offset: req.page_offset,
                has_more: false,
                truncated: false,
                truncation_reason: None,
                error: Some(err),
            };
        }

        let statuses = GitReader::get_status(repo_path).unwrap_or_default();
        let meta = statuses.iter().find(|s| s.path == file_path);
        match GitReader::get_file_diff(repo_path, file_path, req.staged, req.ignore_whitespace) {
            Ok(payload) => {
                let (bounded_text, cut_for_frame) =
                    truncate_diff_text(&payload.text, diff_text_budget);
                let truncated = payload.truncated || cut_for_frame;
                let truncation_reason = if cut_for_frame {
                    Some("truncated to remote control-frame byte budget".to_string())
                } else {
                    payload.truncation_reason
                };
                let (additions, deletions) = meta
                    .map(|m| {
                        (
                            u32::try_from(m.additions).unwrap_or(u32::MAX),
                            u32::try_from(m.deletions).unwrap_or(u32::MAX),
                        )
                    })
                    .unwrap_or_else(|| count_diff_lines(&bounded_text));
                SessionDiffResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    files: vec![DiffHunkFile {
                        path: file_path.to_string(),
                        additions,
                        deletions,
                        unified_diff: bounded_text,
                        truncated,
                    }],
                    total_files: u32::try_from(statuses.len().max(1)).unwrap_or(u32::MAX),
                    page_offset: 0,
                    has_more: false,
                    truncated,
                    truncation_reason,
                    error: None,
                }
            }
            Err(err) => SessionDiffResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                files: Vec::new(),
                total_files: u32::try_from(statuses.len()).unwrap_or(u32::MAX),
                page_offset: 0,
                has_more: false,
                truncated: false,
                truncation_reason: None,
                error: Some(err.into_message()),
            },
        }
    } else {
        let statuses = match GitReader::get_status(repo_path) {
            Ok(s) => s,
            Err(err) => {
                return SessionDiffResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    files: Vec::new(),
                    total_files: 0,
                    page_offset: req.page_offset,
                    has_more: false,
                    truncated: false,
                    truncation_reason: None,
                    error: Some(err.into_message()),
                };
            }
        };

        let matching: Vec<&FileStatus> = statuses
            .iter()
            .filter(|s| {
                if req.staged {
                    s.is_staged
                } else {
                    !s.is_staged
                }
            })
            .collect();
        let total_files = u32::try_from(matching.len()).unwrap_or(u32::MAX);
        let offset = req.page_offset as usize;
        if offset >= matching.len() {
            return SessionDiffResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                files: Vec::new(),
                total_files,
                page_offset: req.page_offset,
                has_more: false,
                truncated: false,
                truncation_reason: None,
                error: None,
            };
        }

        let mut files = Vec::new();
        let mut used_bytes = 0usize;
        let mut any_truncated = false;
        let mut truncation_reason: Option<String> = None;
        let mut consumed = 0usize;

        for st in matching.iter().skip(offset).take(DEFAULT_DIFF_PAGE_LIMIT) {
            let remaining = diff_text_budget.saturating_sub(used_bytes);
            if remaining < 256 {
                any_truncated = true;
                truncation_reason
                    .get_or_insert_with(|| "truncated to remote control-frame byte budget".into());
                break;
            }
            if let Ok(payload) =
                GitReader::get_file_diff(repo_path, &st.path, req.staged, req.ignore_whitespace)
            {
                let (bounded_text, cut_for_frame) = truncate_diff_text(&payload.text, remaining);
                let file_truncated = payload.truncated || cut_for_frame;
                if file_truncated {
                    any_truncated = true;
                    if cut_for_frame {
                        truncation_reason =
                            Some("truncated to remote control-frame byte budget".into());
                    } else if truncation_reason.is_none() {
                        truncation_reason = payload.truncation_reason;
                    }
                }
                used_bytes = used_bytes.saturating_add(bounded_text.len() + st.path.len() + 64);
                files.push(DiffHunkFile {
                    path: st.path.clone(),
                    additions: u32::try_from(st.additions).unwrap_or(u32::MAX),
                    deletions: u32::try_from(st.deletions).unwrap_or(u32::MAX),
                    unified_diff: bounded_text,
                    truncated: file_truncated,
                });
                consumed += 1;
            }
        }

        let has_more = offset.saturating_add(consumed) < matching.len();
        SessionDiffResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            files,
            total_files,
            page_offset: req.page_offset,
            has_more,
            truncated: any_truncated,
            truncation_reason,
            error: None,
        }
    }
}

fn count_diff_lines(unified_diff: &str) -> (u32, u32) {
    let mut additions: u32 = 0;
    let mut deletions: u32 = 0;
    for line in unified_diff.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            additions = additions.saturating_add(1);
        } else if line.starts_with('-') && !line.starts_with("---") {
            deletions = deletions.saturating_add(1);
        }
    }
    (additions, deletions)
}

/// Host-side hardware P-256 verifier & replay guard for standalone [`AgentLifecycleReq`] commands.
pub struct AgentLifecycleIngressGate {
    host_id: String,
    used_nonces: Mutex<BoundedNonceSet>,
}

impl AgentLifecycleIngressGate {
    /// Creates a new lifecycle ingress gate bound to `host_id`.
    pub fn new(host_id: impl Into<String>) -> Self {
        Self {
            host_id: host_id.into(),
            used_nonces: Mutex::new(BoundedNonceSet::with_capacity(MAX_USED_NONCES)),
        }
    }

    /// Strictly verifies a remote [`AgentLifecycleReq`] via `waylode-protocol`
    /// with a mandatory non-stale [`RevocationCache`] and single-use nonce replay guard.
    pub fn verify_strict(
        &self,
        req: &AgentLifecycleReq,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<AgentLifecycleAction, ProtocolError> {
        let policy = revocations.enforced_policy(now_secs)?;
        let action = verify_agent_lifecycle(
            &req.signed,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            &req.session_key,
            &req.request_id,
            req.action,
            policy,
            now_secs,
        )?;

        let mut nonces = self
            .used_nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !nonces.insert(req.signed.nonce.clone()) {
            return Err(ProtocolError::ReplayDetected {
                got: 0,
                high_water: 0,
            });
        }
        Ok(action)
    }
}

/// Concrete host runtime target backing a remote session for standalone lifecycle control.
pub enum SessionLifecycleTarget {
    /// Codex Tier 1 `codex app-server` thread/turn handle (`codex_app_server.rs`).
    CodexAppServer {
        server: Arc<CodexAppServerClient>,
        thread_id: String,
        active_turn_id: Option<String>,
    },
    /// Host runner session managed by [`RunnerService`] (`commands/runners.rs:L272`).
    Runner { runner_session_id: String },
    /// Local PTY terminal session managed by [`TerminalSessions`].
    Terminal {
        terminals: TerminalSessions,
        terminal_session_id: String,
        supports_idle_wake: bool,
    },
}

/// Verifies a hardware-signed [`AgentLifecycleReq`] and dispatches it to the host
/// runner, terminal, or Codex app-server handler.
pub async fn handle_agent_lifecycle_req(
    gate: &AgentLifecycleIngressGate,
    req: &AgentLifecycleReq,
    device_cert: Option<&DeviceCertificate>,
    revocations: &RevocationCache,
    target: Option<SessionLifecycleTarget>,
    now_secs: i64,
) -> AgentLifecycleResp {
    let Some(cert) = device_cert else {
        return AgentLifecycleResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            action: req.action,
            status: AgentLifecycleStatus::Rejected,
            presence: None,
            fully_idle: None,
            reason: Some("missing signer device certificate".to_string()),
            updated_at_ms: now_unix_ms(),
        };
    };

    if let Err(err) = gate.verify_strict(req, cert, revocations, now_secs) {
        return AgentLifecycleResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            action: req.action,
            status: AgentLifecycleStatus::Rejected,
            presence: None,
            fully_idle: None,
            reason: Some(err.to_string()),
            updated_at_ms: now_unix_ms(),
        };
    }

    let Some(target) = target else {
        return AgentLifecycleResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            action: req.action,
            status: AgentLifecycleStatus::NotFound,
            presence: None,
            fully_idle: None,
            reason: Some(format!(
                "session '{}' is not active on host",
                req.session_key
            )),
            updated_at_ms: now_unix_ms(),
        };
    };

    match (target, req.action) {
        (
            SessionLifecycleTarget::CodexAppServer {
                server,
                thread_id,
                active_turn_id,
            },
            AgentLifecycleAction::Interrupt | AgentLifecycleAction::Stop,
        ) => {
            let Some(turn_id) = active_turn_id else {
                return AgentLifecycleResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    action: req.action,
                    status: AgentLifecycleStatus::Applied,
                    presence: Some("idle".to_string()),
                    fully_idle: Some(true),
                    reason: Some("Codex thread has no active turn to interrupt".to_string()),
                    updated_at_ms: now_unix_ms(),
                };
            };
            match server.turn_interrupt(&thread_id, &turn_id).await {
                Ok(_) => AgentLifecycleResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    action: req.action,
                    status: AgentLifecycleStatus::Applied,
                    presence: Some("idle".to_string()),
                    fully_idle: Some(true),
                    reason: Some(format!("Interrupted Codex turn {turn_id}")),
                    updated_at_ms: now_unix_ms(),
                },
                Err(err) => AgentLifecycleResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    action: req.action,
                    status: AgentLifecycleStatus::Rejected,
                    presence: None,
                    fully_idle: None,
                    reason: Some(err.to_string()),
                    updated_at_ms: now_unix_ms(),
                },
            }
        }
        (
            SessionLifecycleTarget::CodexAppServer {
                server, thread_id, ..
            },
            AgentLifecycleAction::Resume,
        ) => match server.thread_resume(&thread_id).await {
            Ok(resumed_id) => AgentLifecycleResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                status: AgentLifecycleStatus::Applied,
                presence: Some("running".to_string()),
                fully_idle: Some(false),
                reason: Some(format!("Resumed Codex thread {resumed_id}")),
                updated_at_ms: now_unix_ms(),
            },
            Err(err) => AgentLifecycleResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                status: AgentLifecycleStatus::Rejected,
                presence: None,
                fully_idle: None,
                reason: Some(err.to_string()),
                updated_at_ms: now_unix_ms(),
            },
        },
        (
            SessionLifecycleTarget::Runner { runner_session_id },
            AgentLifecycleAction::Stop | AgentLifecycleAction::Interrupt,
        ) => match RunnerService::global().stop(&runner_session_id) {
            Ok(_) => AgentLifecycleResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                status: AgentLifecycleStatus::Applied,
                presence: Some("exited".to_string()),
                fully_idle: Some(true),
                reason: Some(format!("Stopped runner session {runner_session_id}")),
                updated_at_ms: now_unix_ms(),
            },
            Err(err) => AgentLifecycleResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                status: AgentLifecycleStatus::Rejected,
                presence: None,
                fully_idle: None,
                reason: Some(CommandError::from(err).into_message()),
                updated_at_ms: now_unix_ms(),
            },
        },
        (SessionLifecycleTarget::Runner { .. }, AgentLifecycleAction::Resume) => {
            AgentLifecycleResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                status: AgentLifecycleStatus::Unsupported,
                presence: None,
                fully_idle: None,
                reason: Some(
                    "Runner sessions cannot be resumed remotely after stop; relaunch on desktop."
                        .to_string(),
                ),
                updated_at_ms: now_unix_ms(),
            }
        }
        (
            SessionLifecycleTarget::Terminal {
                terminals,
                terminal_session_id,
                ..
            },
            AgentLifecycleAction::Interrupt,
        ) => match terminal::write_to_session(&terminals, &terminal_session_id, "\x03") {
            Ok(()) => AgentLifecycleResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                status: AgentLifecycleStatus::Applied,
                presence: Some("idle".to_string()),
                fully_idle: Some(true),
                reason: Some(format!(
                    "Sent interrupt (Ctrl-C) to terminal session {terminal_session_id}"
                )),
                updated_at_ms: now_unix_ms(),
            },
            Err(err) => AgentLifecycleResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                status: AgentLifecycleStatus::Rejected,
                presence: None,
                fully_idle: None,
                reason: Some(err),
                updated_at_ms: now_unix_ms(),
            },
        },
        (
            SessionLifecycleTarget::Terminal {
                terminals,
                terminal_session_id,
                ..
            },
            AgentLifecycleAction::Stop,
        ) => match terminal::kill_session(
            &terminals,
            &terminal_session_id,
            KillOrigin::SessionsListStop,
        ) {
            Ok(_) => AgentLifecycleResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                status: AgentLifecycleStatus::Applied,
                presence: Some("exited".to_string()),
                fully_idle: Some(true),
                reason: Some(format!("Stopped terminal session {terminal_session_id}")),
                updated_at_ms: now_unix_ms(),
            },
            Err(err) => AgentLifecycleResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                status: AgentLifecycleStatus::Rejected,
                presence: None,
                fully_idle: None,
                reason: Some(err),
                updated_at_ms: now_unix_ms(),
            },
        },
        (
            SessionLifecycleTarget::Terminal {
                terminals,
                terminal_session_id,
                supports_idle_wake,
            },
            AgentLifecycleAction::Resume,
        ) => {
            if !supports_idle_wake {
                return AgentLifecycleResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    action: req.action,
                    status: AgentLifecycleStatus::Unsupported,
                    presence: None,
                    fully_idle: None,
                    reason: Some(
                        "Session harness does not support remote idle wake / resume.".to_string(),
                    ),
                    updated_at_ms: now_unix_ms(),
                };
            }
            match terminal::write_to_session(
                &terminals,
                &terminal_session_id,
                terminal::PEER_WAKE_PROMPT,
            ) {
                Ok(()) => AgentLifecycleResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    action: req.action,
                    status: AgentLifecycleStatus::Applied,
                    presence: Some("running".to_string()),
                    fully_idle: Some(false),
                    reason: Some(format!("Woke idle terminal session {terminal_session_id}")),
                    updated_at_ms: now_unix_ms(),
                },
                Err(err) => AgentLifecycleResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    action: req.action,
                    status: AgentLifecycleStatus::Rejected,
                    presence: None,
                    fully_idle: None,
                    reason: Some(err),
                    updated_at_ms: now_unix_ms(),
                },
            }
        }
    }
}
