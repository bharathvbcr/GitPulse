//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    checkout_pr_via_git, forge_http_request, lookup_forge_token, rest_create_issue_gate_argv,
    rest_pr_action_gate_argv, validate_https_api_base, ForgeCapabilities, ForgeIssue, ForgeKind,
    ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
};
use crate::engine::git_writer::validate_ref_name;
use crate::github::actions::{WorkflowInfo, WorkflowsReport};
use crate::github::{
    parse_pr_diff, PrAction, PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff,
};
use crate::ipc_error::CommandError;
use base64::Engine;
use http::Method;
use serde::{Deserialize, Serialize};
use url::Url;

pub const BITBUCKET_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.forge.bitbucket";
const BITBUCKET_TOKEN_ENVS: &[&str] = &["BITBUCKET_TOKEN", "BITBUCKET_APP_PASSWORD"];

/// One file entry from Bitbucket's `GET /pullrequests/{id}/diffstat` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitbucketDiffStatEntry {
    pub path: String,
    pub status: String,
    pub lines_added: u64,
    pub lines_removed: u64,
}

/// Bitbucket 2.0 REST [`ForgeProvider`] implementation.
#[derive(Debug, Default, Clone)]
pub struct BitbucketProvider;

impl BitbucketProvider {
    pub fn new() -> Self {
        Self
    }

    pub fn repo_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        let raw = format!(
            "https://api.bitbucket.org/2.0/repositories/{}/{}/{suffix}",
            repo.owner, repo.name
        );
        validate_https_api_base(&raw)
    }

    /// Formats either `Bearer <token>` or `Basic <base64(user:app_password)>` when the stored
    /// credential is in `username:app_password` form.
    fn auth_header_value(host: &str) -> Option<String> {
        let raw = lookup_forge_token(BITBUCKET_KEYCHAIN_SERVICE, host, BITBUCKET_TOKEN_ENVS)?;
        if raw.contains(':') {
            let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
            Some(format!("Basic {encoded}"))
        } else {
            Some(format!("Bearer {}", raw.as_str()))
        }
    }

    fn require_auth(host: &str, action: &str) -> Result<String, CommandError> {
        Self::auth_header_value(host).ok_or_else(|| {
            CommandError::from(format!(
                "{action} requires a token in Keychain or BITBUCKET_TOKEN"
            ))
        })
    }

    fn mutate_json(
        &self,
        method: Method,
        repo: &ForgeRepoRef,
        suffix: &str,
        action: &str,
        payload: Option<&serde_json::Value>,
    ) -> Result<Vec<u8>, CommandError> {
        let auth = Self::require_auth(&repo.host, action)?;
        let url = Self::repo_endpoint(repo, suffix)?;
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(method, url, &headers, payload)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "Bitbucket authentication failed for {} (HTTP {}). Check your token in Keychain or BITBUCKET_TOKEN.",
                repo.slug(),
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket {action} failed with HTTP {}",
                resp.status
            )));
        }
        Ok(resp.body)
    }

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(format!(
                "Bitbucket authentication required for {} (HTTP {}). Store a token in Keychain or set BITBUCKET_TOKEN.",
                repo.slug(),
                resp.status
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket API returned HTTP {} for {}",
                resp.status,
                repo.slug()
            )));
        }
        Ok(resp.body)
    }

    /// Fetches per-file diffstat for a Bitbucket pull request.
    pub fn fetch_pr_diffstat(
        &self,
        repo: &ForgeRepoRef,
        pr_id: u64,
    ) -> Result<Vec<BitbucketDiffStatEntry>, CommandError> {
        let body = self.get_json(repo, &format!("pullrequests/{pr_id}/diffstat?pagelen=100"))?;
        parse_bitbucket_diffstat(&body)
    }
}

