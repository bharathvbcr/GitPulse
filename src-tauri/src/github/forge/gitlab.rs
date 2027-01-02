// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitLab REST v4 provider (Merge Requests, Pipelines, Issues, Note posting).
//!
//! Uses SSRF-validated HTTPS endpoints and OS Keychain (`com.gitpulse.desktop.forge.gitlab`)
//! with `GITLAB_TOKEN` / `GL_TOKEN` environment fallback. Zero proxy/relay coupling.

use super::{
    configured_self_hosted_gitlab_hosts, forge_http_request, is_trusted_gitlab_host,
    is_valid_forge_authority, is_valid_forge_segment, lookup_forge_token, validate_forge_note_body,
    validate_https_api_base, ForgeCapabilities, ForgeCreatePrInput, ForgeHttpResponse, ForgeIssue,
    ForgeKind, ForgeListing, ForgeMergePrInput, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider,
    ForgePullRequest, ForgePullRequestPage, ForgeRepoRef,
};
use crate::github::{
    cap_gh_body, parse_pr_diff, PrMergeMethod, PrState, PullRequestCheckRun, PullRequestDetail,
    PullRequestDiff, PR_PAGE_MAX_SIZE,
};
use crate::ipc_error::CommandError;
use http::Method;
use serde::Deserialize;
use std::sync::Arc;
use url::Url;

pub const GITLAB_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.gitlab";
const GITLAB_TOKEN_ENVS: &[&str] = &["GITLAB_TOKEN", "GL_TOKEN"];
/// Pages of a merge request's files that are read before the rest is left out.
const MAX_GITLAB_DIFF_PAGES: usize = 50;
const MAX_GITLAB_TITLE_BYTES: usize = 255;
const MAX_GITLAB_DESCRIPTION_BYTES: usize = 64 * 1024;

/// HTTP transport seam for [`GitLabProvider`] so unit and integration tests can
/// replay recorded GitLab REST v4 responses with zero network access while
/// production uses the SSRF-validated, size-capped `forge_http_request` client.
#[doc(hidden)]
pub trait GitLabTransport: Send + Sync {
    fn request(
        &self,
        repo: &ForgeRepoRef,
        method: Method,
        suffix: &str,
        require_auth: bool,
        json_body: Option<&serde_json::Value>,
    ) -> Result<ForgeHttpResponse, CommandError>;
}

struct LiveGitLabTransport;

impl GitLabTransport for LiveGitLabTransport {
    fn request(
        &self,
        repo: &ForgeRepoRef,
        method: Method,
        suffix: &str,
        require_auth: bool,
        json_body: Option<&serde_json::Value>,
    ) -> Result<ForgeHttpResponse, CommandError> {
        let url = GitLabProvider::project_endpoint(repo, suffix)?;
        let token = GitLabProvider::auth_token(&repo.host);
        if require_auth && token.is_none() {
            return Err(CommandError::from(format!(
                "This GitLab action on {} requires a token saved in Settings → Integrations or GITLAB_TOKEN",
                repo.host
            )));
        }
        let mut headers = Vec::new();
        if let Some(ref tok) = token {
            headers.push(("PRIVATE-TOKEN", tok.as_str(), true));
        }
        forge_http_request(method, url, &headers, json_body)
    }
}

/// GitLab REST v4 [`ForgeProvider`] implementation supporting gitlab.com and self-hosted GitLab.
#[derive(Clone)]
pub struct GitLabProvider {
    transport: Arc<dyn GitLabTransport>,
}

impl std::fmt::Debug for GitLabProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitLabProvider").finish()
    }
}

impl Default for GitLabProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl GitLabProvider {
    pub fn new() -> Self {
        Self {
            transport: Arc::new(LiveGitLabTransport),
        }
    }

    /// Constructs a [`GitLabProvider`] backed by a custom [`GitLabTransport`]
    /// (used by recorded-fixture unit and integration tests).
    #[doc(hidden)]
    pub fn with_transport(transport: Arc<dyn GitLabTransport>) -> Self {
        Self { transport }
    }

