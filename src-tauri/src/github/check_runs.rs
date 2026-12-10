//! GitHub Check Runs API client, installation token scoping, and collision
//! report formatter.
//!
//! Extends GitHub integration beyond CLI-driven `pr_action_argv` with native
//! Check Runs creation, updates, inline line annotations (automatically
//! chunked to GitHub's 50-annotation-per-request limit), strictly scoped
//! GitHub App installation token requests (`contents: read`,
//! `pull_requests: read`, `checks: write`), and `429`/`403` rate-limit
//! backoff.

use crate::engine::object_quarantine::MergeCandidate;
use crate::github::presence_join::{LiveAgentOverlap, LiveAgentOverlapKind, PresenceJoinReport};
use crate::insights::ref_collision::RefCollisionReport;
use crate::insights::EntityCollisionKind;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use url::Url;
use zeroize::Zeroizing;

/// GitHub Check Runs API hard limit on annotations per create/update call.
pub const MAX_ANNOTATIONS_PER_REQUEST: usize = 50;

/// Default Check Run name published on pull requests.
pub const DEFAULT_CHECK_RUN_NAME: &str = "Waylode Collision Radar";

/// Default maximum retry attempts when GitHub returns 429 or secondary rate limit.
const DEFAULT_MAX_RETRIES: usize = 3;

/// Base backoff duration for exponential rate-limit retries.
const DEFAULT_BASE_BACKOFF: Duration = Duration::from_millis(500);

/// Maximum single backoff sleep duration.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Strictly scoped GitHub App installation token permissions.
///
/// The webhook service must never request broader permissions than
/// `contents: read`, `pull_requests: read`, and `checks: write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallationTokenPermissions {
    pub contents: String,
    pub pull_requests: String,
    pub checks: String,
}

impl InstallationTokenPermissions {
    /// Returns the exact least-privilege permissions required by the webhook service.
    pub fn scoped_collision_checker() -> Self {
        Self {
            contents: "read".into(),
            pull_requests: "read".into(),
            checks: "write".into(),
        }
    }

    /// Validates that no permission exceeds the allowed least-privilege scope.
    pub fn validate(&self) -> Result<(), String> {
        if self.contents != "read" || self.pull_requests != "read" || self.checks != "write" {
            return Err(format!(
                "installation token permissions exceed least-privilege scope: contents={}, pull_requests={}, checks={}",
                self.contents, self.pull_requests, self.checks
            ));
        }
        Ok(())
    }
}

/// Request body for `POST /app/installations/{installation_id}/access_tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedInstallationTokenRequest {
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub repositories: Vec<String>,
    pub permissions: InstallationTokenPermissions,
}

impl ScopedInstallationTokenRequest {
    pub fn for_repo(repo_name: Option<String>) -> Self {
        Self {
            repositories: repo_name.into_iter().collect(),
            permissions: InstallationTokenPermissions::scoped_collision_checker(),
        }
    }
}

/// Lifecycle status of a GitHub Check Run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunStatus {
    Queued,
    InProgress,
    Completed,
}

/// Final conclusion of a completed GitHub Check Run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunConclusion {
    Success,
    Failure,
    Neutral,
    ActionRequired,
    Cancelled,
    TimedOut,
    Skipped,
}

/// Severity level of an inline Check Run annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckAnnotationLevel {
    Notice,
    Warning,
    Failure,
}

/// One inline file/line annotation attached to a GitHub Check Run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRunAnnotation {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub annotation_level: CheckAnnotationLevel,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_details: Option<String>,
}

/// Rich output block rendered in the GitHub Checks tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRunOutput {
    pub title: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<CheckRunAnnotation>,
}

/// Payload for `POST /repos/{owner}/{repo}/check-runs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateCheckRunRequest {
    pub name: String,
    pub head_sha: String,
    pub status: CheckRunStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<CheckRunConclusion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<CheckRunOutput>,
}

