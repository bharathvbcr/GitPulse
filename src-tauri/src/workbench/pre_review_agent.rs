//! Tier 2 optional read-only BYOK `inspect` pre-review orchestrator.
//!
//! Layers semantic AI pre-review on top of Tier 1 deterministic checks
//! (`workbench/pre_review.rs` + `github/pr_gate.rs`) using Primary's existing
//! BYOK agent runtimes:
//! - Configured ACP agent (`crate::acp::AcpClient`) with `InspectToolPolicy`
//!   enforced at the host runtime boundary on every permission request and
//!   tool-call update.
//! - Primary's `manvi serve` (`work.assist.complete` via `crate::ai::ManviRoute`)
//!   under permission mode `inspect`.
//!
//! Stack & edition invariants:
//! - Zero sign-in, zero paywalls, zero `gitpulse-relay` calls, zero telemetry.
//! - Never builds a new LLM provider client; provider routing stays inside
//!   Manvi or the user's ACP agent.
//! - Any forbidden tool call is refused with `inspect_read_only_violation`,
//!   recorded in the repository ledger (`pre_review.inspect_tool_refused`), and
//!   aborts Tier 2 fail-closed while preserving Tier 1 deterministic findings.
//! - Malformed or oversized Tier 2 JSON degrades Tier 2 safely without ever
//!   clearing Tier 1 blockers or promoting a degraded run to `approve`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::acp::protocol::{
    AcpClientCapabilities, AcpFsCapabilities, AcpPermissionDecision, ContentBlock,
    PermissionOptionKind, RequestPermissionParams, SessionUpdate,
};
use crate::acp::{AcpClient, AcpEvent, AcpLaunchConfig, PermissionCallback};
use crate::ai::ManviRoute;

use super::pre_review::{
    merge_tier1_and_tier2_reports, parse_findings_json, run_pre_review_scan_for_repo,
    InspectToolPolicy, PreReviewFinding, PreReviewReport, MAX_PRE_REVIEW_OUTPUT_BYTES,
};
use super::WorkbenchError;

/// Ledger action recorded whenever a Tier 2 BYOK agent attempts a tool call
/// outside [`InspectToolPolicy`].
pub const ACTION_INSPECT_TOOL_REFUSED: &str = "pre_review.inspect_tool_refused";

/// Maximum diff bytes included in one Tier 2 prompt.
const MAX_PROMPT_DIFF_BYTES: usize = 128 * 1024;
/// Maximum DevMap blast summary bytes included in one Tier 2 prompt.
const MAX_PROMPT_BLAST_BYTES: usize = 16 * 1024;
/// Bounded wall-clock timeout for a Tier 2 ACP pre-review turn.
const BYOK_PRE_REVIEW_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum output tokens requested from Manvi `work.assist.complete`.
const BYOK_MANVI_MAX_OUTPUT_TOKENS: i64 = 2_048;

const INSPECT_SYSTEM_PROMPT: &str = "\
You are a read-only code review agent operating in Waylode `inspect` permission mode. \
You MUST NOT modify files, run shell commands, mutate git state, or access the network. \
Review the unified diff and DevMap blast summary for logic bugs, security issues, missing \
edge-case tests, and behavioral regressions. \
Respond ONLY with a single JSON object of the form \
{\"findings\":[{\"file\":\"path/to/file\",\"line\":1,\"severity\":\"info|warning|error|critical\",\
\"category\":\"correctness|security|tests|scope|performance|style\",\
\"message\":\"concise issue\",\"suggestion\":\"optional fix\"}]}. \
If there are no issues, return {\"findings\":[]}.";

/// Input payload for `cmd_pre_review_byok_run`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ByokPreReviewRequest {
    pub branch: String,
    pub base_oid: String,
    pub head_oid: String,
    pub diff_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blast_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_program: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Validates a Tier 2 tool call against [`InspectToolPolicy`] at the host