    /// URL-encodes a GitLab project path (`group/subgroup/repo` -> `group%2Fsubgroup%2Frepo`).
    pub fn encode_project_path(full_path: &str) -> String {
        let mut out = String::with_capacity(full_path.len() + 8);
        for b in full_path.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(b as char);
                }
                _ => {
                    use std::fmt::Write;
                    let _ = write!(&mut out, "%{b:02X}");
                }
            }
        }
        out
    }

    /// Builds an SSRF-validated GitLab REST v4 URL for a project endpoint.
    pub fn project_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        // The host and path can be typed by hand or come from the webview, and
        // the token goes wherever this URL points.
        if !is_valid_forge_authority(&repo.host) {
            return Err(CommandError::from(format!(
                "Invalid GitLab host {:?}",
                repo.host
            )));
        }
        if !repo.full_path.split('/').all(is_valid_forge_segment) {
            return Err(CommandError::from(format!(
                "Invalid GitLab project path {:?}",
                repo.full_path
            )));
        }
        let encoded = Self::encode_project_path(&repo.full_path);
        let raw = format!("https://{}/api/v4/projects/{encoded}/{suffix}", repo.host);
        validate_https_api_base(&raw)
    }

    /// The variables whose token may be sent to `host`. A saved token is stored for
    /// one host; the environment's is not, so it goes only to a host the person
    /// vouched for.
    pub(super) fn token_envs(host: &str) -> &'static [&'static str] {
        if is_trusted_gitlab_host(host, &configured_self_hosted_gitlab_hosts()) {
            GITLAB_TOKEN_ENVS
        } else {
            &[]
        }
    }

    fn auth_token(host: &str) -> Option<zeroize::Zeroizing<String>> {
        lookup_forge_token(GITLAB_KEYCHAIN_SERVICE, host, Self::token_envs(host))
    }

    fn send_request(
        &self,
        repo: &ForgeRepoRef,
        method: Method,
        suffix: &str,
        require_auth: bool,
        json_body: Option<&serde_json::Value>,
        action_label: &str,
    ) -> Result<ForgeHttpResponse, CommandError> {
        let resp = self
            .transport
            .request(repo, method, suffix, require_auth, json_body)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "GitLab authentication required for {} (HTTP {}). Save a token in Settings → Integrations or set GITLAB_TOKEN; a self-hosted GitLab must also be listed in WAYLODE_GITLAB_HOSTS.",
                repo.host, resp.status
            )));
        }
        if resp.status == 409 {
            return Err(CommandError::from(format!(
                "GitLab rejected {action_label} with HTTP 409: the merge request head commit changed or cannot be updated in its current state."
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "GitLab {action_label} failed with HTTP {} for {}",
                resp.status, repo.full_path
            )));
        }
        Ok(resp)
    }

    fn get_response(
        &self,
        repo: &ForgeRepoRef,
        suffix: &str,
    ) -> Result<ForgeHttpResponse, CommandError> {
        self.send_request(repo, Method::GET, suffix, false, None, "API request")
    }

    fn fetch_mr_raw(&self, repo: &ForgeRepoRef, mr_iid: u64) -> Result<GitLabMrRaw, CommandError> {
        if mr_iid == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        let resp = self.get_response(repo, &format!("merge_requests/{mr_iid}"))?;
        serde_json::from_slice(&resp.body)
            .map_err(|e| CommandError::from(format!("Invalid GitLab MR JSON: {e}")))
    }

    fn verify_live_head_sha(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        expected_head_oid: &str,
        action_verb: &str,
    ) -> Result<String, CommandError> {
        let expected = expected_head_oid.trim();
        if expected.is_empty() {
            return Err(CommandError::from(format!(
                "Refusing to {action_verb} merge request !{mr_iid} without a reviewed head commit SHA."
            )));
        }
        let live_mr = self.fetch_mr_raw(repo, mr_iid)?;
        let live_head = live_mr.resolved_head_sha();
        if live_head.is_empty() {
            return Err(CommandError::from(format!(
                "Refusing to {action_verb} merge request !{mr_iid}: GitLab did not report a head commit SHA."
            )));
        }
        if !live_head.eq_ignore_ascii_case(expected) {
            return Err(CommandError::from(format!(
                "Merge request !{mr_iid} head moved to {} (expected {}); refresh and review the new commits before {action_verb}ing.",
                short_sha(&live_head),
                short_sha(expected),
            )));
        }
        Ok(expected.to_string())
    }

    pub(crate) fn merge_requests_suffix(
        state: PrState,
        cursor: Option<&str>,
        page_size: usize,
    ) -> Result<String, CommandError> {
        let gl_state = match state {
            PrState::Open => "opened",
            PrState::Closed => "closed",
            PrState::Merged => "merged",
            PrState::All => "all",
        };
        let page: u32 = match cursor.map(str::trim).filter(|c| !c.is_empty()) {
            None => 1,
            Some(raw) => raw
                .parse::<u32>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| CommandError::from("Invalid GitLab page cursor"))?,
        };
        let per_page = page_size.clamp(1, PR_PAGE_MAX_SIZE);
        Ok(format!(
            "merge_requests?state={gl_state}&per_page={per_page}&page={page}"
        ))
    }
}

impl ForgeProvider for GitLabProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities::gitlab()
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
        state: PrState,
        cursor: Option<&str>,
        page_size: usize,
    ) -> Result<ForgePullRequestPage, CommandError> {
        let suffix = Self::merge_requests_suffix(state, cursor, page_size)?;
        let resp = self.get_response(repo, &suffix)?;
        parse_gitlab_mr_page(&resp.body, resp.next_page, resp.total_count)
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> ForgeListing<ForgePipelineRun> {
        let resp = self.get_response(repo, "pipelines?per_page=20")?;
        listing(resp, parse_gitlab_pipelines)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> ForgeListing<ForgeIssue> {
        let resp = self.get_response(repo, "issues?state=opened&per_page=30")?;
        listing(resp, parse_gitlab_issues)
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        mr_iid: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        validate_forge_note_body(body)?;
        let trimmed = body.trim();
        let payload = serde_json::json!({ "body": trimmed });
        let resp = self.send_request(
            repo,
            Method::POST,
            &format!("merge_requests/{mr_iid}/notes"),
            true,
            Some(&payload),
            "note post",
        )?;
        parse_gitlab_note(&resp.body)
    }

    fn view_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        let raw = self.fetch_mr_raw(repo, number)?;
        Ok(map_gitlab_mr_detail(repo, raw))
    }

    fn fetch_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        if number == 0 {
            return Err(CommandError::from("Invalid merge request number"));
        }
        // GitLab lists the files a page at a time, 20 unless told otherwise.
        let mut raw_diffs: Vec<GitLabDiffFileRaw> = Vec::new();
        let mut suffix = format!("merge_requests/{number}/diffs");
        let mut left_out = true;
        for _ in 0..MAX_GITLAB_DIFF_PAGES {
            let resp = self.get_response(repo, &suffix)?;
            let page: Vec<GitLabDiffFileRaw> = serde_json::from_slice(&resp.body)
                .map_err(|e| CommandError::from(format!("Invalid GitLab MR diff JSON: {e}")))?;
            raw_diffs.extend(page);
            match resp.next_page.as_deref().map(str::trim) {
                None | Some("") => {
                    left_out = false;
                    break;
                }
                Some(next) => {
                    let next: u32 = next
                        .parse()
                        .map_err(|_| CommandError::from("Invalid GitLab page number"))?;
                    suffix = format!("merge_requests/{number}/diffs?page={next}");
                }
            }
        }
        // Nobody should approve what they were not told is missing.
        left_out |= raw_diffs.iter().any(GitLabDiffFileRaw::is_withheld);
        let unified = assemble_gitlab_unified_diff(&raw_diffs);
        let mut diff = parse_pr_diff(number, &unified);
        diff.truncated |= left_out;
        // Read head SHA after the diff so any concurrent push surfaces as a
        // mismatch rather than an older SHA vouching for newer hunks.
        diff.head_oid = match self.fetch_mr_raw(repo, number) {
            Ok(mr) => mr.resolved_head_sha(),
            Err(_) => {
                // Avoid logging `err.message()` (which can contain remote host/path
                // or transport details) to satisfy cleartext-logging rules.
                log::warn!(
                    target: "forge",
                    "GitLab MR !{number}: could not read head SHA after diff"
                );
                String::new()
            }
        };
        Ok(diff)
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        input: &ForgeCreatePrInput,
    ) -> Result<ForgePullRequest, CommandError> {
        validate_gitlab_mr_input(input)?;
        let title_trimmed = input.title.trim();
        let title = if input.draft && !is_gitlab_draft_title(title_trimmed) {
            format!("Draft: {title_trimmed}")
        } else {
            title_trimmed.to_string()
        };
        let mut payload = serde_json::json!({
            "source_branch": input.source_branch.trim(),
            "target_branch": input.target_branch.trim(),
            "title": title,
            "description": input.body,
        });
        let clean_labels: Vec<&str> = input
            .labels
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if !clean_labels.is_empty() {
            payload["labels"] = serde_json::Value::String(clean_labels.join(","));
        }
        let resp = self.send_request(
            repo,
            Method::POST,
            "merge_requests",
            true,
            Some(&payload),
            "merge request creation",
        )?;
        let raw: GitLabMrRaw = serde_json::from_slice(&resp.body)
            .map_err(|e| CommandError::from(format!("Invalid GitLab created MR JSON: {e}")))?;
        Ok(map_gitlab_mr_summary(raw))
    }

    fn approve_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        expected_head_oid: &str,
    ) -> Result<String, CommandError> {
        let pinned_sha = self.verify_live_head_sha(repo, number, expected_head_oid, "approve")?;
        let payload = serde_json::json!({ "sha": pinned_sha });
        self.send_request(
            repo,
            Method::POST,
            &format!("merge_requests/{number}/approve"),
            true,
            Some(&payload),
            "merge request approval",
        )?;
        Ok(format!(
            "Approved merge request !{number} at {}",
            short_sha(&pinned_sha)
        ))
    }

    fn merge_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        input: &ForgeMergePrInput,
    ) -> Result<String, CommandError> {
        if input.method == PrMergeMethod::Rebase {
            return Err(CommandError::from(
                "GitLab decides in the project's settings whether a merge rebases, so it can't be asked for here. Nothing was merged.",
            ));
        }
        let pinned_sha = self.verify_live_head_sha(repo, number, &input.head_oid, "merge")?;
        let payload = serde_json::json!({
            "sha": pinned_sha,
            "squash": matches!(input.method, PrMergeMethod::Squash),
            "should_remove_source_branch": input.delete_branch,
        });
        self.send_request(
            repo,
            Method::PUT,
            &format!("merge_requests/{number}/merge"),
            true,
            Some(&payload),
            "merge request merge",
        )?;
        Ok(format!(
            "Merged merge request !{number} at {}",
            short_sha(&pinned_sha)
        ))
    }
}