/// Payload for `PATCH /repos/{owner}/{repo}/check-runs/{check_run_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckRunRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<CheckRunStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<CheckRunConclusion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<CheckRunOutput>,
}

/// Response returned by GitHub after creating or updating a Check Run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRunResponse {
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub head_sha: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
}

/// High-level GitHub Check Run action (extends GitHub integration types beyond
/// `PrAction` / `pr_action_argv`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckRunAction {
    Create(CreateCheckRunRequest),
    Update {
        check_run_id: u64,
        request: UpdateCheckRunRequest,
    },
}

/// Trait for publishing Check Runs (backed by [`GitHubCheckRunsClient`] in
/// production or an in-memory / local HTTP mock in tests).
pub trait CheckRunPublisher: Send + Sync {
    fn create_check_run<'a>(
        &'a self,
        owner: &'a str,
        repo: &'a str,
        installation_token: &'a str,
        req: &'a CreateCheckRunRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CheckRunResponse, CommandError>> + Send + 'a>>;

    fn update_check_run<'a>(
        &'a self,
        owner: &'a str,
        repo: &'a str,
        installation_token: &'a str,
        check_run_id: u64,
        req: &'a UpdateCheckRunRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CheckRunResponse, CommandError>> + Send + 'a>>;
}

/// HTTP client for GitHub REST Check Runs API with rate-limit backoff and
/// automatic 50-annotation batching.
pub struct GitHubCheckRunsClient {
    api_base: Url,
    client: reqwest::Client,
    max_retries: usize,
    base_backoff: Duration,
}

impl GitHubCheckRunsClient {
    pub fn new(api_base: Url, allow_insecure_loopback: bool) -> Result<Self, CommandError> {
        let is_https = api_base.scheme() == "https";
        let is_loopback = matches!(api_base.host_str(), Some("127.0.0.1" | "localhost" | "::1"));
        if !is_https && !(allow_insecure_loopback && is_loopback) {
            return Err("GitHub API base URL must use https://".into());
        }
        let tls = crate::remote::tunnel::relay_tls_client_config()
            .map_err(|e| CommandError::from(format!("TLS init failed: {e}")))?;
        let mut builder = reqwest::Client::builder()
            .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("Waylode-GitHubApp/", env!("CARGO_PKG_VERSION")));
        if !allow_insecure_loopback {
            builder = builder.https_only(true);
        }
        let client = builder
            .build()
            .map_err(|e| CommandError::from(format!("Failed to build GitHub API client: {e}")))?;
        Ok(Self {
            api_base,
            client,
            max_retries: DEFAULT_MAX_RETRIES,
            base_backoff: DEFAULT_BASE_BACKOFF,
        })
    }

    pub fn with_retry_policy(mut self, max_retries: usize, base_backoff: Duration) -> Self {
        self.max_retries = max_retries;
        self.base_backoff = base_backoff;
        self
    }

    /// Requests a strictly least-privilege installation access token
    /// (`contents: read`, `pull_requests: read`, `checks: write`).
    pub async fn create_scoped_installation_token(
        &self,
        app_jwt: &str,
        installation_id: u64,
        repo_name: Option<String>,
    ) -> Result<Zeroizing<String>, CommandError> {
        let req_body = ScopedInstallationTokenRequest::for_repo(repo_name);
        req_body
            .permissions
            .validate()
            .map_err(CommandError::from)?;
        let path = format!("/app/installations/{installation_id}/access_tokens");
        let val = self
            .send_json_with_backoff(
                reqwest::Method::POST,
                &path,
                app_jwt,
                &serde_json::to_value(&req_body)
                    .map_err(|e| CommandError::from(format!("serialize token request: {e}")))?,
            )
            .await?;
        let token = val
            .get("token")
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty())
            .ok_or_else(|| CommandError::from("GitHub token response missing 'token'"))?;
        Ok(Zeroizing::new(token.to_string()))
    }

    async fn send_json_with_backoff(
        &self,
        method: reqwest::Method,
        path: &str,
        bearer_token: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, CommandError> {
        let mut url = self.api_base.clone();
        let base_path = self.api_base.path().trim_end_matches('/');
        url.set_path(&format!("{base_path}{path}"));
        let payload = serde_json::to_vec(body)
            .map_err(|e| CommandError::from(format!("JSON serialize failed: {e}")))?;

        let mut attempt = 0usize;
        loop {
            let resp = self
                .client
                .request(method.clone(), url.clone())
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header("Authorization", format!("Bearer {bearer_token}"))
                .header("Content-Type", "application/json")
                .body(payload.clone())
                .send()
                .await
                .map_err(|e| CommandError::from(format!("GitHub API request failed: {e}")))?;

            let status = resp.status().as_u16();
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            let remaining_zero = resp
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim() == "0");

            let bytes = resp
                .bytes()
                .await
                .map_err(|e| CommandError::from(format!("GitHub API body read failed: {e}")))?;

            let is_rate_limited =
                status == 429 || (status == 403 && (remaining_zero || retry_after.is_some()));
            if is_rate_limited && attempt < self.max_retries {
                let exp = self.base_backoff.saturating_mul(1u32 << attempt.min(5));
                let wait = retry_after.unwrap_or(exp).min(MAX_BACKOFF);
                tokio::time::sleep(wait).await;
                attempt += 1;
                continue;
            }

            if !(200..300).contains(&status) {
                let snippet = String::from_utf8_lossy(&bytes);
                let trimmed: String = snippet.chars().take(300).collect();
                return Err(format!(
                    "GitHub API {method} {path} returned HTTP {status}: {trimmed}"
                )
                .into());
            }

            return serde_json::from_slice(&bytes)
                .map_err(|e| CommandError::from(format!("Invalid GitHub API JSON response: {e}")));
        }
    }
}

