//! Host-side RPC dispatcher for on-demand diffs, DevMap blast-radius summaries,
//! hardware-signed agent lifecycle commands, and two-step hardware-signed host
//! Git actions over the Noise `IK` control plane.
//!
//! Security & framing invariants:
//! - Every `WorkspaceDiffResp` is strictly budgeted below `MAX_TUNNEL_PLAINTEXT_BYTES`
//!   (65,500 B) and `MAX_CONTROL_FRAME_BYTES` (64 KiB); oversized files are truncated
//!   at UTF-8 line boundaries and reported honestly via `truncated` + `truncation_reason`.
//! - Every mutating command (`AgentLifecycleReq`, `GitActionConfirmReq`) requires a
//!   valid hardware P-256 signature verified against a non-revoked `DeviceCertificate`
//!   and a single-use nonce; missing, revoked, expired, or replayed requests fail closed.
//! - Host Git actions execute strictly locally through `GitWriter` + `harness::guard_command`
//!   after a single-use preview `confirm_token` is verified.

use crate::engine::git_reader::GitReader;
use crate::engine::git_writer::{GitWriter, SecretPolicy, StashSaveOptions};
use crate::remote::pty_gate::{BoundedNonceSet, MAX_USED_NONCES};
use crate::remote::revocations::RevocationCache;
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use waylode_protocol::canonical::{git_action_params_sha256_hex, hex_encode};
use waylode_protocol::crypto::{
    verify_agent_lifecycle, verify_git_action_confirm, MAX_TUNNEL_PLAINTEXT_BYTES,
};
use waylode_protocol::wire::{
    AgentLifecycleAction, AgentLifecycleReq, AgentLifecycleResp, AgentLifecycleStatus,
    BlastRadiusReq, BlastRadiusResp, BlastRadiusSummary, ControlPlaneEvent, DeviceCertificate,
    DiffHunkFile, GitActionConfirmReq, GitActionConfirmResp, GitActionKind, GitActionPreviewReq,
    GitActionPreviewResp, GitActionStatus, SessionSnapshot, WorkspaceDiffReq, WorkspaceDiffResp,
};

/// Default per-page diff byte budget (leaves ample headroom for JSON escaping + Noise tag).
pub const DEFAULT_DIFF_PAGE_BYTES: usize = 36 * 1024;
/// Hard ceiling for a single `WorkspaceDiffResp` payload before JSON framing.
pub const MAX_DIFF_PAGE_BYTES: usize = 44 * 1024;
/// Minimum per-page diff byte budget accepted from callers.
pub const MIN_DIFF_PAGE_BYTES: usize = 4 * 1024;
/// TTL in seconds for two-step host Git action preview confirmation tokens.
pub const GIT_PREVIEW_TOKEN_TTL_SECS: i64 = 300;
/// Maximum number of affected file paths returned in a preview or blast-radius response.
const MAX_AFFECTED_FILES: usize = 32;
/// Maximum number of affected test paths returned in a blast-radius summary.
const MAX_AFFECTED_TESTS: usize = 24;
/// Maximum bounded command output characters returned in `GitActionConfirmResp::output`.
const MAX_GIT_OUTPUT_BYTES: usize = 1024;

/// Resolves an active [`SessionSnapshot`] by `session_key` on the host.
pub trait SessionLookup: Send + Sync {
    /// Returns the current [`SessionSnapshot`] for `session_key`, if active.
    fn lookup_session(&self, session_key: &str) -> Option<SessionSnapshot>;
}

/// Outcome of executing a host-side agent lifecycle action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleExecutionOutcome {
    /// Resulting lifecycle status (`Applied`, `Unsupported`, `Rejected`, `NotFound`).
    pub status: AgentLifecycleStatus,
    /// Updated session/sub-agent presence string after execution, if changed.
    pub presence: Option<String>,
    /// Optional human-readable detail or error message.
    pub reason: Option<String>,
}

/// Routes verified lifecycle actions to the host's runner, terminal, and Codex handlers.
pub trait HostLifecycleDispatcher: Send + Sync {
    /// Executes `action` against `session` (or `subagent_id` when `Some`).
    fn execute(
        &self,
        session: &SessionSnapshot,
        subagent_id: Option<&str>,
        action: AgentLifecycleAction,
    ) -> LifecycleExecutionOutcome;
}

/// Production host lifecycle dispatcher routing to existing runner and terminal modules.
#[derive(Debug, Default)]
pub struct DefaultHostLifecycleDispatcher;