impl ForgeProvider for BitbucketProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::Bitbucket
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities::bitbucket()
    }

    fn list_pull_requests(
        &self,
        repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        let body = self.get_json(repo, "pullrequests?state=OPEN&pagelen=30")?;
        parse_bitbucket_prs(&body)
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        let body = self.get_json(repo, "pipelines/?pagelen=20&sort=-created_on")?;
        parse_bitbucket_pipelines(&body)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        let body = self.get_json(repo, "issues?pagelen=30")?;
        parse_bitbucket_issues(&body)
    }

    fn post_note(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("Bitbucket comment body cannot be empty"));
        }
        let payload = serde_json::json!({ "content": { "raw": trimmed } });
        let bytes = self.mutate_json(
            Method::POST,
            repo,
            &format!("pullrequests/{pr_number}/comments"),
            "comment post",
            Some(&payload),
        )?;
        parse_bitbucket_comment(&bytes)
    }

    fn load_workflows(&self, _repo_path: &str, _repo: &ForgeRepoRef) -> WorkflowsReport {
        WorkflowsReport {
            available: true,
            cli_present: true,
            workflows: vec![WorkflowInfo {
                id: 1,
                name: "Bitbucket Pipeline".to_string(),
                path: "bitbucket-pipelines.yml".to_string(),
                state: "active".to_string(),
            }],
            truncated: false,
            error: None,
        }
    }

    fn view_pull_request(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        if number == 0 {
            return Err("Invalid pull request number".into());
        }
        let body = self.get_json(repo, &format!("pullrequests/{number}"))?;
        parse_bitbucket_pr_detail(&body)
    }

    fn fetch_pull_request_diff(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        if number == 0 {
            return Err("Invalid pull request number".into());
        }
        let body = self.get_json(repo, &format!("pullrequests/{number}/diff"))?;
        let patch = String::from_utf8_lossy(&body);
        Ok(parse_pr_diff(number, &patch))
    }

    fn pr_action_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        action: &PrAction,
        head_branch: Option<&str>,
    ) -> Result<Vec<String>, CommandError> {
        rest_pr_action_gate_argv("bitbucket", repo, action, head_branch)
    }

    fn run_pr_action(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        action: &PrAction,
        head_branch: Option<&str>,
        _gate_argv: &[String],
    ) -> Result<String, CommandError> {
        match action {
            PrAction::Create {
                title, body, base, ..
            } => {
                let head = head_branch
                    .ok_or("A pull request is opened from a branch; HEAD is detached")?;
                let payload = serde_json::json!({
                    "title": title.trim(),
                    "description": body,
                    "source": { "branch": { "name": head } },
                    "destination": { "branch": { "name": base } },
                });
                let bytes = self.mutate_json(
                    Method::POST,
                    repo,
                    "pullrequests",
                    "pull request creation",
                    Some(&payload),
                )?;
                let created: BbPrRaw = serde_json::from_slice(&bytes)
                    .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
                let url = created
                    .links
                    .and_then(|l| l.html)
                    .map(|h| h.href)
                    .unwrap_or_default();
                Ok(if url.is_empty() {
                    format!("Opened Bitbucket Pull Request #{}", created.id)
                } else {
                    url
                })
            }
            PrAction::Review {
                number,
                verdict,
                body,
            } => match verdict {
                PrReviewVerdict::Approve => {
                    self.mutate_json(
                        Method::POST,
                        repo,
                        &format!("pullrequests/{number}/approve"),
                        "pull request approval",
                        None,
                    )?;
                    if !body.trim().is_empty() {
                        let _ = self.post_note(repo, *number, body)?;
                    }
                    Ok(format!("Approved Bitbucket Pull Request #{number}"))
                }
                PrReviewVerdict::RequestChanges => {
                    self.mutate_json(
                        Method::POST,
                        repo,
                        &format!("pullrequests/{number}/request-changes"),
                        "pull request request-changes",
                        None,
                    )?;
                    if !body.trim().is_empty() {
                        let _ = self.post_note(repo, *number, body)?;
                    }
                    Ok(format!(
                        "Requested changes on Bitbucket Pull Request #{number}"
                    ))
                }
                PrReviewVerdict::Comment => {
                    let receipt = self.post_note(repo, *number, body)?;
                    Ok(format!(
                        "Posted comment #{} on Bitbucket Pull Request #{number}",
                        receipt.id
                    ))
                }
            },
            PrAction::Merge {
                number,
                method,
                delete_branch,
                ..
            } => {
                let strategy = match method {
                    PrMergeMethod::Merge => "merge_commit",
                    PrMergeMethod::Squash => "squash",
                    PrMergeMethod::Rebase => "fast_forward",
                };
                let payload = serde_json::json!({
                    "merge_strategy": strategy,
                    "close_source_branch": *delete_branch,
                });
                self.mutate_json(
                    Method::POST,
                    repo,
                    &format!("pullrequests/{number}/merge"),
                    "pull request merge",
                    Some(&payload),
                )?;
                Ok(format!("Merged Bitbucket Pull Request #{number}"))
            }
        }
    }

    fn checkout_pr_gate_argv(
        &self,
        _repo: &ForgeRepoRef,
        remote_name: &str,
        number: u64,
    ) -> Result<Vec<String>, CommandError> {
        if number == 0 {
            return Err("Invalid pull request number".into());
        }
        Ok(vec![
            "git".to_string(),
            "fetch".to_string(),
            "--no-tags".to_string(),
            "--".to_string(),
            remote_name.to_string(),
            format!("pr/{number}"),
        ])
    }

    fn checkout_pr(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        remote_name: &str,
        number: u64,
    ) -> Result<String, CommandError> {
        let detail = self.view_pull_request(repo_path, repo, number)?;
        validate_ref_name(&detail.head_ref)?;
        let refspec = format!("refs/heads/{}", detail.head_ref);
        checkout_pr_via_git(repo_path, remote_name, &refspec, number)
    }

    fn create_issue_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<Vec<String>, CommandError> {
        rest_create_issue_gate_argv("bitbucket", repo, title, body, labels)
    }

    fn create_issue(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        _labels: &[String],
    ) -> Result<String, CommandError> {
        let payload = serde_json::json!({
            "title": title.trim(),
            "content": { "raw": body },
        });
        let bytes = self.mutate_json(
            Method::POST,
            repo,
            "issues",
            "issue creation",
            Some(&payload),
        )?;
        let created: BbIssueRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket issue JSON: {e}")))?;
        let url = created
            .links
            .and_then(|l| l.html)
            .map(|h| h.href)
            .unwrap_or_default();
        Ok(if url.is_empty() {
            format!("Created Bitbucket issue #{}", created.id)
        } else {
            url
        })
    }

    fn trigger_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        _workflow: &str,
        git_ref: &str,
    ) -> Result<Vec<String>, CommandError> {
        validate_ref_name(git_ref)?;
        Ok(vec![
            "forge".to_string(),
            "bitbucket".to_string(),
            "pipeline".to_string(),
            "trigger".to_string(),
            "--ref".to_string(),
            git_ref.to_string(),
            "--repo".to_string(),
            repo.slug(),
        ])
    }

    fn trigger_pipeline(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        _workflow: &str,
        git_ref: &str,
    ) -> Result<String, CommandError> {
        validate_ref_name(git_ref)?;
        let payload = serde_json::json!({
            "target": {
                "ref_type": "branch",
                "type": "pipeline_ref_target",
                "ref_name": git_ref,
            }
        });
        let bytes = self.mutate_json(
            Method::POST,
            repo,
            "pipelines/",
            "pipeline trigger",
            Some(&payload),
        )?;
        let created: BbPipelineRaw = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipeline JSON: {e}")))?;
        Ok(format!(
            "Triggered Bitbucket pipeline #{} on {git_ref}",
            created.build_number
        ))
    }

    fn rerun_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<Vec<String>, CommandError> {
        if run_id == 0 {
            return Err("Invalid pipeline build number".into());
        }
        Ok(vec![
            "forge".to_string(),
            "bitbucket".to_string(),
            "pipeline".to_string(),
            "rerun".to_string(),
            run_id.to_string(),
            "--repo".to_string(),
            repo.slug(),
        ])
    }

    fn rerun_pipeline(
        &self,
        repo_path: &str,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<String, CommandError> {
        if run_id == 0 {
            return Err("Invalid pipeline build number".into());
        }
        let body = self.get_json(repo, &format!("pipelines/{run_id}"))?;
        let raw: BbPipelineRaw = serde_json::from_slice(&body)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipeline JSON: {e}")))?;
        let branch = raw
            .target
            .map(|t| t.ref_name)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CommandError::from(format!(
                    "Bitbucket pipeline #{run_id} did not report a branch ref to re-run"
                ))
            })?;
        self.trigger_pipeline(repo_path, repo, "bitbucket-pipelines.yml", &branch)
    }

    fn cancel_pipeline_gate_argv(
        &self,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<Vec<String>, CommandError> {
        if run_id == 0 {
            return Err("Invalid pipeline build number".into());
        }
        Ok(vec![
            "forge".to_string(),
            "bitbucket".to_string(),
            "pipeline".to_string(),
            "cancel".to_string(),
            run_id.to_string(),
            "--repo".to_string(),
            repo.slug(),
        ])
    }

    fn cancel_pipeline(
        &self,
        _repo_path: &str,
        repo: &ForgeRepoRef,
        run_id: u64,
    ) -> Result<String, CommandError> {
        if run_id == 0 {
            return Err("Invalid pipeline build number".into());
        }
        let body = self.get_json(repo, &format!("pipelines/{run_id}"))?;
        let raw: BbPipelineRaw = serde_json::from_slice(&body)
            .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipeline JSON: {e}")))?;
        let uuid = raw.uuid.trim();
        if uuid.is_empty() {
            return Err(CommandError::from(format!(
                "Bitbucket pipeline #{run_id} has no UUID for cancellation"
            )));
        }
        self.mutate_json(
            Method::POST,
            repo,
            &format!("pipelines/{uuid}/stopPipeline"),
            "pipeline cancellation",
            None,
        )?;
        Ok(format!("Cancelled Bitbucket pipeline #{run_id}"))
    }
}