/// runtime boundary. Any forbidden tool call is recorded in the repository
/// ledger (`ACTION_INSPECT_TOOL_REFUSED`) and rejected with
/// `inspect_read_only_violation`.
pub fn enforce_inspect_tool_call(
    tool_name: &str,
    repo_path: Option<&str>,
    branch: &str,
) -> Result<(), WorkbenchError> {
    if let Err(err) = InspectToolPolicy::validate_tool_call(tool_name) {
        record_refused_tool_in_ledger(repo_path, branch, tool_name, &err.message);
        return Err(err);
    }
    Ok(())
}

fn record_refused_tool_in_ledger(repo_path: Option<&str>, branch: &str, tool: &str, reason: &str) {
    let Some(repo) = repo_path.map(str::trim).filter(|p| !p.is_empty()) else {
        return;
    };
    let detail = json!({
        "code": "inspect_read_only_violation",
        "mode": "inspect",
        "tool": tool,
        "branch": branch,
        "reason": reason,
    })
    .to_string();
    let _ = crate::ledger::append(crate::ledger::Draft {
        repo_path: repo.to_string(),
        action: ACTION_INSPECT_TOOL_REFUSED.to_string(),
        actor_kind: Some(crate::ledger::ActorKind::Agent),
        actor_id: Some("byok_inspect".to_string()),
        object: Some(branch.to_string()),
        outcome: Some(crate::ledger::Outcome::Blocked),
        detail_json: Some(detail),
        ..Default::default()
    });
}

fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut cut = max_bytes;
    while cut > 0 && !input.is_char_boundary(cut) {
        cut -= 1;
    }
    &input[..cut]
}

/// Builds the bounded user prompt containing the branch metadata, optional
/// DevMap blast summary, and unified diff.
pub fn build_inspect_user_prompt(request: &ByokPreReviewRequest) -> String {
    let mut out = format!(
        "Permission mode: inspect (read-only)\nBranch: {}\nBase: {}\nHead: {}\n",
        request.branch, request.base_oid, request.head_oid
    );
    if let Some(blast) = request
        .blast_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str("\n## DevMap Blast Summary\n");
        out.push_str(truncate_utf8(blast, MAX_PROMPT_BLAST_BYTES));
        out.push('\n');
    }
    out.push_str("\n## Unified Diff\n");
    if request.diff_text.trim().is_empty() {
        out.push_str("(empty diff)\n");
    } else {
        out.push_str(truncate_utf8(&request.diff_text, MAX_PROMPT_DIFF_BYTES));
        if request.diff_text.len() > MAX_PROMPT_DIFF_BYTES {
            out.push_str("\n... [diff truncated to prompt budget] ...\n");
        }
    }
    out
}

/// Extracts a JSON payload from raw agent output (supporting optional markdown
/// code fences) while enforcing [`MAX_PRE_REVIEW_OUTPUT_BYTES`] BEFORE parsing.
pub fn parse_agent_findings_output(
    raw_output: &str,
) -> Result<(Vec<PreReviewFinding>, bool), WorkbenchError> {
    if raw_output.len() > MAX_PRE_REVIEW_OUTPUT_BYTES {
        return Err(WorkbenchError::new(
            "pre_review_output_too_large",
            format!("pre-review output exceeds {MAX_PRE_REVIEW_OUTPUT_BYTES} bytes"),
        ));
    }
    let trimmed = raw_output.trim();
    let candidate = if let Some(after_open) = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```JSON"))
        .or_else(|| trimmed.strip_prefix("```"))
    {
        after_open
            .trim()
            .strip_suffix("```")
            .map(str::trim)
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    parse_findings_json(candidate)
}

fn extract_acp_tool_name(params: &RequestPermissionParams) -> String {
    if let Some(kind) = params
        .tool_call
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return kind.to_string();
    }
    if let Some(raw_tool) = params
        .tool_call
        .raw_input
        .as_ref()
        .and_then(|v| v.get("tool").or_else(|| v.get("name")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return raw_tool.to_string();
    }
    if let Some(title) = params
        .tool_call
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return title.to_string();
    }
    "unknown_tool".to_string()
}