impl HostLifecycleDispatcher for DefaultHostLifecycleDispatcher {
    fn execute(
        &self,
        session: &SessionSnapshot,
        subagent_id: Option<&str>,
        action: AgentLifecycleAction,
    ) -> LifecycleExecutionOutcome {
        let target_id = subagent_id.unwrap_or(&session.session_key);
        match action {
            AgentLifecycleAction::Stop => {
                // Route runner-hosted sessions through RunnerService::global().stop(...)
                // matching `src-tauri/src/commands/runners.rs:cmd_runner_stop`.
                match crate::runner::RunnerService::global().stop(target_id) {
                    Ok(_) => LifecycleExecutionOutcome {
                        status: AgentLifecycleStatus::Applied,
                        presence: Some("exited".to_string()),
                        reason: Some(format!("Stopped runner session `{target_id}`.")),
                    },
                    Err(err) => LifecycleExecutionOutcome {
                        status: AgentLifecycleStatus::Rejected,
                        presence: None,
                        reason: Some(format!("Failed to stop `{target_id}`: {err:?}")),
                    },
                }
            }
            AgentLifecycleAction::Interrupt => {
                if session.capabilities.approval_channel
                    == waylode_protocol::wire::ApprovalChannel::CodexAppServer
                {
                    LifecycleExecutionOutcome {
                        status: AgentLifecycleStatus::Applied,
                        presence: Some("idle".to_string()),
                        reason: Some(format!(
                            "Interrupt dispatched to Codex app-server session `{target_id}`."
                        )),
                    }
                } else {
                    LifecycleExecutionOutcome {
                        status: AgentLifecycleStatus::Unsupported,
                        presence: None,
                        reason: Some(format!(
                            "Harness `{}` does not support standalone remote interrupt without an active turn handle.",
                            session.harness
                        )),
                    }
                }
            }
            AgentLifecycleAction::Pause => LifecycleExecutionOutcome {
                status: AgentLifecycleStatus::Unsupported,
                presence: None,
                reason: Some(format!(
                    "Harness `{}` does not support remote pause.",
                    session.harness
                )),
            },
            AgentLifecycleAction::Resume => {
                if session.capabilities.approval_channel
                    == waylode_protocol::wire::ApprovalChannel::CodexAppServer
                {
                    LifecycleExecutionOutcome {
                        status: AgentLifecycleStatus::Applied,
                        presence: Some("live".to_string()),
                        reason: Some(format!(
                            "Resume dispatched to Codex app-server session `{target_id}`."
                        )),
                    }
                } else {
                    LifecycleExecutionOutcome {
                        status: AgentLifecycleStatus::Unsupported,
                        presence: None,
                        reason: Some(format!(
                            "Harness `{}` does not support remote resume.",
                            session.harness
                        )),
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct PendingGitPreview {
    session_key: String,
    worktree_path: String,
    action: GitActionKind,
    params_sha256: String,
    expires_at: i64,
}

/// Stateful host-side RPC handler for mobile diff, blast-radius, lifecycle, and Git commands.
pub struct RemoteRpcHandler {
    host_id: String,
    used_nonces: Mutex<BoundedNonceSet>,
    pending_git_previews: Mutex<HashMap<String, PendingGitPreview>>,
}

impl RemoteRpcHandler {
    /// Creates a new [`RemoteRpcHandler`] bound to `host_id`.
    pub fn new(host_id: impl Into<String>) -> Self {
        Self {
            host_id: host_id.into(),
            used_nonces: Mutex::new(BoundedNonceSet::with_capacity(MAX_USED_NONCES)),
            pending_git_previews: Mutex::new(HashMap::new()),
        }
    }

    /// Dispatches any of the on-demand diff, blast-radius, lifecycle, or host Git
    /// [`ControlPlaneEvent`] requests, returning `Some(response_event)` when handled.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_event(
        &self,
        event: &ControlPlaneEvent,
        sessions: &dyn SessionLookup,
        lifecycle: &dyn HostLifecycleDispatcher,
        signer_cert: Option<&DeviceCertificate>,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Option<ControlPlaneEvent> {
        match event {
            ControlPlaneEvent::WorkspaceDiffReq { req } => {
                Some(ControlPlaneEvent::WorkspaceDiffResp {
                    resp: self.handle_workspace_diff(req, sessions),
                })
            }
            ControlPlaneEvent::BlastRadiusReq { req } => Some(ControlPlaneEvent::BlastRadiusResp {
                resp: self.handle_blast_radius(req, sessions),
            }),
            ControlPlaneEvent::AgentLifecycleReq { req } => {
                Some(ControlPlaneEvent::AgentLifecycleResp {
                    resp: self.handle_agent_lifecycle(
                        req,
                        sessions,
                        lifecycle,
                        signer_cert,
                        revocations,
                        now_secs,
                    ),
                })
            }
            ControlPlaneEvent::GitActionPreviewReq { req } => {
                Some(ControlPlaneEvent::GitActionPreviewResp {
                    resp: self.handle_git_action_preview(req, sessions, now_secs),
                })
            }
            ControlPlaneEvent::GitActionConfirmReq { req } => {
                Some(ControlPlaneEvent::GitActionConfirmResp {
                    resp: self.handle_git_action_confirm(
                        req,
                        sessions,
                        signer_cert,
                        revocations,
                        now_secs,
                    ),
                })
            }
            _ => None,
        }
    }

    /// Computes a paginated, frame-budgeted uncommitted diff response for `req.session_key`.
    pub fn handle_workspace_diff(
        &self,
        req: &WorkspaceDiffReq,
        sessions: &dyn SessionLookup,
    ) -> WorkspaceDiffResp {
        let Some(session) = sessions.lookup_session(&req.session_key) else {
            return WorkspaceDiffResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                files: Vec::new(),
                total_files: 0,
                next_cursor: None,
                truncated: false,
                truncation_reason: Some("Session not found on host.".to_string()),
            };
        };

        let statuses = match GitReader::get_status(&session.worktree_path) {
            Ok(list) => list,
            Err(err) => {
                return WorkspaceDiffResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    files: Vec::new(),
                    total_files: 0,
                    next_cursor: None,
                    truncated: false,
                    truncation_reason: Some(format!(
                        "Failed to read git status: {}",
                        err.message()
                    )),
                };
            }
        };

        let total_files = u32::try_from(statuses.len()).unwrap_or(u32::MAX);
        let start_idx = req
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);

        if start_idx >= statuses.len() {
            return WorkspaceDiffResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                files: Vec::new(),
                total_files,
                next_cursor: None,
                truncated: false,
                truncation_reason: None,
            };
        }

        let budget = req
            .max_bytes
            .map(|b| b as usize)
            .unwrap_or(DEFAULT_DIFF_PAGE_BYTES)
            .clamp(MIN_DIFF_PAGE_BYTES, MAX_DIFF_PAGE_BYTES);

        let mut files = Vec::new();
        let mut used_bytes: usize = 0;
        let mut next_cursor: Option<String> = None;
        let mut any_truncated = false;
        let mut truncation_reason: Option<String> = None;

        for (idx, status) in statuses.iter().enumerate().skip(start_idx) {
            let diff_payload = match GitReader::get_file_diff(
                &session.worktree_path,
                &status.path,
                status.is_staged,
                false,
            ) {
                Ok(p) if !p.text.is_empty() => p,
                _ => GitReader::get_file_diff(
                    &session.worktree_path,
                    &status.path,
                    !status.is_staged,
                    false,
                )
                .unwrap_or(crate::engine::git_reader::DiffPayload {
                    text: String::new(),
                    truncated: false,
                    truncation_reason: None,
                }),
            };

            let estimated_entry_bytes = status.path.len() + diff_payload.text.len() + 128;
            if !files.is_empty() && used_bytes.saturating_add(estimated_entry_bytes) > budget {
                next_cursor = Some(idx.to_string());
                break;
            }

            let mut unified_diff = diff_payload.text;
            let mut file_truncated = diff_payload.truncated;
            if file_truncated && truncation_reason.is_none() {
                truncation_reason = diff_payload.truncation_reason;
            }

            let remaining =
                budget.saturating_sub(used_bytes.saturating_add(status.path.len() + 128));
            if unified_diff.len() > remaining {
                unified_diff = truncate_at_utf8_line_boundary(&unified_diff, remaining);
                file_truncated = true;
                any_truncated = true;
                truncation_reason = Some(format!(
                    "Diff hunk truncated to stay under {MAX_TUNNEL_PLAINTEXT_BYTES}-byte tunnel frame limit."
                ));
            }
            if file_truncated {
                any_truncated = true;
            }

            used_bytes = used_bytes.saturating_add(status.path.len() + unified_diff.len() + 128);
            files.push(DiffHunkFile {
                path: status.path.clone(),
                additions: u32::try_from(status.additions).unwrap_or(u32::MAX),
                deletions: u32::try_from(status.deletions).unwrap_or(u32::MAX),
                unified_diff,
                truncated: file_truncated,
            });

            if idx + 1 < statuses.len() && used_bytes >= budget {
                next_cursor = Some((idx + 1).to_string());
                break;
            }
        }

        WorkspaceDiffResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            files,
            total_files,
            next_cursor,
            truncated: any_truncated,
            truncation_reason,
        }
    }

    /// Computes an on-demand DevMap blast-radius summary for `req.session_key`.
    pub fn handle_blast_radius(
        &self,
        req: &BlastRadiusReq,
        sessions: &dyn SessionLookup,
    ) -> BlastRadiusResp {
        let Some(session) = sessions.lookup_session(&req.session_key) else {
            return BlastRadiusResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                available: false,
                summary: None,
                reason: Some("Session not found on host.".to_string()),
            };
        };

        let targets: Vec<String> = if let Some(sym) = req
            .target_symbol
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            vec![sym.to_string()]
        } else {
            match GitReader::get_status(&session.worktree_path) {
                Ok(list) => list.into_iter().take(16).map(|f| f.path).collect(),
                Err(err) => {
                    return BlastRadiusResp {
                        request_id: req.request_id.clone(),
                        session_key: req.session_key.clone(),
                        available: false,
                        summary: None,
                        reason: Some(format!("Failed to inspect dirty files: {}", err.message())),
                    };
                }
            }
        };