#[derive(Debug, Deserialize)]
struct BbPage<T> {
    #[serde(default = "Vec::new")]
    values: Vec<T>,
}

#[derive(Debug, Deserialize)]
struct BbHref {
    #[serde(default)]
    href: String,
}

#[derive(Debug, Deserialize)]
struct BbLinks {
    #[serde(default)]
    html: Option<BbHref>,
}

#[derive(Debug, Deserialize)]
struct BbBranch {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct BbEndpoint {
    #[serde(default)]
    branch: Option<BbBranch>,
    #[serde(default)]
    commit: Option<BbPipelineCommit>,
}

#[derive(Debug, Deserialize)]
struct BbAuthor {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    nickname: String,
}

#[derive(Debug, Deserialize)]
struct BbPrRaw {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    source: Option<BbEndpoint>,
    #[serde(default)]
    destination: Option<BbEndpoint>,
    #[serde(default)]
    links: Option<BbLinks>,
    #[serde(default)]
    created_on: String,
    #[serde(default)]
    updated_on: String,
    #[serde(default)]
    author: Option<BbAuthor>,
}

#[derive(Debug, Deserialize)]
struct BbDiffPath {
    #[serde(default)]
    path: String,
}

#[derive(Debug, Deserialize)]
struct BbDiffStatRaw {
    #[serde(default)]
    status: String,
    #[serde(default)]
    lines_added: u64,
    #[serde(default)]
    lines_removed: u64,
    #[serde(default)]
    new: Option<BbDiffPath>,
    #[serde(default)]
    old: Option<BbDiffPath>,
}

#[derive(Debug, Deserialize)]
struct BbIssueRaw {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    priority: String,
    #[serde(default)]
    links: Option<BbLinks>,
    #[serde(default)]
    updated_on: String,
    #[serde(default)]
    reporter: Option<BbAuthor>,
}

#[derive(Debug, Deserialize)]
struct BbPipelineStateResult {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct BbPipelineState {
    #[serde(default)]
    name: String,
    #[serde(default)]
    result: Option<BbPipelineStateResult>,
}

#[derive(Debug, Deserialize)]
struct BbPipelineCommit {
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Deserialize)]
struct BbPipelineTarget {
    #[serde(default)]
    ref_name: String,
    #[serde(default)]
    commit: Option<BbPipelineCommit>,
}

#[derive(Debug, Deserialize)]
struct BbPipelineRaw {
    #[serde(default)]
    uuid: String,
    #[serde(default)]
    build_number: u64,
    #[serde(default)]
    state: Option<BbPipelineState>,
    #[serde(default)]
    target: Option<BbPipelineTarget>,
    #[serde(default)]
    created_on: String,
    #[serde(default)]
    completed_on: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BbCommentContent {
    #[serde(default)]
    raw: String,
}

#[derive(Debug, Deserialize)]
struct BbCommentRaw {
    id: u64,
    #[serde(default)]
    content: Option<BbCommentContent>,
    #[serde(default)]
    links: Option<BbLinks>,
}

pub fn parse_bitbucket_pr_detail(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
    let pr: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR detail JSON: {e}")))?;
    let author = pr
        .author
        .map(|a| {
            if !a.nickname.is_empty() {
                a.nickname
            } else {
                a.display_name
            }
        })
        .unwrap_or_default();
    let head_ref = pr
        .source
        .as_ref()
        .and_then(|s| s.branch.as_ref())
        .map(|b| b.name.clone())
        .unwrap_or_default();
    let head_oid = pr
        .source
        .as_ref()
        .and_then(|s| s.commit.as_ref())
        .map(|c| c.hash.clone())
        .unwrap_or_default();
    let base_ref = pr
        .destination
        .as_ref()
        .and_then(|d| d.branch.as_ref())
        .map(|b| b.name.clone())
        .unwrap_or_default();
    let url = pr
        .links
        .and_then(|l| l.html)
        .map(|h| h.href)
        .unwrap_or_default();
    Ok(PullRequestDetail {
        number: pr.id,
        title: pr.title,
        state: pr.state.to_ascii_uppercase(),
        url,
        is_draft: false,
        author,
        head_ref,
        base_ref,
        head_oid,
        body: pr.description,
        body_truncated: false,
        additions: 0,
        deletions: 0,
        changed_files: 0,
        mergeable: "UNKNOWN".to_string(),
        merge_state: String::new(),
        review_decision: String::new(),
        ci_status: String::new(),
    })
}

pub fn parse_bitbucket_prs(bytes: &[u8]) -> Result<Vec<ForgePullRequest>, CommandError> {
    let page: BbPage<BbPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|pr| {
            let author = pr
                .author
                .map(|a| {
                    if !a.nickname.is_empty() {
                        a.nickname
                    } else {
                        a.display_name
                    }
                })
                .unwrap_or_default();
            ForgePullRequest {
                number: pr.id,
                title: pr.title,
                state: pr.state.to_ascii_uppercase(),
                head_ref: pr
                    .source
                    .and_then(|s| s.branch)
                    .map(|b| b.name)
                    .unwrap_or_default(),
                base_ref: pr
                    .destination
                    .and_then(|d| d.branch)
                    .map(|b| b.name)
                    .unwrap_or_default(),
                url: pr
                    .links
                    .and_then(|l| l.html)
                    .map(|h| h.href)
                    .unwrap_or_default(),
                is_draft: false,
                ci_status: String::new(),
                created_at: pr.created_on,
                updated_at: pr.updated_on,
                author,
            }
        })
        .collect())
}