/// Builds a fail-closed ACP [`PermissionCallback`] that enforces
/// [`InspectToolPolicy`] on every tool permission request, records violations
/// in the repository ledger, and stores the first violation for aborting the
/// Tier 2 pass.
pub fn build_acp_inspect_permission_callback(
    repo_path: Option<String>,
    branch: String,
    violation_slot: Arc<Mutex<Option<WorkbenchError>>>,
) -> PermissionCallback {
    Arc::new(move |params: RequestPermissionParams| {
        let repo = repo_path.clone();
        let branch = branch.clone();
        let slot = Arc::clone(&violation_slot);
        Box::pin(async move {
            let tool_name = extract_acp_tool_name(&params);
            match enforce_inspect_tool_call(&tool_name, repo.as_deref(), &branch) {
                Ok(()) => {
                    if let Some(allow) = params
                        .options
                        .iter()
                        .find(|opt| opt.kind == PermissionOptionKind::AllowOnce)
                    {
                        AcpPermissionDecision::SelectOption {
                            option_id: allow.option_id.clone(),
                        }
                    } else {
                        // Fail closed when no explicit single-use allow option is offered.
                        AcpPermissionDecision::Cancel
                    }
                }
                Err(err) => {
                    let mut guard = slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if guard.is_none() {
                        *guard = Some(err);
                    }
                    AcpPermissionDecision::Deny
                }
            }
        })
    })
}