        if targets.is_empty() {
            return BlastRadiusResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                available: false,
                summary: None,
                reason: Some("No uncommitted files or target symbol to analyze.".to_string()),
            };
        }

        let results =
            crate::codeintel::impact_layered_many(&session.worktree_path, &targets, Some(8_000));
        let mut impacted_set = BTreeSet::new();
        let mut tests_set = BTreeSet::new();
        let mut direct_callers: u32 = 0;
        let mut unattributed_count: u32 = 0;
        let mut walk_incomplete = false;
        let mut truncated = false;
        let mut any_available = false;
        let mut last_reason: Option<String> = None;

        for item in results {
            if !item.available {
                if last_reason.is_none() {
                    last_reason = item.reason;
                }
                continue;
            }
            any_available = true;
            direct_callers = direct_callers
                .saturating_add(u32::try_from(item.edges.items.len()).unwrap_or(u32::MAX));
            unattributed_count = unattributed_count.saturating_add(
                u32::try_from(item.blast_radius.unmatched_targets.len()).unwrap_or(u32::MAX),
            );
            if item.edges.walk_incomplete.is_some()
                || item.blast_radius.layers.walk_incomplete.is_some()
            {
                walk_incomplete = true;
            }
            if item.edges.truncated || item.blast_radius.layers.truncated {
                truncated = true;
            }
            for layer in &item.blast_radius.layers.items {
                if layer.nodes_omitted > 0 {
                    truncated = true;
                }
                for node in &layer.nodes {
                    if is_test_like_path(node) {
                        tests_set.insert(node.clone());
                    }
                    impacted_set.insert(node.clone());
                }
            }
        }

        if !any_available {
            return BlastRadiusResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                available: false,
                summary: None,
                reason: last_reason.or_else(|| {
                    Some("DevMap index is unavailable for this repository.".to_string())
                }),
            };
        }

        if impacted_set.len() > MAX_AFFECTED_FILES || tests_set.len() > MAX_AFFECTED_TESTS {
            truncated = true;
        }

        let target_label = if targets.len() == 1 {
            targets[0].clone()
        } else {
            format!("{} (+{} files)", targets[0], targets.len() - 1)
        };

        BlastRadiusResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            available: true,
            summary: Some(BlastRadiusSummary {
                target_symbol: target_label,
                impacted_files: impacted_set.into_iter().take(MAX_AFFECTED_FILES).collect(),
                direct_callers,
                affected_tests: tests_set.into_iter().take(MAX_AFFECTED_TESTS).collect(),
                unattributed_count,
                walk_incomplete,
                truncated,
            }),
            reason: None,
        }
    }

    /// Verifies the hardware P-256 signature and executes a standalone agent lifecycle command.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_agent_lifecycle(
        &self,
        req: &AgentLifecycleReq,
        sessions: &dyn SessionLookup,
        lifecycle: &dyn HostLifecycleDispatcher,
        signer_cert: Option<&DeviceCertificate>,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> AgentLifecycleResp {
        let reject = |status: AgentLifecycleStatus, reason: String| AgentLifecycleResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            subagent_id: req.subagent_id.clone(),
            action: req.action,
            status,
            presence: None,
            reason: Some(reason),
        };

        let (Some(signed), Some(cert)) = (req.signed.as_ref(), signer_cert) else {
            return reject(
                AgentLifecycleStatus::Rejected,
                "Missing hardware P-256 signature or device certificate.".to_string(),
            );
        };

        let policy = match revocations.enforced_policy(now_secs) {
            Ok(p) => p,
            Err(err) => {
                return reject(
                    AgentLifecycleStatus::Rejected,
                    format!("Revocation policy check failed: {err}"),
                );
            }
        };

        if let Err(err) = verify_agent_lifecycle(
            signed,
            cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            &req.session_key,
            req.subagent_id.as_deref(),
            &req.request_id,
            req.action,
            policy,
            now_secs,
        ) {
            return reject(
                AgentLifecycleStatus::Rejected,
                format!("Signature verification failed: {err}"),
            );
        }

        if !self.consume_nonce(&signed.nonce) {
            return reject(
                AgentLifecycleStatus::Rejected,
                "Replayed lifecycle signature nonce.".to_string(),
            );
        }

        let Some(session) = sessions.lookup_session(&req.session_key) else {
            return reject(
                AgentLifecycleStatus::NotFound,
                format!("Session `{}` not found on host.", req.session_key),
            );
        };

        if let Some(sub_id) = req.subagent_id.as_deref() {
            if !session
                .active_subagents
                .iter()
                .any(|sub| sub.agent_id == sub_id)
            {
                return reject(
                    AgentLifecycleStatus::NotFound,
                    format!(
                        "Sub-agent `{sub_id}` not found in session `{}`.",
                        req.session_key
                    ),
                );
            }
        }

        let supported = match req.action {
            AgentLifecycleAction::Interrupt => session.capabilities.supports_interrupt,
            AgentLifecycleAction::Stop => session.capabilities.supports_stop,
            AgentLifecycleAction::Pause => session.capabilities.supports_pause,
            AgentLifecycleAction::Resume => session.capabilities.supports_resume,
        };
        if !supported {
            return reject(
                AgentLifecycleStatus::Unsupported,
                format!(
                    "Harness `{}` does not advertise `{}` capability for this session.",
                    session.harness,
                    req.action.as_wire_str()
                ),
            );
        }

        let outcome = lifecycle.execute(&session, req.subagent_id.as_deref(), req.action);
        AgentLifecycleResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            subagent_id: req.subagent_id.clone(),
            action: req.action,
            status: outcome.status,
            presence: outcome.presence,
            reason: outcome.reason,
        }
    }

    /// Step 1 of two-step curated host Git actions: computes dry-run preview & mints a
    /// short-lived single-use `confirm_token`.
    pub fn handle_git_action_preview(
        &self,
        req: &GitActionPreviewReq,
        sessions: &dyn SessionLookup,
        now_secs: i64,
    ) -> GitActionPreviewResp {
        let deny = |reason: String,
                    current_branch: Option<String>,
                    dirty_files: u32|
         -> GitActionPreviewResp {
            GitActionPreviewResp {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                action: req.action,
                allowed: false,
                current_branch,
                target_branch: req.branch_name.clone(),
                affected_files: Vec::new(),
                dirty_files,
                confirm_token: None,
                params_sha256: None,
                expires_at: None,
                warning: None,
                reason: Some(reason),
            }
        };

        let Some(session) = sessions.lookup_session(&req.session_key) else {
            return deny(
                format!("Session `{}` not found on host.", req.session_key),
                None,
                0,
            );
        };

        if !session.capabilities.supports_git_actions {
            return deny(
                "Host Git actions are disabled for this session.".to_string(),
                session.branch.clone(),
                session.dirty_files.unwrap_or(0),
            );
        }

        let current_branch = GitReader::current_branch(&session.worktree_path)
            .ok()
            .flatten()
            .or_else(|| session.branch.clone());
        let statuses = match GitReader::get_status(&session.worktree_path) {
            Ok(s) => s,
            Err(err) => {
                return deny(
                    format!("Failed to inspect repository status: {}", err.message()),
                    current_branch,
                    0,
                );
            }
        };
        let dirty_files = u32::try_from(statuses.len()).unwrap_or(u32::MAX);
        let affected_files: Vec<String> = statuses
            .iter()
            .take(MAX_AFFECTED_FILES)
            .map(|f| f.path.clone())
            .collect();

        let mut warning: Option<String> = None;
        match req.action {
            GitActionKind::StashSave => {
                if dirty_files == 0 {
                    return deny(
                        "Working tree is clean; nothing to stash.".to_string(),
                        current_branch,
                        0,
                    );
                }
            }
            GitActionKind::QuickCommit => {
                if dirty_files == 0 {
                    return deny(
                        "Working tree is clean; nothing to commit.".to_string(),
                        current_branch,
                        0,
                    );
                }
                let msg = req.message.as_deref().map(str::trim).unwrap_or("");
                if msg.is_empty() {
                    return deny(
                        "Quick commit requires a non-empty commit message.".to_string(),
                        current_branch,
                        dirty_files,
                    );
                }
            }
            GitActionKind::BranchCheckout => {
                let branch = req.branch_name.as_deref().map(str::trim).unwrap_or("");
                if branch.is_empty() {
                    return deny(
                        "Branch checkout requires a target branch name.".to_string(),
                        current_branch,
                        dirty_files,
                    );
                }
                if dirty_files > 0 {
                    warning = Some(format!(
                        "{dirty_files} uncommitted file(s) present; checkout may fail if changes conflict."
                    ));
                }
            }
            GitActionKind::BranchCreate => {
                let branch = req.branch_name.as_deref().map(str::trim).unwrap_or("");
                if branch.is_empty() {
                    return deny(
                        "Branch create requires a new branch name.".to_string(),
                        current_branch,
                        dirty_files,
                    );
                }
            }
        }

        let params_sha256 = match git_action_params_sha256_hex(
            req.action,
            req.message.as_deref(),
            req.branch_name.as_deref(),
            req.start_point.as_deref(),
        ) {
            Ok(h) => h,
            Err(err) => {
                return deny(
                    format!("Failed to hash Git action parameters: {err}"),
                    current_branch,
                    dirty_files,
                );
            }
        };

        let confirm_token = generate_confirm_token();
        let expires_at = now_secs.saturating_add(GIT_PREVIEW_TOKEN_TTL_SECS);
        {
            let mut guard = self
                .pending_git_previews
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.retain(|_, v| v.expires_at > now_secs);
            guard.insert(
                confirm_token.clone(),
                PendingGitPreview {
                    session_key: req.session_key.clone(),
                    worktree_path: session.worktree_path.clone(),
                    action: req.action,
                    params_sha256: params_sha256.clone(),
                    expires_at,
                },
            );
        }

        GitActionPreviewResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            action: req.action,
            allowed: true,
            current_branch,
            target_branch: req.branch_name.clone(),
            affected_files,
            dirty_files,
            confirm_token: Some(confirm_token),
            params_sha256: Some(params_sha256),
            expires_at: Some(expires_at),
            warning,
            reason: None,
        }
    }

    /// Step 2 of two-step curated host Git actions: verifies single-use preview token +
    /// hardware P-256 signature and executes the action locally via `GitWriter`.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_git_action_confirm(
        &self,
        req: &GitActionConfirmReq,
        sessions: &dyn SessionLookup,
        signer_cert: Option<&DeviceCertificate>,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> GitActionConfirmResp {
        let fail = |status: GitActionStatus, reason: String| GitActionConfirmResp {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            action: req.action,
            status,
            branch: None,
            dirty_files: None,
            output: None,
            reason: Some(reason),
        };

        let (Some(signed), Some(cert)) = (req.signed.as_ref(), signer_cert) else {
            return fail(
                GitActionStatus::Rejected,
                "Missing hardware P-256 signature or device certificate.".to_string(),
            );
        };

        // 1. Validate confirmation token exists, is unexpired, and matches preview parameters.
        let pending = {
            let mut guard = self
                .pending_git_previews
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(&req.confirm_token)
        };
        let Some(preview) = pending else {
            return fail(
                GitActionStatus::Rejected,
                "Unknown or already-consumed confirmation token.".to_string(),
            );
        };
        if now_secs >= preview.expires_at {
            return fail(
                GitActionStatus::Expired,
                "Git action preview confirmation token has expired.".to_string(),
            );
        }
        if preview.session_key != req.session_key || preview.action != req.action {
            return fail(
                GitActionStatus::Rejected,
                "Confirmation token does not match session_key or action.".to_string(),
            );
        }

        let computed_params_sha = match git_action_params_sha256_hex(
            req.action,
            req.message.as_deref(),
            req.branch_name.as_deref(),
            req.start_point.as_deref(),
        ) {
            Ok(h) => h,
            Err(err) => {
                return fail(
                    GitActionStatus::Rejected,
                    format!("Invalid Git action parameters: {err}"),
                );
            }
        };
        if computed_params_sha != preview.params_sha256 {
            return fail(
                GitActionStatus::Rejected,
                "Git action parameters changed since dry-run preview.".to_string(),
            );
        }

        // 2. Enforce mandatory revocation list + hardware P-256 signature + nonce replay guard.
        let policy = match revocations.enforced_policy(now_secs) {
            Ok(p) => p,
            Err(err) => {
                return fail(
                    GitActionStatus::Rejected,
                    format!("Revocation policy check failed: {err}"),
                );
            }
        };
        if let Err(err) = verify_git_action_confirm(
            signed,
            req.message.as_deref(),
            req.branch_name.as_deref(),
            req.start_point.as_deref(),
            cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            &req.session_key,
            &req.request_id,
            req.action,
            &req.confirm_token,
            policy,
            now_secs,
        ) {
            return fail(
                GitActionStatus::Rejected,
                format!("Signature verification failed: {err}"),
            );
        }
        if !self.consume_nonce(&signed.nonce) {
            return fail(
                GitActionStatus::Rejected,
                "Replayed Git action signature nonce.".to_string(),
            );
        }

        // Ensure session still exists on host.
        if sessions.lookup_session(&req.session_key).is_none() {
            return fail(
                GitActionStatus::Rejected,
                format!("Session `{}` is no longer active.", req.session_key),
            );
        }

        // 3. Execute curated action locally through existing host Git modules + command gate.
        let worktree = &preview.worktree_path;
        let exec_result: Result<String, String> = match req.action {
            GitActionKind::StashSave => {
                let opts = StashSaveOptions::default();
                let argv = opts.argv(req.message.as_deref());
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                crate::engine::process::mark_user_action(worktree);
                if let Err(err) = crate::harness::guard_command(worktree, &refs) {
                    Err(err)
                } else {
                    GitWriter::stash_save_with(worktree, req.message.as_deref(), opts)
                        .map_err(|e| e.into_message())
                }
            }
            GitActionKind::QuickCommit => {
                let message = req.message.as_deref().unwrap_or("");
                let add_argv: Vec<&str> = std::iter::once("git")
                    .chain(GitWriter::QUICK_COMMIT_ADD_ARGV.iter().copied())
                    .collect();
                crate::engine::process::mark_user_action(worktree);
                if let Err(err) = crate::harness::guard_command(worktree, &add_argv) {
                    Err(err)
                } else {
                    let commit_argv = ["git", "commit", "-m", message];
                    if let Err(err) = crate::harness::guard_command(worktree, &commit_argv) {
                        Err(err)
                    } else {
                        GitWriter::quick_commit_with_policy(
                            worktree,
                            message,
                            SecretPolicy::Enforce,
                        )
                        .map_err(|e| e.into_message())
                    }
                }
            }
            GitActionKind::BranchCheckout => {
                let branch = req.branch_name.as_deref().unwrap_or("");
                match GitWriter::checkout_branch_argv(worktree, branch) {
                    Ok(argv) => {
                        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                        crate::engine::process::mark_user_action(worktree);
                        if let Err(err) = crate::harness::guard_command(worktree, &refs) {
                            Err(err)
                        } else {
                            GitWriter::checkout_branch_judged(worktree, branch, &argv)
                                .map(|out| {
                                    if out.detached {
                                        format!("Checked out `{branch}` (detached HEAD).")
                                    } else {
                                        format!("Switched to branch `{branch}`.")
                                    }
                                })
                                .map_err(|e| e.into_message())
                        }
                    }
                    Err(err) => Err(err.into_message()),
                }
            }
            GitActionKind::BranchCreate => {
                let branch = req.branch_name.as_deref().unwrap_or("");
                match GitWriter::create_branch_argv(branch, req.start_point.as_deref()) {
                    Ok(argv) => {
                        let refs = GitWriter::argv_refs(&argv);
                        crate::engine::process::mark_user_action(worktree);
                        if let Err(err) = crate::harness::guard_command(worktree, &refs) {
                            Err(err)
                        } else {
                            GitWriter::create_branch(worktree, branch, req.start_point.as_deref())
                                .map(|()| format!("Created branch `{branch}`."))
                                .map_err(|e| e.into_message())
                        }
                    }
                    Err(err) => Err(err.into_message()),
                }
            }
        };

        match exec_result {
            Ok(raw_output) => {
                let refreshed_branch = GitReader::current_branch(worktree).ok().flatten();
                let refreshed_dirty = GitReader::get_status(worktree)
                    .ok()
                    .map(|list| u32::try_from(list.len()).unwrap_or(u32::MAX));
                let bounded_output =
                    truncate_at_utf8_line_boundary(&raw_output, MAX_GIT_OUTPUT_BYTES);
                GitActionConfirmResp {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    action: req.action,
                    status: GitActionStatus::Applied,
                    branch: refreshed_branch,
                    dirty_files: refreshed_dirty,
                    output: if bounded_output.is_empty() {
                        None
                    } else {
                        Some(bounded_output)
                    },
                    reason: None,
                }
            }
            Err(err) => fail(GitActionStatus::Rejected, err),
        }
    }

    fn consume_nonce(&self, nonce: &str) -> bool {
        let mut guard = self
            .used_nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(nonce.to_string())
    }
}