#[derive(Debug, Deserialize)]
struct GitLabUser {
    #[serde(default)]
    username: String,
}

#[derive(Debug, Deserialize)]
struct GitLabDiffRefs {
    #[serde(default)]
    head_sha: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabDiffFileRaw {
    #[serde(default)]
    old_path: String,
    #[serde(default)]
    new_path: String,
    #[serde(default)]
    new_file: bool,
    #[serde(default)]
    deleted_file: bool,
    #[serde(default)]
    diff: String,
    /// Set where GitLab gives a file without its patch.
    #[serde(default)]
    collapsed: Option<bool>,
    #[serde(default)]
    too_large: Option<bool>,
}

impl GitLabDiffFileRaw {
    fn is_withheld(&self) -> bool {
        self.diff.is_empty() && (self.collapsed == Some(true) || self.too_large == Some(true))
    }
}

#[derive(Debug, Deserialize)]
struct GitLabMrRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    /// Null for a merge request without commits.
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    diff_refs: Option<GitLabDiffRefs>,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    changes_count: Option<String>,
    #[serde(default)]
    head_pipeline: Option<GitLabPipelineRaw>,
    #[serde(default)]
    source_project_id: Option<u64>,
    #[serde(default)]
    target_project_id: Option<u64>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    detailed_merge_status: String,
}

impl GitLabMrRaw {
    fn resolved_head_sha(&self) -> String {
        [
            self.diff_refs
                .as_ref()
                .and_then(|refs| refs.head_sha.as_deref()),
            self.sha.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|sha| !sha.is_empty())
        .unwrap_or_default()
        .to_string()
    }
}

#[derive(Debug, Deserialize)]
struct GitLabPipelineRaw {
    id: u64,
    #[serde(default)]
    status: String,
    #[serde(rename = "ref", default)]
    git_ref: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct GitLabIssueRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    author: Option<GitLabUser>,
}

#[derive(Debug, Deserialize)]
struct GitLabNoteRaw {
    id: u64,
    #[serde(default)]
    body: String,
}

pub fn parse_gitlab_mr_page(
    bytes: &[u8],
    next_page: Option<String>,
    total_count: Option<u64>,
) -> Result<ForgePullRequestPage, CommandError> {
    let items = parse_gitlab_mrs(bytes)?;
    let next_cursor = next_page.filter(|p| !p.trim().is_empty());
    let has_next_page = next_cursor.is_some();
    Ok(ForgePullRequestPage {
        items,
        has_next_page,
        next_cursor,
        total_count,
    })
}

pub fn parse_gitlab_mrs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    let raw: Vec<GitLabMrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR JSON: {e}")))?;
    Ok(raw.into_iter().map(map_gitlab_mr_summary).collect())
}

fn map_gitlab_mr_summary(mr: GitLabMrRaw) -> ForgePullRequest {
    let head_oid = mr.resolved_head_sha();
    let ci_status = mr
        .head_pipeline
        .as_ref()
        .map(|p| normalize_gitlab_ci_status(&p.status))
        .unwrap_or(mr.detailed_merge_status);
    ForgePullRequest {
        number: mr.iid,
        title: mr.title,
        state: normalize_gitlab_mr_state(&mr.state),
        head_ref: mr.source_branch,
        base_ref: mr.target_branch,
        url: mr.web_url,
        is_draft: mr.draft || mr.work_in_progress,
        ci_status,
        created_at: mr.created_at,
        updated_at: mr.updated_at,
        author: mr.author.map(|u| u.username).unwrap_or_default(),
        head_oid,
    }
}

/// What GitLab says about merging, in the words the merge gate and the app read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GitLabMergeFacts {
    pub mergeable: &'static str,
    pub merge_state: &'static str,
    pub review_decision: &'static str,
}