pub fn parse_bitbucket_diffstat(bytes: &[u8]) -> Result<Vec<BitbucketDiffStatEntry>, CommandError> {
    let page: BbPage<BbDiffStatRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket diffstat JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|entry| {
            let path = entry
                .new
                .map(|p| p.path)
                .filter(|p| !p.is_empty())
                .or_else(|| entry.old.map(|p| p.path))
                .unwrap_or_default();
            BitbucketDiffStatEntry {
                path,
                status: entry.status,
                lines_added: entry.lines_added,
                lines_removed: entry.lines_removed,
            }
        })
        .collect())
}

pub fn parse_bitbucket_issues(bytes: &[u8]) -> Result<Vec<ForgeIssue>, CommandError> {
    let page: BbPage<BbIssueRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issues JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|issue| {
            let mut labels = Vec::new();
            if !issue.kind.is_empty() {
                labels.push(issue.kind);
            }
            if !issue.priority.is_empty() {
                labels.push(issue.priority);
            }
            let author = issue
                .reporter
                .map(|r| {
                    if !r.nickname.is_empty() {
                        r.nickname
                    } else {
                        r.display_name
                    }
                })
                .unwrap_or_default();
            ForgeIssue {
                number: issue.id,
                title: issue.title,
                state: issue.state.to_ascii_uppercase(),
                url: issue
                    .links
                    .and_then(|l| l.html)
                    .map(|h| h.href)
                    .unwrap_or_default(),
                labels,
                updated_at: issue.updated_on,
                author,
            }
        })
        .collect())
}