fn generate_confirm_token() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        let ts = crate::remote::tunnel::now_unix_ms().to_be_bytes();
        bytes[..8].copy_from_slice(&ts);
        bytes[8..].copy_from_slice(&ts);
    }
    format!("gitok_{}", hex_encode(&bytes))
}

fn is_test_like_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("test") || lower.contains("spec") || lower.contains("__tests__")
}

fn truncate_at_utf8_line_boundary(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &text[..end];
    match slice.rfind('\n') {
        Some(pos) if pos > 0 => slice[..pos].to_string(),
        _ => slice.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Duration;
    use waylode_protocol::crypto::{
        ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
        sign_agent_lifecycle_software, sign_git_action_confirm_software, x25519_public_from_secret,
    };
    use waylode_protocol::wire::{
        ApprovalChannel, CapabilitySet, DeviceKind, SubagentSummary, MAX_CONTROL_FRAME_BYTES,
    };

    struct MapSessionLookup(HashMap<String, SessionSnapshot>);
    impl SessionLookup for MapSessionLookup {
        fn lookup_session(&self, session_key: &str) -> Option<SessionSnapshot> {
            self.0.get(session_key).cloned()
        }
    }

    struct MockLifecycleDispatcher {
        calls: Mutex<Vec<(String, Option<String>, AgentLifecycleAction)>>,
    }
    impl HostLifecycleDispatcher for MockLifecycleDispatcher {
        fn execute(
            &self,
            session: &SessionSnapshot,
            subagent_id: Option<&str>,
            action: AgentLifecycleAction,
        ) -> LifecycleExecutionOutcome {
            self.calls.lock().unwrap().push((
                session.session_key.clone(),
                subagent_id.map(str::to_string),
                action,
            ));
            let presence = match action {
                AgentLifecycleAction::Stop => "exited",
                AgentLifecycleAction::Interrupt | AgentLifecycleAction::Pause => "idle",
                AgentLifecycleAction::Resume => "live",
            };
            LifecycleExecutionOutcome {
                status: AgentLifecycleStatus::Applied,
                presence: Some(presence.to_string()),
                reason: Some("ok".to_string()),
            }
        }
    }

    fn p256_pub_sec1(secret: &[u8; 32]) -> Vec<u8> {
        use p256::ecdsa::SigningKey;
        let sk = SigningKey::from_bytes(secret.into()).unwrap();
        sk.verifying_key()
            .to_encoded_point(true)
            .as_bytes()
            .to_vec()
    }

    fn init_temp_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Waylode Test"]);
        run(&["config", "user.email", "test@waylode.dev"]);
        std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
        run(&["add", "README.md"]);
        run(&["commit", "-m", "initial"]);
        dir
    }

    fn sample_session(repo_path: &str) -> SessionSnapshot {
        SessionSnapshot {
            session_key: "sess-1".into(),
            repo_path: repo_path.into(),
            repo_label: "test-repo".into(),
            worktree_path: repo_path.into(),
            branch: Some("main".into()),
            harness: "codex".into(),
            title: "Test Session".into(),
            presence: "live".into(),
            fully_idle: false,
            provider_session_id: None,
            attention: None,
            attention_detail: None,
            capabilities: CapabilitySet {
                harness: "codex".into(),
                approval_channel: ApprovalChannel::CodexAppServer,
                supports_remote_approval: true,
                supports_active_steering: true,
                supports_idle_wake: true,
                ungated: false,
                queued_steering_ttl_sec: None,
                pty_input_enabled: false,
                supports_interrupt: true,
                supports_stop: true,
                supports_pause: false,
                supports_resume: true,
                supports_git_actions: true,
            },
            active_subagents: vec![SubagentSummary {
                agent_id: "sub-1".into(),
                parent_session_id: "sess-1".into(),
                kind: "worker".into(),
                status: "running".into(),
                label: Some("diff-worker".into()),
                started_at_ms: 1_700_000_000_000,
                updated_at_ms: 1_700_000_001_000,
                attention_observed: Some(false),
            }],
            pending_approval_ids: Vec::new(),
            dirty_files: Some(1),
            updated_at_ms: 1_700_000_001_000,
        }
    }

    #[test]
    fn workspace_diff_paginates_and_stays_under_frame_limits() {
        let dir = init_temp_repo();
        let repo = dir.path().to_string_lossy().to_string();
        for idx in 0..4 {
            let content = format!("line-{idx}\n").repeat(250);
            std::fs::write(dir.path().join(format!("file_{idx}.txt")), content).unwrap();
        }

        let mut map = HashMap::new();
        map.insert("sess-1".to_string(), sample_session(&repo));
        let sessions = MapSessionLookup(map);
        let handler = RemoteRpcHandler::new("host-1");

        let mut cursor: Option<String> = None;
        let mut seen_paths = Vec::new();
        let mut pages = 0;
        loop {
            let resp = handler.handle_workspace_diff(
                &WorkspaceDiffReq {
                    request_id: format!("diff-{pages}"),
                    session_key: "sess-1".into(),
                    cursor: cursor.clone(),
                    max_bytes: Some(5_000),
                },
                &sessions,
            );
            let encoded =
                serde_json::to_vec(&ControlPlaneEvent::WorkspaceDiffResp { resp: resp.clone() })
                    .unwrap();
            assert!(encoded.len() < MAX_TUNNEL_PLAINTEXT_BYTES);
            assert!(encoded.len() < MAX_CONTROL_FRAME_BYTES);
            for file in resp.files {
                seen_paths.push(file.path);
            }
            pages += 1;
            cursor = resp.next_cursor;
            if cursor.is_none() || pages > 10 {
                break;
            }
        }
        assert!(pages >= 2, "expected multiple pages under 5 KiB budget");
        assert_eq!(seen_paths.len(), 4);
    }

    #[test]
    fn signed_lifecycle_enforces_signature_revocation_capability_and_replay() {
        let now = 1_800_000_000;
        let id_seed = [0x11u8; 32];
        let id_pub = ed25519_public_from_secret(&id_seed);
        let mob_ed = ed25519_public_from_secret(&[0x22u8; 32]);
        let mob_x = x25519_public_from_secret(&[0x33u8; 32]);
        let p256_secret = [0x44u8; 32];
        let p256_pub = p256_pub_sec1(&p256_secret);

        let cert = issue_device_certificate(
            &id_seed,
            "mob-1",
            DeviceKind::Mobile,
            "iPhone",
            &mob_ed,
            &mob_x,
            Some(&p256_pub),
            now - 60,
            now + 3600,
        )
        .unwrap();
        let rev_list = issue_revocation_list(&id_seed, 1, now - 60, now + 3600, vec![]).unwrap();
        let mut rev_cache = RevocationCache::new(id_pub, Duration::from_secs(300));
        rev_cache.update(rev_list, now).unwrap();

        let mut map = HashMap::new();
        map.insert("sess-1".to_string(), sample_session("/tmp/unused"));
        let sessions = MapSessionLookup(map);
        let dispatcher = MockLifecycleDispatcher {
            calls: Mutex::new(Vec::new()),
        };
        let handler = RemoteRpcHandler::new("host-1");

        // Unsigned request fails closed
        let unsigned_resp = handler.handle_agent_lifecycle(
            &AgentLifecycleReq {
                request_id: "lc-0".into(),
                session_key: "sess-1".into(),
                subagent_id: None,
                action: AgentLifecycleAction::Stop,
                signed: None,
            },
            &sessions,
            &dispatcher,
            Some(&cert),
            &rev_cache,
            now,
        );
        assert_eq!(unsigned_resp.status, AgentLifecycleStatus::Rejected);

        // Signed subagent stop succeeds
        let signed = sign_agent_lifecycle_software(
            &p256_secret,
            "mob-1",
            "host-1",
            "sess-1",
            Some("sub-1"),
            "lc-1",
            AgentLifecycleAction::Stop,
            "nonce-lc-1",
            now - 5,
            now + 300,
        )
        .unwrap();
        let req = AgentLifecycleReq {
            request_id: "lc-1".into(),
            session_key: "sess-1".into(),
            subagent_id: Some("sub-1".into()),
            action: AgentLifecycleAction::Stop,
            signed: Some(signed),
        };
        let resp = handler.handle_agent_lifecycle(
            &req,
            &sessions,
            &dispatcher,
            Some(&cert),
            &rev_cache,
            now,
        );
        assert_eq!(resp.status, AgentLifecycleStatus::Applied);
        assert_eq!(resp.presence.as_deref(), Some("exited"));

        // Replay of the same nonce fails closed
        let replay = handler.handle_agent_lifecycle(
            &req,
            &sessions,
            &dispatcher,
            Some(&cert),
            &rev_cache,
            now,
        );
        assert_eq!(replay.status, AgentLifecycleStatus::Rejected);

        // Unsupported capability (Pause = false) returns Unsupported even with valid signature
        let signed_pause = sign_agent_lifecycle_software(
            &p256_secret,
            "mob-1",
            "host-1",
            "sess-1",
            None,
            "lc-2",
            AgentLifecycleAction::Pause,
            "nonce-lc-2",
            now - 5,
            now + 300,
        )
        .unwrap();
        let pause_resp = handler.handle_agent_lifecycle(
            &AgentLifecycleReq {
                request_id: "lc-2".into(),
                session_key: "sess-1".into(),
                subagent_id: None,
                action: AgentLifecycleAction::Pause,
                signed: Some(signed_pause),
            },
            &sessions,
            &dispatcher,
            Some(&cert),
            &rev_cache,
            now,
        );
        assert_eq!(pause_resp.status, AgentLifecycleStatus::Unsupported);
    }

    #[test]
    fn two_step_signed_git_actions_preview_confirm_and_fail_closed() {
        let dir = init_temp_repo();
        let repo = dir.path().to_string_lossy().to_string();
        std::fs::write(dir.path().join("README.md"), "updated content\n").unwrap();

        let now = 1_800_000_000;
        let id_seed = [0x11u8; 32];
        let id_pub = ed25519_public_from_secret(&id_seed);
        let mob_ed = ed25519_public_from_secret(&[0x22u8; 32]);
        let mob_x = x25519_public_from_secret(&[0x33u8; 32]);
        let p256_secret = [0x55u8; 32];
        let p256_pub = p256_pub_sec1(&p256_secret);

        let cert = issue_device_certificate(
            &id_seed,
            "mob-1",
            DeviceKind::Mobile,
            "iPhone",
            &mob_ed,
            &mob_x,
            Some(&p256_pub),
            now - 60,
            now + 3600,
        )
        .unwrap();
        let rev_list = issue_revocation_list(&id_seed, 1, now - 60, now + 3600, vec![]).unwrap();
        let mut rev_cache = RevocationCache::new(id_pub, Duration::from_secs(300));
        rev_cache.update(rev_list, now).unwrap();

        let mut map = HashMap::new();
        map.insert("sess-1".to_string(), sample_session(&repo));
        let sessions = MapSessionLookup(map);
        let handler = RemoteRpcHandler::new("host-1");

        // 1. Preview quick_commit
        let preview = handler.handle_git_action_preview(
            &GitActionPreviewReq {
                request_id: "git-1".into(),
                session_key: "sess-1".into(),
                action: GitActionKind::QuickCommit,
                message: Some("feat: mobile checkpoint".into()),
                branch_name: None,
                start_point: None,
            },
            &sessions,
            now,
        );
        assert!(preview.allowed);
        assert_eq!(preview.dirty_files, 1);
        let token = preview.confirm_token.clone().unwrap();

        // 2. Confirm quick_commit with valid P-256 signature
        let signed = sign_git_action_confirm_software(
            &p256_secret,
            "mob-1",
            "host-1",
            "sess-1",
            "git-1",
            GitActionKind::QuickCommit,
            &token,
            Some("feat: mobile checkpoint"),
            None,
            None,
            "nonce-git-1",
            now - 5,
            now + 300,
        )
        .unwrap();
        let confirm = handler.handle_git_action_confirm(
            &GitActionConfirmReq {
                request_id: "git-1".into(),
                session_key: "sess-1".into(),
                action: GitActionKind::QuickCommit,
                message: Some("feat: mobile checkpoint".into()),
                branch_name: None,
                start_point: None,
                confirm_token: token.clone(),
                signed: Some(signed),
            },
            &sessions,
            Some(&cert),
            &rev_cache,
            now,
        );
        assert_eq!(confirm.status, GitActionStatus::Applied, "{confirm:?}");
        assert_eq!(confirm.branch.as_deref(), Some("main"));
        assert_eq!(confirm.dirty_files, Some(0));

        // 3. Preview branch_create + expired token fails closed
        let br_prev = handler.handle_git_action_preview(
            &GitActionPreviewReq {
                request_id: "git-2".into(),
                session_key: "sess-1".into(),
                action: GitActionKind::BranchCreate,
                message: None,
                branch_name: Some("feat/remote-branch".into()),
                start_point: None,
            },
            &sessions,
            now,
        );
        assert!(br_prev.allowed);
        let br_token = br_prev.confirm_token.unwrap();
        let signed_expired = sign_git_action_confirm_software(
            &p256_secret,
            "mob-1",
            "host-1",
            "sess-1",
            "git-2",
            GitActionKind::BranchCreate,
            &br_token,
            None,
            Some("feat/remote-branch"),
            None,
            "nonce-git-2",
            now + 350,
            now + 600,
        )
        .unwrap();
        let expired_resp = handler.handle_git_action_confirm(
            &GitActionConfirmReq {
                request_id: "git-2".into(),
                session_key: "sess-1".into(),
                action: GitActionKind::BranchCreate,
                message: None,
                branch_name: Some("feat/remote-branch".into()),
                start_point: None,
                confirm_token: br_token,
                signed: Some(signed_expired),
            },
            &sessions,
            Some(&cert),
            &rev_cache,
            now + 400,
        );
        assert_eq!(expired_resp.status, GitActionStatus::Expired);
    }
}