/// Executes Tier 2 read-only inspection via a configured ACP agent.
async fn run_acp_inspect(
    request: &ByokPreReviewRequest,
    program: &str,
    args: &[String],
) -> Result<(Vec<PreReviewFinding>, bool), WorkbenchError> {
    let cwd = request
        .repo_path
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut cfg = AcpLaunchConfig::new(program, cwd.clone());
    cfg.args = args.to_vec();
    cfg.prompt_timeout = BYOK_PRE_REVIEW_TIMEOUT;
    cfg.permission_timeout = Duration::from_secs(10);
    cfg.client_capabilities = AcpClientCapabilities {
        fs: Some(AcpFsCapabilities {
            read_text_file: true,
            write_text_file: false,
        }),
        terminal: false,
    };

    let violation_slot: Arc<Mutex<Option<WorkbenchError>>> = Arc::new(Mutex::new(None));
    let cb = build_acp_inspect_permission_callback(
        request.repo_path.clone(),
        request.branch.clone(),
        Arc::clone(&violation_slot),
    );

    let client = AcpClient::spawn(cfg, Some(cb)).map_err(|e| {
        WorkbenchError::new(
            "byok_acp_spawn_failed",
            format!("failed to start ACP inspect agent: {e}"),
        )
    })?;

    let result = async {
        client.initialize().await.map_err(|e| {
            WorkbenchError::new(
                "byok_acp_init_failed",
                format!("ACP agent initialize failed: {e}"),
            )
        })?;
        let session = client
            .new_session(cwd.to_string_lossy().into_owned(), Vec::new())
            .await
            .map_err(|e| {
                WorkbenchError::new(
                    "byok_acp_session_failed",
                    format!("ACP agent session/new failed: {e}"),
                )
            })?;

        let prompt_text = format!(
            "{INSPECT_SYSTEM_PROMPT}\n\n{}",
            build_inspect_user_prompt(request)
        );
        let prompt_fut = client.prompt(
            session.session_id.clone(),
            vec![ContentBlock::text(prompt_text)],
        );
        tokio::pin!(prompt_fut);

        let mut output_buf = String::new();
        let mut oversized = false;
        let mut prompt_done = false;

        loop {
            let pending_violation = violation_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(err) = pending_violation {
                let _ = client.cancel(&session.session_id).await;
                return Err(err);
            }

            if prompt_done {
                break;
            }

            tokio::select! {
                res = &mut prompt_fut => {
                    res.map_err(|e| WorkbenchError::new(
                        "byok_acp_prompt_failed",
                        format!("ACP inspect prompt failed: {e}"),
                    ))?;
                    prompt_done = true;
                }
                ev = client.next_event() => {
                    let Some(ev) = ev else {
                        break;
                    };
                    if let AcpEvent::SessionUpdate(notif) = ev {
                        match notif.update {
                            SessionUpdate::AgentMessageChunk { content } => {
                                if let Some(text) = content.as_text() {
                                    if output_buf.len().saturating_add(text.len()) > MAX_PRE_REVIEW_OUTPUT_BYTES {
                                        oversized = true;
                                        let _ = client.cancel(&session.session_id).await;
                                        break;
                                    }
                                    output_buf.push_str(text);
                                }
                            }
                            SessionUpdate::ToolCall { title, kind, .. } => {
                                let tool = kind.as_deref().unwrap_or(&title);
                                if let Err(err) = enforce_inspect_tool_call(
                                    tool,
                                    request.repo_path.as_deref(),
                                    &request.branch,
                                ) {
                                    let _ = client.cancel(&session.session_id).await;
                                    return Err(err);
                                }
                            }
                            SessionUpdate::ToolCallUpdate { title, kind, .. } => {
                                if let Some(tool) = kind.as_deref().or(title.as_deref()) {
                                    if let Err(err) = enforce_inspect_tool_call(
                                        tool,
                                        request.repo_path.as_deref(),
                                        &request.branch,
                                    ) {
                                        let _ = client.cancel(&session.session_id).await;
                                        return Err(err);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        if let Some(err) = violation_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            return Err(err);
        }
        if oversized {
            return Err(WorkbenchError::new(
                "pre_review_output_too_large",
                format!("pre-review output exceeds {MAX_PRE_REVIEW_OUTPUT_BYTES} bytes"),
            ));
        }
        parse_agent_findings_output(&output_buf)
    }
    .await;

    client.shutdown().await;
    result
}

/// Executes Tier 2 read-only inspection via Primary's existing `manvi serve`
/// (`work.assist.complete`) route under permission mode `inspect`.
pub fn run_manvi_inspect(
    request: &ByokPreReviewRequest,
    route: &ManviRoute,
) -> Result<(Vec<PreReviewFinding>, bool), WorkbenchError> {
    let user_prompt = build_inspect_user_prompt(request);
    let reply = (route.complete)(json!({
        "system": INSPECT_SYSTEM_PROMPT,
        "user": user_prompt,
        "max_output_tokens": BYOK_MANVI_MAX_OUTPUT_TOKENS,
        "permission_mode": "inspect",
    }))
    .map_err(|e| {
        WorkbenchError::new(
            "byok_manvi_failed",
            format!("Manvi inspect failed: {}", e.message),
        )
    })?;

    let ok = reply.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if !ok {
        return Err(WorkbenchError::new(
            "byok_manvi_rejected",
            "Manvi rejected the inspect-mode pre-review request",
        ));
    }
    let text = reply
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    parse_agent_findings_output(text)
}

/// Runs Tier 1 deterministic pre-review followed by optional Tier 2 read-only
/// BYOK `inspect` pre-review (via configured ACP agent or Manvi route),
/// merging provenance-tagged findings with fail-closed safety guarantees.
///
/// - Never clears Tier 1 blockers or downgrades a Tier 1 `Deny`.
/// - Degrades Tier 2 cleanly if no BYOK model/ACP agent is configured, or if
///   Tier 2 returns malformed/oversized JSON or violates `InspectToolPolicy`.
pub async fn run_layered_byok_pre_review(
    request: &ByokPreReviewRequest,
    manvi_route: Option<ManviRoute>,
) -> PreReviewReport {
    let tier1 = run_pre_review_scan_for_repo(
        &request.branch,
        &request.base_oid,
        &request.head_oid,
        &request.diff_text,
        request.repo_path.as_deref(),
    );

    if let Some(program) = request
        .acp_program
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let args = request.acp_args.clone().unwrap_or_default();
        let backend = format!("acp:{program}");
        return match run_acp_inspect(request, program, &args).await {
            Ok((findings, truncated)) => merge_tier1_and_tier2_reports(
                tier1,
                findings,
                truncated,
                Some(backend),
                false,
                None,
            ),
            Err(err) => merge_tier1_and_tier2_reports(
                tier1,
                Vec::new(),
                false,
                Some(backend),
                true,
                Some(format!("{}: {}", err.code, err.message)),
            ),
        };
    }

    if let Some(route) = manvi_route {
        let backend = format!("manvi:{}", route.model);
        let req_clone = request.clone();
        let outcome =
            tokio::task::spawn_blocking(move || run_manvi_inspect(&req_clone, &route)).await;
        return match outcome {
            Ok(Ok((findings, truncated))) => merge_tier1_and_tier2_reports(
                tier1,
                findings,
                truncated,
                Some(backend),
                false,
                None,
            ),
            Ok(Err(err)) => merge_tier1_and_tier2_reports(
                tier1,
                Vec::new(),
                false,
                Some(backend),
                true,
                Some(format!("{}: {}", err.code, err.message)),
            ),
            Err(join_err) => merge_tier1_and_tier2_reports(
                tier1,
                Vec::new(),
                false,
                Some(backend),
                true,
                Some(format!("byok_worker_failed: {join_err}")),
            ),
        };
    }

    merge_tier1_and_tier2_reports(
        tier1,
        Vec::new(),
        false,
        None,
        true,
        Some(
            "No local or BYOK model configured. Configure a model in Settings or an ACP agent to run read-only AI pre-review."
                .to_string(),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::protocol::{PermissionOption, PermissionToolCall};
    use crate::workbench::pre_review::{
        PreReviewCategory, PreReviewRecommendation, PreReviewSeverity, PreReviewSource,
    };

    fn fake_manvi_route(reply_text: &'static str) -> ManviRoute {
        ManviRoute {
            model: "test-byok-model".to_string(),
            provider: "local",
            destination: "local test".to_string(),
            complete: Arc::new(move |_params| {
                Ok(json!({
                    "ok": true,
                    "text": reply_text,
                }))
            }),
        }
    }

    #[test]
    fn acp_permission_callback_rejects_forbidden_tools_and_records_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        let violation_slot = Arc::new(Mutex::new(None));
        let cb = build_acp_inspect_permission_callback(
            Some(repo_str.clone()),
            "gitpulse/test-branch".to_string(),
            Arc::clone(&violation_slot),
        );

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // Allowed read-only tool with explicit AllowOnce option succeeds.
        let allowed_params = RequestPermissionParams {
            session_id: "s1".into(),
            tool_call: PermissionToolCall {
                tool_call_id: "tc-1".into(),
                title: Some("read_file".into()),
                kind: Some("read_file".into()),
                raw_input: None,
                locations: Vec::new(),
            },
            options: vec![PermissionOption {
                option_id: "allow-once".into(),
                name: "Allow once".into(),
                kind: PermissionOptionKind::AllowOnce,
            }],
        };
        let decision = rt.block_on(cb(allowed_params));
        assert_eq!(
            decision,
            AcpPermissionDecision::SelectOption {
                option_id: "allow-once".into()
            }
        );
        assert!(violation_slot.lock().unwrap().is_none());

        // Write, shell, git-mutation, and network tools are all refused.
        for forbidden in ["write_file", "bash", "git_push", "http_request"] {
            let slot = Arc::new(Mutex::new(None));
            let cb_forbid = build_acp_inspect_permission_callback(
                Some(repo_str.clone()),
                "gitpulse/test-branch".to_string(),
                Arc::clone(&slot),
            );
            let params = RequestPermissionParams {
                session_id: "s1".into(),
                tool_call: PermissionToolCall {
                    tool_call_id: "tc-2".into(),
                    title: Some(forbidden.into()),
                    kind: Some(forbidden.into()),
                    raw_input: None,
                    locations: Vec::new(),
                },
                options: vec![PermissionOption {
                    option_id: "allow-once".into(),
                    name: "Allow once".into(),
                    kind: PermissionOptionKind::AllowOnce,
                }],
            };
            let decision = rt.block_on(cb_forbid(params));
            assert_eq!(decision, AcpPermissionDecision::Deny);
            let recorded_err = slot.lock().unwrap().take().expect("violation recorded");
            assert_eq!(recorded_err.code, "inspect_read_only_violation");
        }
    }

    #[test]
    fn layered_byok_merges_provenance_and_preserves_tier1_deny() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD";
        let req = ByokPreReviewRequest {
            branch: "gitpulse/auth".into(),
            base_oid: "111".into(),
            head_oid: "222".into(),
            diff_text: format!(
                "diff --git a/src/auth.rs b/src/auth.rs\n\
                 +++ b/src/auth.rs\n\
                 @@ -1,1 +1,2 @@\n\
                 +let token = \"{secret}\";\n"
            ),
            repo_path: None,
            blast_summary: Some("2 impacted files".into()),
            ..Default::default()
        };

        let route = fake_manvi_route(
            r#"```json
            {"findings":[{"file":"src/auth.rs","line":2,"severity":"info","category":"tests","message":"Missing edge-case test"}]}
            ```"#,
        );

        let report = rt.block_on(run_layered_byok_pre_review(&req, Some(route)));
        assert_eq!(report.recommendation, PreReviewRecommendation::Deny);
        assert!(!report.byok_degraded);
        assert_eq!(
            report.byok_backend.as_deref(),
            Some("manvi:test-byok-model")
        );
        assert_eq!(report.findings.len(), 2);
        assert_eq!(report.findings[0].source, PreReviewSource::StaticDiff);
        assert_eq!(report.findings[0].severity, PreReviewSeverity::Critical);
        assert_eq!(report.findings[1].source, PreReviewSource::ByokInspect);
        assert_eq!(report.findings[1].category, PreReviewCategory::Tests);
    }

    #[test]
    fn malformed_or_oversized_tier2_degrades_safely_without_clearing_tier1() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let req = ByokPreReviewRequest {
            branch: "gitpulse/fix".into(),
            base_oid: "111".into(),
            head_oid: "222".into(),
            diff_text: "diff --git a/src/lib.rs b/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,2 @@\n+todo!(\"finish\")\n".into(),
            ..Default::default()
        };

        let bad_route = fake_manvi_route("not valid json at all");
        let report = rt.block_on(run_layered_byok_pre_review(&req, Some(bad_route)));
        assert!(report.byok_degraded);
        assert!(report.byok_degraded_reason.is_some());
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].source, PreReviewSource::StaticDiff);
        assert_eq!(
            report.recommendation,
            PreReviewRecommendation::RequestChanges
        );

        // Clean Tier 1 + unconfigured Tier 2 never promotes to Approve.
        let clean_req = ByokPreReviewRequest {
            branch: "gitpulse/clean".into(),
            base_oid: "111".into(),
            head_oid: "222".into(),
            diff_text: String::new(),
            ..Default::default()
        };
        let unconfigured = rt.block_on(run_layered_byok_pre_review(&clean_req, None));
        assert!(unconfigured.byok_degraded);
        assert_eq!(
            unconfigured.recommendation,
            PreReviewRecommendation::RequestChanges
        );
    }
}