pub fn parse_bitbucket_pipelines(bytes: &[u8]) -> Result<Vec<ForgePipelineRun>, CommandError> {
    let page: BbPage<BbPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipelines JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|p| {
            let state_name = p
                .state
                .as_ref()
                .map(|s| s.name.as_str())
                .unwrap_or("UNKNOWN");
            let result_name = p
                .state
                .as_ref()
                .and_then(|s| s.result.as_ref())
                .map(|r| r.name.as_str())
                .unwrap_or("");
            let (status, conclusion) = match (state_name, result_name) {
                ("COMPLETED", "SUCCESSFUL") => ("completed", "success"),
                ("COMPLETED", "FAILED" | "ERROR") => ("completed", "failure"),
                ("COMPLETED", "STOPPED") => ("completed", "cancelled"),
                ("IN_PROGRESS", _) => ("in_progress", ""),
                ("PENDING", _) => ("queued", ""),
                _ => ("completed", "neutral"),
            };
            ForgePipelineRun {
                id: p.build_number,
                name: format!("Build #{}", p.build_number),
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                branch: p
                    .target
                    .as_ref()
                    .map(|t| t.ref_name.clone())
                    .unwrap_or_default(),
                sha: p
                    .target
                    .and_then(|t| t.commit)
                    .map(|c| c.hash)
                    .unwrap_or_default(),
                url: String::new(),
                created_at: p.created_on.clone(),
                updated_at: p.completed_on.unwrap_or(p.created_on),
            }
        })
        .collect())
}