impl CheckRunPublisher for GitHubCheckRunsClient {
    fn create_check_run<'a>(
        &'a self,
        owner: &'a str,
        repo: &'a str,
        installation_token: &'a str,
        req: &'a CreateCheckRunRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CheckRunResponse, CommandError>> + Send + 'a>> {
        Box::pin(async move {
            let path = format!("/repos/{owner}/{repo}/check-runs");
            let mut first_req = req.clone();
            let mut extra_annotations: Vec<CheckRunAnnotation> = Vec::new();
            if let Some(ref mut out) = first_req.output {
                if out.annotations.len() > MAX_ANNOTATIONS_PER_REQUEST {
                    extra_annotations = out.annotations.split_off(MAX_ANNOTATIONS_PER_REQUEST);
                }
            }
            let val = self
                .send_json_with_backoff(
                    reqwest::Method::POST,
                    &path,
                    installation_token,
                    &serde_json::to_value(&first_req)
                        .map_err(|e| CommandError::from(format!("serialize check run: {e}")))?,
                )
                .await?;
            let mut created: CheckRunResponse = serde_json::from_value(val)
                .map_err(|e| CommandError::from(format!("parse check run response: {e}")))?;

            // Batch remaining annotations in chunks of 50 via PATCH.
            if !extra_annotations.is_empty() {
                if let Some(ref base_out) = first_req.output {
                    for chunk in extra_annotations.chunks(MAX_ANNOTATIONS_PER_REQUEST) {
                        let patch = UpdateCheckRunRequest {
                            status: None,
                            conclusion: None,
                            output: Some(CheckRunOutput {
                                title: base_out.title.clone(),
                                summary: base_out.summary.clone(),
                                text: base_out.text.clone(),
                                annotations: chunk.to_vec(),
                            }),
                        };
                        created = self
                            .update_check_run(owner, repo, installation_token, created.id, &patch)
                            .await?;
                    }
                }
            }
            Ok(created)
        })
    }