/// Translates `detailed_merge_status` into GitHub's terms, the only ones the
/// gates know. Just `mergeable` may merge: every other status is a reason
/// GitLab gives against it, or says that it has not looked yet, and one this
/// build does not know, or none at all, has to block as well.
pub(crate) fn gitlab_merge_facts(has_conflicts: bool, status: &str) -> GitLabMergeFacts {
    let status = status.trim().to_ascii_lowercase();
    let (mergeable, merge_state, review_decision) = match status.as_str() {
        _ if has_conflicts => ("CONFLICTING", "DIRTY", ""),
        "conflict" => ("CONFLICTING", "DIRTY", ""),
        "mergeable" => ("MERGEABLE", "CLEAN", ""),
        "need_rebase" => ("UNKNOWN", "BEHIND", ""),
        "not_approved" => ("UNKNOWN", "BLOCKED", "REVIEW_REQUIRED"),
        "requested_changes" => ("UNKNOWN", "BLOCKED", "CHANGES_REQUESTED"),
        _ => ("UNKNOWN", "BLOCKED", ""),
    };
    GitLabMergeFacts {
        mergeable,
        merge_state,
        review_decision,
    }
}

fn map_gitlab_mr_detail(repo: &ForgeRepoRef, mr: GitLabMrRaw) -> PullRequestDetail {
    let head_oid = mr.resolved_head_sha();
    let raw_body = mr.description.unwrap_or_default();
    let (body, body_truncated) = cap_gh_body(&raw_body);
    let changed_files = mr
        .changes_count
        .as_deref()
        .and_then(|s| s.trim().trim_end_matches('+').parse::<u64>().ok())
        .unwrap_or(0);
    let facts = gitlab_merge_facts(mr.has_conflicts, &mr.detailed_merge_status);
    let is_cross_repository = matches!(
        (mr.source_project_id, mr.target_project_id),
        (Some(src), Some(dst)) if src != dst
    );
    let mut checks = Vec::new();
    let ci_status = if let Some(ref pipe) = mr.head_pipeline {
        let (status, conclusion) = map_gitlab_pipeline_status(&pipe.status);
        let bucket = match (status, conclusion) {
            (_, "success") => "pass",
            (_, "failure") => "fail",
            ("in_progress" | "queued", _) => "pending",
            (_, "skipped" | "cancelled") => "skipping",
            _ => "unknown",
        };
        checks.push(PullRequestCheckRun {
            name: format!("Pipeline #{}", pipe.id),
            status: status.to_ascii_uppercase(),
            conclusion: conclusion.to_ascii_uppercase(),
            check_run_id: None,
            workflow_run_id: None,
            is_actions_job: false,
            details_url: pipe.web_url.clone(),
            workflow_name: "GitLab CI".to_string(),
            bucket: bucket.to_string(),
        });
        normalize_gitlab_ci_status(&pipe.status)
    } else {
        mr.detailed_merge_status
    };

    PullRequestDetail {
        number: mr.iid,
        title: mr.title,
        state: normalize_gitlab_mr_state(&mr.state),
        url: mr.web_url,
        is_draft: mr.draft || mr.work_in_progress,
        author: mr.author.map(|u| u.username).unwrap_or_default(),
        head_ref: mr.source_branch,
        base_ref: mr.target_branch,
        head_oid,
        body,
        body_truncated,
        additions: 0,
        deletions: 0,
        changed_files,
        mergeable: facts.mergeable.to_string(),
        merge_state: facts.merge_state.to_string(),
        review_decision: facts.review_decision.to_string(),
        ci_status,
        is_cross_repository,
        head_owner: String::new(),
        checks,
        created_at: mr.created_at,
        updated_at: mr.updated_at,
        repository: format!("{}/{}", repo.host, repo.full_path),
        auto_merge_enabled: false,
    }
}

fn assemble_gitlab_unified_diff(files: &[GitLabDiffFileRaw]) -> String {
    let mut out = String::new();
    for file in files {
        let old_p = if file.old_path.is_empty() {
            file.new_path.as_str()
        } else {
            file.old_path.as_str()
        };
        let new_p = if file.new_path.is_empty() {
            file.old_path.as_str()
        } else {
            file.new_path.as_str()
        };
        if old_p.is_empty() && new_p.is_empty() {
            continue;
        }
        out.push_str(&format!("diff --git a/{old_p} b/{new_p}\n"));
        if file.new_file {
            out.push_str("--- /dev/null\n");
        } else {
            out.push_str(&format!("--- a/{old_p}\n"));
        }
        if file.deleted_file {
            out.push_str("+++ /dev/null\n");
        } else {
            out.push_str(&format!("+++ b/{new_p}\n"));
        }
        if !file.diff.is_empty() {
            out.push_str(&file.diff);
            if !file.diff.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    out
}

fn validate_gitlab_mr_input(input: &ForgeCreatePrInput) -> Result<(), CommandError> {
    let title = input.title.trim();
    if title.is_empty() {
        return Err(CommandError::from("Merge request title cannot be empty"));
    }
    if title.len() > MAX_GITLAB_TITLE_BYTES {
        return Err(CommandError::from(format!(
            "Merge request title exceeds {} bytes",
            MAX_GITLAB_TITLE_BYTES
        )));
    }
    if title.chars().any(|c| c.is_control()) {
        return Err(CommandError::from(
            "Merge request title contains unsupported control characters",
        ));
    }
    if dc_redact::contains_secret(title) {
        return Err(CommandError::from(
            "Merge request title appears to contain a secret or credential and was not sent",
        ));
    }
    if input.body.len() > MAX_GITLAB_DESCRIPTION_BYTES {
        return Err(CommandError::from(format!(
            "Merge request description exceeds {} bytes",
            MAX_GITLAB_DESCRIPTION_BYTES
        )));
    }
    if input
        .body
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(CommandError::from(
            "Merge request description contains unsupported control characters",
        ));
    }
    if dc_redact::contains_secret(&input.body) {
        return Err(CommandError::from(
            "Merge request description appears to contain a secret or credential and was not sent",
        ));
    }
    if input.source_branch.trim().is_empty() {
        return Err(CommandError::from("Source branch cannot be empty"));
    }
    if input.target_branch.trim().is_empty() {
        return Err(CommandError::from("Target branch cannot be empty"));
    }
    Ok(())
}

fn is_gitlab_draft_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.starts_with("draft:") || lower.starts_with("wip:")
}

fn normalize_gitlab_ci_status(status: &str) -> String {
    match status.to_ascii_lowercase().as_str() {
        "success" => "success".to_string(),
        "failed" => "failure".to_string(),
        "running" | "pending" | "created" | "waiting_for_resource" | "preparing" => {
            "pending".to_string()
        }
        "canceled" | "cancelled" => "cancelled".to_string(),
        "skipped" => "skipped".to_string(),
        other => other.to_string(),
    }
}