pub fn parse_bitbucket_comment(bytes: &[u8]) -> Result<ForgeNoteReceipt, CommandError> {
    let raw: BbCommentRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket comment JSON: {e}")))?;
    Ok(ForgeNoteReceipt {
        id: raw.id.to_string(),
        url: raw.links.and_then(|l| l.html).map(|h| h.href),
        body: raw.content.map(|c| c.raw).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bitbucket_prs_diffstat_issues_and_comments() {
        let prs = parse_bitbucket_prs(
            br#"{"values":[{
                "id": 12,
                "title": "Add Bitbucket provider",
                "state": "OPEN",
                "source": {"branch": {"name": "feat/bb"}},
                "destination": {"branch": {"name": "main"}},
                "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/12"}},
                "created_on": "2026-02-01T10:00:00Z",
                "updated_on": "2026-02-01T11:00:00Z",
                "author": {"nickname": "linus", "display_name": "Linus"}
            }]}"#,
        )
        .unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 12);
        assert_eq!(prs[0].head_ref, "feat/bb");
        assert_eq!(prs[0].base_ref, "main");
        assert_eq!(prs[0].author, "linus");

        let diffstat = parse_bitbucket_diffstat(
            br#"{"values":[{"status":"modified","lines_added":14,"lines_removed":3,"new":{"path":"src/lib.rs"}}]}"#,
        )
        .unwrap();
        assert_eq!(diffstat.len(), 1);
        assert_eq!(diffstat[0].path, "src/lib.rs");
        assert_eq!(diffstat[0].lines_added, 14);

        let issues = parse_bitbucket_issues(
            br#"{"values":[{"id":5,"title":"Memory leak","state":"new","kind":"bug","priority":"major","updated_on":"2026-02-02T00:00:00Z","reporter":{"nickname":"ada"}}]}"#,
        )
        .unwrap();
        assert_eq!(issues[0].number, 5);
        assert_eq!(issues[0].labels, vec!["bug", "major"]);

        let comment = parse_bitbucket_comment(
            br#"{"id":77,"content":{"raw":"Looks solid"},"links":{"html":{"href":"https://bitbucket.org/acme/app/pull-requests/12#comment-77"}}}"#,
        )
        .unwrap();
        assert_eq!(comment.id, "77");
        assert_eq!(comment.body, "Looks solid");
    }

    #[test]
    fn parses_bitbucket_pr_detail_and_capabilities() {
        let detail = parse_bitbucket_pr_detail(
            br#"{
                "id": 21,
                "title": "feat: bitbucket parity",
                "description": "Adds full lifecycle.",
                "state": "OPEN",
                "source": {"branch": {"name": "feat/bb"}, "commit": {"hash": "abcdef1234567890abcdef1234567890abcdef12"}},
                "destination": {"branch": {"name": "main"}},
                "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/21"}},
                "author": {"nickname": "grace"}
            }"#,
        )
        .unwrap();
        assert_eq!(detail.number, 21);
        assert_eq!(detail.head_ref, "feat/bb");
        assert_eq!(detail.head_oid, "abcdef1234567890abcdef1234567890abcdef12");
        assert_eq!(detail.body, "Adds full lifecycle.");

        let provider = BitbucketProvider::new();
        let caps = provider.capabilities();
        assert!(caps.pr_review);
        assert!(!caps.draft_toggle);
        assert!(caps.pipeline_dispatch);
        assert!(!caps.security_alerts);
        assert_eq!(
            caps.merge_methods,
            vec![
                PrMergeMethod::Merge,
                PrMergeMethod::Squash,
                PrMergeMethod::Rebase
            ]
        );
    }
}