    fn update_check_run<'a>(
        &'a self,
        owner: &'a str,
        repo: &'a str,
        installation_token: &'a str,
        check_run_id: u64,
        req: &'a UpdateCheckRunRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CheckRunResponse, CommandError>> + Send + 'a>> {
        Box::pin(async move {
            let path = format!("/repos/{owner}/{repo}/check-runs/{check_run_id}");
            let mut first_req = req.clone();
            let mut extra_annotations: Vec<CheckRunAnnotation> = Vec::new();
            if let Some(ref mut out) = first_req.output {
                if out.annotations.len() > MAX_ANNOTATIONS_PER_REQUEST {
                    extra_annotations = out.annotations.split_off(MAX_ANNOTATIONS_PER_REQUEST);
                }
            }
            let val = self
                .send_json_with_backoff(
                    reqwest::Method::PATCH,
                    &path,
                    installation_token,
                    &serde_json::to_value(&first_req)
                        .map_err(|e| CommandError::from(format!("serialize check update: {e}")))?,
                )
                .await?;
            let mut updated: CheckRunResponse = serde_json::from_value(val)
                .map_err(|e| CommandError::from(format!("parse check update response: {e}")))?;

            if !extra_annotations.is_empty() {
                if let Some(ref base_out) = first_req.output {
                    for chunk in extra_annotations.chunks(MAX_ANNOTATIONS_PER_REQUEST) {
                        let patch = UpdateCheckRunRequest {
                            status: None,
                            conclusion: None,
                            output: Some(CheckRunOutput {
                                title: base_out.title.clone(),
                                summary: base_out.summary.clone(),
                                text: base_out.text.clone(),
                                annotations: chunk.to_vec(),
                            }),
                        };
                        let patch_val = self
                            .send_json_with_backoff(
                                reqwest::Method::PATCH,
                                &path,
                                installation_token,
                                &serde_json::to_value(&patch).map_err(|e| {
                                    CommandError::from(format!("serialize annotation batch: {e}"))
                                })?,
                            )
                            .await?;
                        updated = serde_json::from_value(patch_val).map_err(|e| {
                            CommandError::from(format!("parse annotation batch response: {e}"))
                        })?;
                    }
                }
            }
            Ok(updated)
        })
    }
}