fn short_sha(sha: &str) -> &str {
    let trimmed = sha.trim();
    if trimmed.len() >= 7 {
        &trimmed[..7]
    } else {
        trimmed
    }
}

/// One page and whether `X-Next-Page` names another.
fn listing<T>(
    resp: ForgeHttpResponse,
    parse: fn(&[u8]) -> Result<Vec<T>, CommandError>,
) -> ForgeListing<T> {
    let more = resp.next_page.is_some_and(|page| !page.trim().is_empty());
    Ok((parse(&resp.body)?, more))
}

pub fn parse_gitlab_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    let raw: Vec<GitLabPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab pipeline JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|p| {
            let (status, conclusion) = map_gitlab_pipeline_status(&p.status);
            ForgePipelineRun {
                id: p.id,
                name: format!("Pipeline #{}", p.id),
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                branch: p.git_ref,
                sha: p.sha,
                url: p.web_url,
                created_at: p.created_at,
                updated_at: p.updated_at,
            }
        })
        .collect())
}

pub fn parse_gitlab_issues(bytes: &[u8]) -> Result<Vec<ForgeIssue>, CommandError> {
    let raw: Vec<GitLabIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab issue JSON: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|issue| ForgeIssue {
            number: issue.iid,
            title: issue.title,
            state: if issue.state.eq_ignore_ascii_case("opened") {
                "OPEN".to_string()
            } else {
                issue.state.to_ascii_uppercase()
            },
            url: issue.web_url,
            labels: issue.labels,
            updated_at: issue.updated_at,
            author: issue.author.map(|u| u.username).unwrap_or_default(),
        })
        .collect())
}

pub fn parse_gitlab_note(bytes: &[u8]) -> Result<ForgeNoteReceipt, CommandError> {
    let raw: GitLabNoteRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab note JSON: {e}")))?;
    Ok(ForgeNoteReceipt {
        id: raw.id.to_string(),
        url: None,
        body: raw.body,
    })
}