/// Converts ref-based PR-to-PR collision findings and PR-to-live-agent relay
/// presence overlaps into a GitHub Check Run conclusion and rich output with
/// inline file/line annotations.
///
/// Conclusion rules (for native GitHub branch protection):
/// - `Failure` when any confirmed PR-to-PR `SharedSymbol`, `ContendedLine`,
///   committed `MergeCandidate::Conflict`, or live-agent `SharedSymbol` exists.
/// - `Neutral` when no blocking collision exists, but analysis degraded to
///   file-level warnings (symbol extraction unavailable, relay presence
///   unavailable, or live-agent file-level fallback).
/// - `Success` when all open PRs and active live agents are collision-free.
pub fn build_collision_check_run(
    check_name: &str,
    head_sha: &str,
    external_id: Option<String>,
    ref_report: &RefCollisionReport,
    presence: &PresenceJoinReport,
) -> CreateCheckRunRequest {
    let mut annotations: Vec<CheckRunAnnotation> = Vec::new();
    let mut summary_lines: Vec<String> = Vec::new();
    let mut detail_lines: Vec<String> = Vec::new();

    let mut blocking_count = 0usize;
    let mut warning_count = 0usize;

    if !ref_report.ok {
        warning_count += 1;
        summary_lines.push(format!(
            "- **Analysis degraded**: {}",
            ref_report
                .error
                .as_deref()
                .unwrap_or("ref collision analysis could not complete")
        ));
    }

    for peer in &ref_report.peer_collisions {
        if let MergeCandidate::Conflict {
            ref paths,
            paths_total,
        } = peer.merge_verdict
        {
            blocking_count += 1;
            detail_lines.push(format!(
                "### Merge conflict with {} ({} conflicted path(s))",
                peer.peer_label, paths_total
            ));
            for p in paths {
                detail_lines.push(format!("- `{p}`"));
                if !peer.path_collisions.iter().any(|c| &c.path == p) {
                    let (start, end) = ref_report
                        .target_touched
                        .annotation_lines_by_path
                        .get(p)
                        .copied()
                        .unwrap_or((1, 1));
                    annotations.push(CheckRunAnnotation {
                        path: p.clone(),
                        start_line: start.max(1),
                        end_line: end.max(start.max(1)),
                        annotation_level: CheckAnnotationLevel::Failure,
                        title: Some(format!("Merge conflict with {}", peer.peer_label)),
                        message: format!(
                            "Committed git merge-tree conflict with {} on {p}.",
                            peer.peer_label
                        ),
                        raw_details: None,
                    });
                }
            }
        } else if let MergeCandidate::Unknown { ref reason } = peer.merge_verdict {
            warning_count += 1;
            detail_lines.push(format!(
                "- Merge-tree check with {} was inconclusive: {reason}",
                peer.peer_label
            ));
        }

        for pc in &peer.path_collisions {
            let start = pc.target_line_start.max(1);
            let end = pc.target_line_end.max(start);
            match pc.verdict.kind {
                EntityCollisionKind::SharedSymbol => {
                    blocking_count += 1;
                    let syms = pc.verdict.shared_symbols.join(", ");
                    detail_lines.push(format!(
                        "- **Shared symbol** `{syms}` in `{}` with {}",
                        pc.path, peer.peer_label
                    ));
                    annotations.push(CheckRunAnnotation {
                        path: pc.path.clone(),
                        start_line: start,
                        end_line: end,
                        annotation_level: CheckAnnotationLevel::Failure,
                        title: Some(format!("Symbol collision with {}", peer.peer_label)),
                        message: format!(
                            "Shared symbol(s) `{syms}` also edited by {}. {}",
                            peer.peer_label, pc.verdict.reason
                        ),
                        raw_details: None,
                    });
                }
                EntityCollisionKind::ContendedLine => {
                    blocking_count += 1;
                    detail_lines.push(format!(
                        "- **Contended lines** in `{}` with {}: {}",
                        pc.path, peer.peer_label, pc.verdict.reason
                    ));
                    annotations.push(CheckRunAnnotation {
                        path: pc.path.clone(),
                        start_line: start,
                        end_line: end,
                        annotation_level: CheckAnnotationLevel::Failure,
                        title: Some(format!("Contended lines with {}", peer.peer_label)),
                        message: format!("{} ({})", pc.verdict.reason, peer.peer_label),
                        raw_details: None,
                    });
                }
                EntityCollisionKind::FileLevel => {
                    warning_count += 1;
                    detail_lines.push(format!(
                        "- **File-level warning** in `{}` with {} (symbol extraction degraded): {}",
                        pc.path, peer.peer_label, pc.verdict.reason
                    ));
                    annotations.push(CheckRunAnnotation {
                        path: pc.path.clone(),
                        start_line: start,
                        end_line: end,
                        annotation_level: CheckAnnotationLevel::Warning,
                        title: Some(format!(
                            "File-level overlap with {} (degraded)",
                            peer.peer_label
                        )),
                        message: format!(
                            "Overlapping file with {}; symbol join unavailable: {}",
                            peer.peer_label, pc.verdict.reason
                        ),
                        raw_details: None,
                    });
                }
                EntityCollisionKind::DisjointSymbols => {
                    detail_lines.push(format!(
                        "- **Disjoint symbols** in `{}` with {}: {}",
                        pc.path, peer.peer_label, pc.verdict.reason
                    ));
                    annotations.push(CheckRunAnnotation {
                        path: pc.path.clone(),
                        start_line: start,
                        end_line: end,
                        annotation_level: CheckAnnotationLevel::Notice,
                        title: Some(format!("Disjoint file overlap with {}", peer.peer_label)),
                        message: format!(
                            "Both branches touch {}, but edit disjoint symbols (not a merge promise).",
                            pc.path
                        ),
                        raw_details: None,
                    });
                }
            }
        }
    }

    // Live cross-machine agent overlaps from zero-knowledge relay presence.
    match presence {
        PresenceJoinReport::Available { space_id, overlaps } => {
            for ov in overlaps {
                append_live_agent_overlap(
                    ov,
                    space_id,
                    &mut blocking_count,
                    &mut warning_count,
                    &mut detail_lines,
                    &mut annotations,
                );
            }
        }
        PresenceJoinReport::Unavailable { reason } => {
            warning_count += 1;
            summary_lines.push(format!(
                "- **Relay presence degraded**: live cross-machine agent overlap check unavailable ({reason}); only open PRs were checked."
            ));
        }
    }

    let conclusion = if blocking_count > 0 {
        CheckRunConclusion::Failure
    } else if warning_count > 0 {
        CheckRunConclusion::Neutral
    } else {
        CheckRunConclusion::Success
    };

    let title = match conclusion {
        CheckRunConclusion::Failure => {
            format!("{blocking_count} collision(s) detected across open PRs / live agents")
        }
        CheckRunConclusion::Neutral => format!(
            "No confirmed symbol collisions ({warning_count} file-level / degraded warning(s))"
        ),
        _ => format!(
            "No symbol collisions across {} open peer PR(s)",
            ref_report.peers_checked
        ),
    };

    summary_lines.insert(
        0,
        format!(
            "Evaluated **{}** against **{}** open peer PR(s): **{}** blocking collision(s), **{}** degraded/file-level warning(s).",
            ref_report.target.label, ref_report.peers_checked, blocking_count, warning_count
        ),
    );

    let text = if detail_lines.is_empty() {
        None
    } else {
        Some(detail_lines.join("\n"))
    };

    CreateCheckRunRequest {
        name: check_name.to_string(),
        head_sha: head_sha.to_string(),
        status: CheckRunStatus::Completed,
        external_id,
        conclusion: Some(conclusion),
        output: Some(CheckRunOutput {
            title,
            summary: summary_lines.join("\n"),
            text,
            annotations,
        }),
    }
}

fn append_live_agent_overlap(
    ov: &LiveAgentOverlap,
    space_id: &str,
    blocking_count: &mut usize,
    warning_count: &mut usize,
    detail_lines: &mut Vec<String>,
    annotations: &mut Vec<CheckRunAnnotation>,
) {
    let start = ov.line_start.max(1);
    let end = ov.line_end.max(start);
    let branch_note = ov
        .branch
        .as_deref()
        .map(|b| format!(" on branch `{b}`"))
        .unwrap_or_default();
    let base_note = match ov.base_sha_matches {
        Some(true) => " (same base commit)",
        Some(false) => " (diverged base commit)",
        None => "",
    };

    match ov.kind {
        LiveAgentOverlapKind::SharedSymbol => {
            *blocking_count += 1;
            let sym = ov.symbol.as_deref().unwrap_or("unknown");
            detail_lines.push(format!(
                "- **Live agent symbol overlap** `{sym}` in `{}` with @{} (lane `{}`{branch_note}{base_note}, space `{space_id}`)",
                ov.path, ov.teammate_login, ov.lane
            ));
            annotations.push(CheckRunAnnotation {
                path: ov.path.clone(),
                start_line: start,
                end_line: end,
                annotation_level: CheckAnnotationLevel::Failure,
                title: Some(format!("Live agent symbol overlap (@{})", ov.teammate_login)),
                message: format!(
                    "Unpushed live agent session by @{} (lane `{}`{branch_note}{base_note}) is actively editing symbol `{sym}` in {}.",
                    ov.teammate_login, ov.lane, ov.path
                ),
                raw_details: None,
            });
        }
        LiveAgentOverlapKind::FileLevelFallback => {
            *warning_count += 1;
            detail_lines.push(format!(
                "- **Live agent file-level overlap** in `{}` with @{} (lane `{}`{branch_note}{base_note}, space `{space_id}` — symbol digests unavailable)",
                ov.path, ov.teammate_login, ov.lane
            ));
            annotations.push(CheckRunAnnotation {
                path: ov.path.clone(),
                start_line: start,
                end_line: end,
                annotation_level: CheckAnnotationLevel::Warning,
                title: Some(format!(
                    "Live agent file overlap (@{}, degraded)",
                    ov.teammate_login
                )),
                message: format!(
                    "Unpushed live agent session by @{} (lane `{}`{branch_note}{base_note}) is editing {} (file-level match; symbol hashes unavailable).",
                    ov.teammate_login, ov.lane, ov.path
                ),
                raw_details: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn installation_token_permissions_enforce_least_privilege() {
        let perms = InstallationTokenPermissions::scoped_collision_checker();
        assert!(perms.validate().is_ok());

        let mut bad = perms.clone();
        bad.contents = "write".into();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn check_run_client_batches_over_fifty_annotations_and_retries_429() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let server = tokio::spawn(async move {
                let mut seen: Vec<(String, usize)> = Vec::new();
                // 1st request: 429 rate-limit; 2nd: POST create (50 annotations);
                // 3rd: PATCH batch (15 annotations).
                for idx in 0..3 {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let mut buf = vec![0u8; 65536];
                    let n = sock.read(&mut buf).await.unwrap();
                    let req_text = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req_text.lines().next().unwrap_or("").to_string();
                    let body = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
                    let json: serde_json::Value =
                        serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
                    let ann_len = json
                        .pointer("/output/annotations")
                        .and_then(|v| v.as_array())
                        .map_or(0, Vec::len);
                    seen.push((first_line, ann_len));

                    let resp = if idx == 0 {
                        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 2\r\n\r\n{}".to_string()
                    } else {
                        let resp_body = r#"{"id":777,"name":"Waylode Collision Radar","head_sha":"abc","status":"completed","conclusion":"failure"}"#;
                        format!(
                            "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            resp_body.len(),
                            resp_body
                        )
                    };
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
                seen
            });

            let client = GitHubCheckRunsClient::new(
                Url::parse(&format!("http://{addr}")).unwrap(),
                true,
            )
            .unwrap()
            .with_retry_policy(2, Duration::from_millis(5));

            let annotations: Vec<CheckRunAnnotation> = (1..=65)
                .map(|i| CheckRunAnnotation {
                    path: "src/lib.rs".into(),
                    start_line: i,
                    end_line: i,
                    annotation_level: CheckAnnotationLevel::Failure,
                    message: format!("Collision #{i}"),
                    title: None,
                    raw_details: None,
                })
                .collect();

            let req = CreateCheckRunRequest {
                name: DEFAULT_CHECK_RUN_NAME.into(),
                head_sha: "a".repeat(40),
                status: CheckRunStatus::Completed,
                external_id: Some("pr-1".into()),
                conclusion: Some(CheckRunConclusion::Failure),
                output: Some(CheckRunOutput {
                    title: "65 collisions".into(),
                    summary: "summary".into(),
                    text: None,
                    annotations,
                }),
            };

            let created = client
                .create_check_run("acme", "repo", "ghs_test_token", &req)
                .await
                .unwrap();
            assert_eq!(created.id, 777);

            let seen = server.await.unwrap();
            assert_eq!(seen.len(), 3);
            assert!(seen[0].0.starts_with("POST /repos/acme/repo/check-runs"));
            assert_eq!(seen[0].1, 50);
            assert!(seen[1].0.starts_with("POST /repos/acme/repo/check-runs"));
            assert_eq!(seen[1].1, 50);
            assert!(seen[2].0.starts_with("PATCH /repos/acme/repo/check-runs/777"));
            assert_eq!(seen[2].1, 15);
        });
    }
}