fn normalize_gitlab_mr_state(state: &str) -> String {
    match state.to_ascii_lowercase().as_str() {
        "opened" => "OPEN".to_string(),
        "merged" => "MERGED".to_string(),
        "closed" => "CLOSED".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

fn map_gitlab_pipeline_status(status: &str) -> (&'static str, &'static str) {
    match status.to_ascii_lowercase().as_str() {
        "success" => ("completed", "success"),
        "failed" => ("completed", "failure"),
        "canceled" | "cancelled" => ("completed", "cancelled"),
        "skipped" => ("completed", "skipped"),
        "running" => ("in_progress", ""),
        "pending" | "created" | "waiting_for_resource" | "preparing" => ("queued", ""),
        _ => ("completed", "neutral"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_nested_gitlab_subgroup_project_path() {
        let encoded = GitLabProvider::encode_project_path("acme/platform/core-engine");
        assert_eq!(encoded, "acme%2Fplatform%2Fcore-engine");
    }

    #[test]
    fn builds_ssrf_safe_project_endpoint() {
        let repo = ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".to_string(),
            owner: "acme/team".to_string(),
            name: "app".to_string(),
            full_path: "acme/team/app".to_string(),
        };
        let url = GitLabProvider::project_endpoint(&repo, "merge_requests").unwrap();
        assert_eq!(
            url.as_str(),
            "https://gitlab.com/api/v4/projects/acme%2Fteam%2Fapp/merge_requests"
        );

        let ssrf_repo = ForgeRepoRef {
            host: "127.0.0.1".to_string(),
            ..repo
        };
        assert!(GitLabProvider::project_endpoint(&ssrf_repo, "merge_requests").is_err());
    }

    #[test]
    fn parses_gitlab_mrs_pipelines_issues_and_notes() {
        let mrs_json = br#"[{
            "iid": 42,
            "title": "feat: stacked merge requests",
            "state": "opened",
            "source_branch": "feat/stack",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/app/-/merge_requests/42",
            "draft": true,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z",
            "author": {"username": "ada"},
            "detailed_merge_status": "ci_still_running"
        }]"#;
        let mrs = parse_gitlab_mrs(mrs_json).unwrap();
        assert_eq!(mrs.len(), 1);
        assert_eq!(mrs[0].number, 42);
        assert_eq!(mrs[0].state, "OPEN");
        assert!(mrs[0].is_draft);
        assert_eq!(mrs[0].author, "ada");

        let pipes_json = br#"[{
            "id": 99,
            "status": "failed",
            "ref": "main",
            "sha": "deadbeef",
            "web_url": "https://gitlab.com/acme/app/-/pipelines/99",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:05:00Z"
        }]"#;
        let pipes = parse_gitlab_pipelines(pipes_json).unwrap();
        assert_eq!(pipes[0].status, "completed");
        assert_eq!(pipes[0].conclusion, "failure");

        let issues_json = br#"[{
            "iid": 7,
            "title": "Fix timeout",
            "state": "opened",
            "web_url": "https://gitlab.com/acme/app/-/issues/7",
            "labels": ["bug"],
            "updated_at": "2026-01-03T00:00:00Z",
            "author": {"username": "grace"}
        }]"#;
        let issues = parse_gitlab_issues(issues_json).unwrap();
        assert_eq!(issues[0].number, 7);
        assert_eq!(issues[0].labels, vec!["bug"]);

        let note = parse_gitlab_note(br#"{"id": 555, "body": "LGTM"}"#).unwrap();
        assert_eq!(note.id, "555");
        assert_eq!(note.body, "LGTM");
    }

    #[test]
    fn ambient_gitlab_tokens_go_only_to_trusted_hosts() {
        let serial = crate::test_support::env::env_serial();
        let _hosts = crate::test_support::env::bind_env(&serial).set("WAYLODE_GITLAB_HOSTS", "");
        let _token =
            crate::test_support::env::bind_env(&serial).set("GITLAB_TOKEN", "canary-inert-0000");
        let _gl_token = crate::test_support::env::bind_env(&serial).set("GL_TOKEN", "");
        let sent = |host: &str| GitLabProvider::auth_token(host).map(|t| t.to_string());

        assert_eq!(sent("gitlab.untrusted.invalid"), None);
        assert_eq!(sent("gitlab.com.evil.invalid"), None);
        assert_eq!(sent("gitlab.com").as_deref(), Some("canary-inert-0000"));

        let _configured = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_GITLAB_HOSTS", "gitlab.corp.example");
        assert_eq!(
            sent("GitLab.Corp.Example").as_deref(),
            Some("canary-inert-0000")
        );
        assert_eq!(sent("gitlab.untrusted.invalid"), None);
    }

    #[test]
    fn builds_gitlab_mr_pagination_suffix_and_parses_page_headers() {
        assert_eq!(
            GitLabProvider::merge_requests_suffix(PrState::Open, None, 50).unwrap(),
            "merge_requests?state=opened&per_page=50&page=1"
        );
        assert_eq!(
            GitLabProvider::merge_requests_suffix(PrState::Merged, Some("2"), 999).unwrap(),
            "merge_requests?state=merged&per_page=50&page=2"
        );
        assert_eq!(
            GitLabProvider::merge_requests_suffix(PrState::Closed, Some("3"), 20).unwrap(),
            "merge_requests?state=closed&per_page=20&page=3"
        );
        assert!(GitLabProvider::merge_requests_suffix(PrState::Open, Some("0"), 50).is_err());
        assert!(GitLabProvider::merge_requests_suffix(PrState::Open, Some("abc"), 50).is_err());

        let page = parse_gitlab_mr_page(b"[]", Some("2".into()), Some(81)).unwrap();
        assert!(page.has_next_page);
        assert_eq!(page.next_cursor.as_deref(), Some("2"));
        assert_eq!(page.total_count, Some(81));

        let listed = |next_page: Option<&str>| {
            let resp = ForgeHttpResponse {
                status: 200,
                body: br#"[{"iid":9,"title":"t"}]"#.to_vec(),
                next_page: next_page.map(str::to_string),
                total_count: None,
            };
            let (issues, more) = listing(resp, parse_gitlab_issues).unwrap();
            assert_eq!(issues.len(), 1);
            more
        };
        assert!(listed(Some("2")));
        assert!(!listed(Some("")));
        assert!(!listed(None));

        let last = parse_gitlab_mr_page(b"[]", Some("".into()), Some(81)).unwrap();
        assert!(!last.has_next_page);
        assert_eq!(last.next_cursor, None);
    }

    /// Recorded HTTP request captured by [`MockGitLabTransport`].
    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: Method,
        suffix: String,
        body: Option<serde_json::Value>,
    }

    struct MockGitLabTransport {
        responses: std::sync::Mutex<std::collections::VecDeque<ForgeHttpResponse>>,
        requests: std::sync::Mutex<Vec<RecordedRequest>>,
    }

    impl MockGitLabTransport {
        fn new(responses: Vec<ForgeHttpResponse>) -> Arc<Self> {
            Arc::new(Self {
                responses: std::sync::Mutex::new(responses.into()),
                requests: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn recorded(&self) -> Vec<RecordedRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl GitLabTransport for MockGitLabTransport {
        fn request(
            &self,
            _repo: &ForgeRepoRef,
            method: Method,
            suffix: &str,
            _require_auth: bool,
            json_body: Option<&serde_json::Value>,
        ) -> Result<ForgeHttpResponse, CommandError> {
            self.requests.lock().unwrap().push(RecordedRequest {
                method,
                suffix: suffix.to_string(),
                body: json_body.cloned(),
            });
            self.responses.lock().unwrap().pop_front().ok_or_else(|| {
                CommandError::from("MockGitLabTransport ran out of recorded responses")
            })
        }
    }

    fn sample_gitlab_repo() -> ForgeRepoRef {
        ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".to_string(),
            owner: "acme/platform".to_string(),
            name: "core".to_string(),
            full_path: "acme/platform/core".to_string(),
        }
    }

    fn recorded_mr_json(head_sha: &str) -> Vec<u8> {
        serde_json::json!({
            "iid": 42,
            "title": "feat: native GitLab MR lifecycle",
            "description": "Adds native MR diff, approve, and merge.",
            "state": "opened",
            "source_branch": "feat/gitlab-mr",
            "target_branch": "main",
            "web_url": "https://gitlab.com/acme/platform/core/-/merge_requests/42",
            "draft": false,
            "work_in_progress": false,
            "sha": head_sha,
            "diff_refs": {
                "base_sha": "0000000000000000000000000000000000000001",
                "head_sha": head_sha,
                "start_sha": "0000000000000000000000000000000000000001"
            },
            "has_conflicts": false,
            "changes_count": "2",
            "detailed_merge_status": "mergeable",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z",
            "author": { "username": "ada" },
            "head_pipeline": {
                "id": 901,
                "status": "success",
                "ref": "feat/gitlab-mr",
                "sha": head_sha,
                "web_url": "https://gitlab.com/acme/platform/core/-/pipelines/901",
                "created_at": "2026-01-02T00:00:00Z",
                "updated_at": "2026-01-02T00:02:00Z"
            }
        })
        .to_string()
        .into_bytes()
    }

    fn ok_response(body: Vec<u8>) -> ForgeHttpResponse {
        ForgeHttpResponse {
            status: 200,
            body,
            next_page: None,
            total_count: None,
        }
    }

    #[test]
    fn gitlab_view_pull_request_parses_recorded_rest_v4_mr() {
        let head_sha = "abcdef1234567890abcdef1234567890abcdef12";
        let mock = MockGitLabTransport::new(vec![ok_response(recorded_mr_json(head_sha))]);
        let provider = GitLabProvider::with_transport(mock.clone());
        let repo = sample_gitlab_repo();

        let detail = provider.view_pull_request(&repo, 42).unwrap();
        assert_eq!(detail.number, 42);
        assert_eq!(detail.title, "feat: native GitLab MR lifecycle");
        assert_eq!(detail.state, "OPEN");
        assert_eq!(detail.head_oid, head_sha);
        assert_eq!(detail.head_ref, "feat/gitlab-mr");
        assert_eq!(detail.base_ref, "main");
        assert_eq!(detail.body, "Adds native MR diff, approve, and merge.");
        assert_eq!(detail.mergeable, "MERGEABLE");
        assert_eq!(detail.ci_status, "success");
        assert_eq!(detail.changed_files, 2);
        assert_eq!(detail.checks.len(), 1);
        assert_eq!(detail.repository, "gitlab.com/acme/platform/core");

        let reqs = mock.recorded();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, Method::GET);
        assert_eq!(reqs[0].suffix, "merge_requests/42");
    }

    /// The gate knows GitHub's states only; a raw GitLab status would pass it.
    #[test]
    fn gitlab_view_pull_request_gives_the_merge_state_in_the_terms_of_the_gate() {
        let head_sha = "abcdef1234567890abcdef1234567890abcdef12";
        for (status, has_conflicts, mergeable, merge_state, review_decision) in [
            ("mergeable", false, "MERGEABLE", "CLEAN", ""),
            ("mergeable", true, "CONFLICTING", "DIRTY", ""),
            ("conflict", false, "CONFLICTING", "DIRTY", ""),
            ("need_rebase", false, "UNKNOWN", "BEHIND", ""),
            (
                "not_approved",
                false,
                "UNKNOWN",
                "BLOCKED",
                "REVIEW_REQUIRED",
            ),
            (
                "requested_changes",
                false,
                "UNKNOWN",
                "BLOCKED",
                "CHANGES_REQUESTED",
            ),
            ("checking", false, "UNKNOWN", "BLOCKED", ""),
            ("", false, "UNKNOWN", "BLOCKED", ""),
        ] {
            let mut mr: serde_json::Value =
                serde_json::from_slice(&recorded_mr_json(head_sha)).unwrap();
            mr["detailed_merge_status"] = status.into();
            mr["has_conflicts"] = has_conflicts.into();
            let mock = MockGitLabTransport::new(vec![ok_response(mr.to_string().into_bytes())]);
            let detail = GitLabProvider::with_transport(mock)
                .view_pull_request(&sample_gitlab_repo(), 42)
                .unwrap();
            assert_eq!(
                (
                    detail.mergeable.as_str(),
                    detail.merge_state.as_str(),
                    detail.review_decision.as_str()
                ),
                (mergeable, merge_state, review_decision),
                "{status:?}"
            );
        }
    }

    #[test]
    fn gitlab_fetch_pull_request_diff_builds_unified_patch_and_pins_head_oid() {
        let head_sha = "abcdef1234567890abcdef1234567890abcdef12";
        let diffs_json = serde_json::json!([
            {
                "old_path": "src/lib.rs",
                "new_path": "src/lib.rs",
                "new_file": false,
                "renamed_file": false,
                "deleted_file": false,
                "diff": "@@ -1,2 +1,3 @@\n fn main() {}\n+fn helper() {}\n"
            }
        ])
        .to_string()
        .into_bytes();
        let mock = MockGitLabTransport::new(vec![
            ok_response(diffs_json),
            ok_response(recorded_mr_json(head_sha)),
        ]);
        let provider = GitLabProvider::with_transport(mock.clone());
        let repo = sample_gitlab_repo();

        let diff = provider.fetch_pull_request_diff(&repo, 42).unwrap();
        assert_eq!(diff.number, 42);
        assert_eq!(diff.head_oid, head_sha);
        assert!(diff.patch.contains("diff --git a/src/lib.rs b/src/lib.rs"));
        assert!(diff.patch.contains("+fn helper() {}"));
        assert!(!diff.truncated);

        let reqs = mock.recorded();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].method, Method::GET);
        assert_eq!(reqs[0].suffix, "merge_requests/42/diffs");
        assert_eq!(reqs[1].method, Method::GET);
        assert_eq!(reqs[1].suffix, "merge_requests/42");
    }

    #[test]
    fn gitlab_diff_reads_every_page_and_says_when_a_file_is_withheld() {
        let head_sha = "abcdef1234567890abcdef1234567890abcdef12";
        let page = |path: &str, extra: serde_json::Value, next: Option<&str>| {
            let mut file = serde_json::json!({
                "old_path": path, "new_path": path, "diff": "@@ -1 +1 @@\n-a\n+b\n"
            });
            for (key, value) in extra.as_object().unwrap() {
                file[key] = value.clone();
            }
            ForgeHttpResponse {
                next_page: next.map(str::to_string),
                ..ok_response(serde_json::json!([file]).to_string().into_bytes())
            }
        };
        let none = || serde_json::json!({});
        let mock = MockGitLabTransport::new(vec![
            page("one.rs", none(), Some("2")),
            page("two.rs", none(), None),
            ok_response(recorded_mr_json(head_sha)),
        ]);
        let diff = GitLabProvider::with_transport(mock.clone())
            .fetch_pull_request_diff(&sample_gitlab_repo(), 42)
            .unwrap();
        assert!(diff.patch.contains("b/one.rs") && diff.patch.contains("b/two.rs"));
        assert!(!diff.truncated);
        assert_eq!(mock.recorded()[1].suffix, "merge_requests/42/diffs?page=2");

        let withheld = serde_json::json!({ "diff": "", "too_large": true, "collapsed": null });
        let mock = MockGitLabTransport::new(vec![
            page("big.rs", withheld, None),
            ok_response(recorded_mr_json(head_sha)),
        ]);
        let diff = GitLabProvider::with_transport(mock)
            .fetch_pull_request_diff(&sample_gitlab_repo(), 42)
            .unwrap();
        assert!(diff.truncated);
    }

    #[test]
    fn a_merge_request_without_commits_does_not_lose_the_listing() {
        let listed = parse_gitlab_mrs(
            br#"[{"iid":1,"title":"empty","state":"opened","sha":null,"diff_refs":{"head_sha":null}}]"#,
        )
        .unwrap();
        assert_eq!(listed[0].head_oid, "");
    }

    #[test]
    fn gitlab_create_pull_request_sends_recorded_payload_and_respects_draft() {
        let head_sha = "1111111111111111111111111111111111111111";
        let created_resp = ForgeHttpResponse {
            status: 201,
            body: recorded_mr_json(head_sha),
            next_page: None,
            total_count: None,
        };
        let mock = MockGitLabTransport::new(vec![created_resp]);
        let provider = GitLabProvider::with_transport(mock.clone());
        let repo = sample_gitlab_repo();

        let input = ForgeCreatePrInput {
            title: "feat: native GitLab MR lifecycle".to_string(),
            body: "Summary of changes".to_string(),
            source_branch: "feat/gitlab-mr".to_string(),
            target_branch: "main".to_string(),
            draft: true,
            labels: vec!["forge".to_string(), "gitlab".to_string()],
        };
        let created = provider.create_pull_request(&repo, &input).unwrap();
        assert_eq!(created.number, 42);
        assert_eq!(created.head_oid, head_sha);

        let reqs = mock.recorded();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, Method::POST);
        assert_eq!(reqs[0].suffix, "merge_requests");
        let payload = reqs[0].body.as_ref().unwrap();
        assert_eq!(payload["source_branch"], "feat/gitlab-mr");
        assert_eq!(payload["target_branch"], "main");
        assert_eq!(payload["title"], "Draft: feat: native GitLab MR lifecycle");
        assert_eq!(payload["description"], "Summary of changes");
        assert_eq!(payload["labels"], "forge,gitlab");
    }

    #[test]
    fn gitlab_approve_pull_request_pins_sha_and_refuses_moved_head_without_mutating() {
        let reviewed_sha = "abcdef1234567890abcdef1234567890abcdef12";
        let moved_sha = "9999999999999999999999999999999999999999";
        let repo = sample_gitlab_repo();

        // Happy path: live head matches reviewed_sha -> sends POST approve with sha.
        let mock_ok = MockGitLabTransport::new(vec![
            ok_response(recorded_mr_json(reviewed_sha)),
            ok_response(br#"{"id":42,"iid":42,"approved":true}"#.to_vec()),
        ]);
        let provider_ok = GitLabProvider::with_transport(mock_ok.clone());
        provider_ok
            .approve_pull_request(&repo, 42, reviewed_sha)
            .unwrap();
        let ok_reqs = mock_ok.recorded();
        assert_eq!(ok_reqs.len(), 2);
        assert_eq!(ok_reqs[0].method, Method::GET);
        assert_eq!(ok_reqs[1].method, Method::POST);
        assert_eq!(ok_reqs[1].suffix, "merge_requests/42/approve");
        assert_eq!(ok_reqs[1].body.as_ref().unwrap()["sha"], reviewed_sha);

        // Head-moved-after-review: MUST refuse without sending POST approve.
        let mock_moved = MockGitLabTransport::new(vec![ok_response(recorded_mr_json(moved_sha))]);
        let provider_moved = GitLabProvider::with_transport(mock_moved.clone());
        let err = provider_moved
            .approve_pull_request(&repo, 42, reviewed_sha)
            .expect_err("moved head must be refused");
        assert!(
            err.message().contains("9999999") && err.message().contains("abcdef1"),
            "unexpected refusal message: {}",
            err.message()
        );
        let moved_reqs = mock_moved.recorded();
        assert_eq!(
            moved_reqs.len(),
            1,
            "must NOT send POST /approve when head moved"
        );
        assert_eq!(moved_reqs[0].method, Method::GET);

        // Empty SHA: fail closed before any network call.
        let mock_empty = MockGitLabTransport::new(vec![]);
        let provider_empty = GitLabProvider::with_transport(mock_empty.clone());
        assert!(provider_empty.approve_pull_request(&repo, 42, "").is_err());
        assert!(mock_empty.recorded().is_empty());
    }

    #[test]
    fn gitlab_merge_pull_request_pins_sha_squash_delete_branch_and_refuses_moved_head() {
        let reviewed_sha = "abcdef1234567890abcdef1234567890abcdef12";
        let moved_sha = "8888888888888888888888888888888888888888";
        let repo = sample_gitlab_repo();
        let input = ForgeMergePrInput {
            head_oid: reviewed_sha.to_string(),
            method: PrMergeMethod::Squash,
            delete_branch: true,
        };

        // Happy path: live head matches -> sends PUT merge with sha, squash, should_remove_source_branch.
        let mock_ok = MockGitLabTransport::new(vec![
            ok_response(recorded_mr_json(reviewed_sha)),
            ok_response(recorded_mr_json(reviewed_sha)),
        ]);
        let provider_ok = GitLabProvider::with_transport(mock_ok.clone());
        provider_ok.merge_pull_request(&repo, 42, &input).unwrap();
        let ok_reqs = mock_ok.recorded();
        assert_eq!(ok_reqs.len(), 2);
        assert_eq!(ok_reqs[0].method, Method::GET);
        assert_eq!(ok_reqs[1].method, Method::PUT);
        assert_eq!(ok_reqs[1].suffix, "merge_requests/42/merge");
        let payload = ok_reqs[1].body.as_ref().unwrap();
        assert_eq!(payload["sha"], reviewed_sha);
        assert_eq!(payload["squash"], true);
        assert_eq!(payload["should_remove_source_branch"], true);

        // A rebase is not something GitLab can be asked for per merge.
        let mock_rebase = MockGitLabTransport::new(vec![]);
        let rebase = ForgeMergePrInput {
            method: PrMergeMethod::Rebase,
            ..input.clone()
        };
        assert!(GitLabProvider::with_transport(mock_rebase.clone())
            .merge_pull_request(&repo, 42, &rebase)
            .is_err());
        assert!(mock_rebase.recorded().is_empty());

        // Head-moved-after-review: MUST refuse without sending PUT merge.
        let mock_moved = MockGitLabTransport::new(vec![ok_response(recorded_mr_json(moved_sha))]);
        let provider_moved = GitLabProvider::with_transport(mock_moved.clone());
        let err = provider_moved
            .merge_pull_request(&repo, 42, &input)
            .expect_err("moved head must be refused before merge");
        assert!(
            err.message().contains("8888888") && err.message().contains("abcdef1"),
            "unexpected refusal message: {}",
            err.message()
        );
        let moved_reqs = mock_moved.recorded();
        assert_eq!(
            moved_reqs.len(),
            1,
            "must NOT send PUT /merge when head moved"
        );
        assert_eq!(moved_reqs[0].method, Method::GET);
    }

    #[test]
    fn gitlab_create_rejects_secret_in_body_before_any_http_call() {
        let mock = MockGitLabTransport::new(vec![]);
        let provider = GitLabProvider::with_transport(mock.clone());
        let repo = sample_gitlab_repo();
        let fake_secret = concat!("ghp", "_", "1234567890abcdefghijklmnopqrstuvwxyz");
        let input = ForgeCreatePrInput {
            title: "feat: leaky MR".to_string(),
            body: format!("token = {fake_secret}"),
            source_branch: "feat/leak".to_string(),
            target_branch: "main".to_string(),
            draft: false,
            labels: vec![],
        };
        assert!(provider.create_pull_request(&repo, &input).is_err());
        assert!(mock.recorded().is_empty());
    }
}
