//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_auth_guidance, forge_http_request, lookup_forge_token, validate_https_api_base,
    ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest,
    ForgeRepoRef,
};
use crate::github::actions::WorkflowInfo;
use crate::github::{
    parse_pr_diff, sanitize_gh_body, sanitize_gh_title, PrMergeMethod, PrReviewVerdict,
    PullRequestDetail, PullRequestDiff, PR_BODY_DISPLAY_BYTES,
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

    fn get_json(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<Vec<u8>, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = Vec::new();
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(forge_auth_guidance(
                ForgeKind::Bitbucket,
                &repo.host,
                Some(resp.status),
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

    fn get_text(&self, repo: &ForgeRepoRef, suffix: &str) -> Result<String, CommandError> {
        let url = Self::repo_endpoint(repo, suffix)?;
        let auth = Self::auth_header_value(&repo.host);
        let mut headers = vec![("Accept", "text/plain, */*", false)];
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str(), true));
        }
        let resp = forge_http_request(Method::GET, url, &headers, None)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(forge_auth_guidance(
                ForgeKind::Bitbucket,
                &repo.host,
                Some(resp.status),
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket API returned HTTP {} for {}",
                resp.status,
                repo.slug()
            )));
        }
        Ok(String::from_utf8_lossy(&resp.body).into_owned())
    }

    fn send_authed(
        &self,
        method: Method,
        repo: &ForgeRepoRef,
        suffix: &str,
        json_body: Option<&serde_json::Value>,
        action_label: &str,
    ) -> Result<Vec<u8>, CommandError> {
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(forge_auth_guidance(ForgeKind::Bitbucket, &repo.host, None))
        })?;
        let url = Self::repo_endpoint(repo, suffix)?;
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(method, url, &headers, json_body)?;
        if resp.status == 401 || resp.status == 403 {
            return Err(CommandError::from(forge_auth_guidance(
                ForgeKind::Bitbucket,
                &repo.host,
                Some(resp.status),
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket {action_label} failed with HTTP {}",
                resp.status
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
        let resp = self.send_authed(
            Method::POST,
            repo,
            &format!("pullrequests/{pr_number}/comments"),
            Some(&payload),
            "comment post",
        )?;
        parse_bitbucket_comment(&resp)
    }

    fn get_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDetail, CommandError> {
        let body = self.get_json(repo, &format!("pullrequests/{number}"))?;
        let diffstat = self.fetch_pr_diffstat(repo, number).ok();
        parse_bitbucket_pr_detail(&body, diffstat.as_deref())
    }

    fn get_pull_request_diff(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
    ) -> Result<PullRequestDiff, CommandError> {
        let raw = self.get_text(repo, &format!("pullrequests/{number}/diff"))?;
        Ok(parse_pr_diff(number, &raw))
    }

    fn create_pull_request(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        head_branch: &str,
        base_branch: &str,
        draft: bool,
    ) -> Result<String, CommandError> {
        let payload = serde_json::json!({
            "title": title.trim(),
            "description": body,
            "source": { "branch": { "name": head_branch } },
            "destination": { "branch": { "name": base_branch } },
            "draft": draft,
        });
        let resp = self.send_authed(
            Method::POST,
            repo,
            "pullrequests",
            Some(&payload),
            "pull request creation",
        )?;
        parse_bitbucket_created_pr(&resp)
    }

    fn review_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        verdict: PrReviewVerdict,
        body: &str,
    ) -> Result<String, CommandError> {
        match verdict {
            PrReviewVerdict::Approve => {
                self.send_authed(
                    Method::POST,
                    repo,
                    &format!("pullrequests/{number}/approve"),
                    None,
                    "pull request approval",
                )?;
                if !body.trim().is_empty() {
                    let _ = self.post_note(repo, number, body)?;
                }
                Ok(format!("Approved Pull Request #{number}."))
            }
            PrReviewVerdict::RequestChanges => {
                self.send_authed(
                    Method::POST,
                    repo,
                    &format!("pullrequests/{number}/request-changes"),
                    None,
                    "change request",
                )?;
                if !body.trim().is_empty() {
                    let _ = self.post_note(repo, number, body)?;
                }
                Ok(format!("Requested changes on Pull Request #{number}."))
            }
            PrReviewVerdict::Comment => {
                let receipt = self.post_note(repo, number, body)?;
                Ok(receipt
                    .url
                    .unwrap_or_else(|| format!("Commented on Pull Request #{number}.")))
            }
        }
    }

    fn merge_pull_request(
        &self,
        repo: &ForgeRepoRef,
        number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        head_oid: &str,
    ) -> Result<String, CommandError> {
        let current = self.get_pull_request(repo, number)?;
        if !bitbucket_head_matches(&current.head_oid, head_oid) {
            return Err(CommandError::from(format!(
                "Bitbucket pull request #{number} head commit changed (expected {head_oid}, found {}). Refresh and review before merging.",
                current.head_oid
            )));
        }
        let merge_strategy = match method {
            PrMergeMethod::Merge => "merge_commit",
            PrMergeMethod::Squash => "squash",
            PrMergeMethod::Rebase => "fast_forward",
        };
        let payload = serde_json::json!({
            "merge_strategy": merge_strategy,
            "close_source_branch": delete_branch,
        });
        let resp = self.send_authed(
            Method::POST,
            repo,
            &format!("pullrequests/{number}/merge"),
            Some(&payload),
            "pull request merge",
        )?;
        let merged = parse_bitbucket_created_pr(&resp).unwrap_or_else(|_| format!("#{number}"));
        Ok(format!("Merged {merged}."))
    }

    fn create_issue(
        &self,
        repo: &ForgeRepoRef,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<String, CommandError> {
        let mut payload = serde_json::json!({
            "title": title.trim(),
            "content": { "raw": body },
        });
        if let Some(kind) =
            labels
                .iter()
                .find_map(|label| match label.trim().to_ascii_lowercase().as_str() {
                    "bug" | "enhancement" | "proposal" | "task" => {
                        Some(label.trim().to_ascii_lowercase())
                    }
                    _ => None,
                })
        {
            payload["kind"] = serde_json::Value::String(kind);
        }
        let resp = self.send_authed(
            Method::POST,
            repo,
            "issues",
            Some(&payload),
            "issue creation",
        )?;
        parse_bitbucket_created_issue(&resp)
    }

    fn list_workflows(&self, _repo: &ForgeRepoRef) -> Result<Vec<WorkflowInfo>, CommandError> {
        Ok(vec![WorkflowInfo {
            id: 1,
            name: "Bitbucket Pipelines".to_string(),
            path: "bitbucket-pipelines.yml".to_string(),
            state: "active".to_string(),
        }])
    }

    fn trigger_pipeline(
        &self,
        repo: &ForgeRepoRef,
        _workflow: &str,
        git_ref: &str,
    ) -> Result<String, CommandError> {
        let payload = serde_json::json!({
            "target": {
                "ref_type": "branch",
                "type": "pipeline_ref_target",
                "ref_name": git_ref,
            }
        });
        let resp = self.send_authed(
            Method::POST,
            repo,
            "pipelines/",
            Some(&payload),
            "pipeline trigger",
        )?;
        parse_bitbucket_triggered_pipeline(&resp, git_ref)
    }

    fn retry_pipeline(&self, _repo: &ForgeRepoRef, _run_id: u64) -> Result<String, CommandError> {
        Err(CommandError::from(
            "Bitbucket Pipelines does not support retrying an existing run; trigger a new pipeline instead.",
        ))
    }

    fn cancel_pipeline(&self, repo: &ForgeRepoRef, run_id: u64) -> Result<String, CommandError> {
        let list_body = self.get_json(repo, "pipelines/?pagelen=20&sort=-created_on")?;
        let uuid = parse_bitbucket_pipeline_uuid_for_build(&list_body, run_id)?;
        let encoded_uuid = uuid.replace('{', "%7B").replace('}', "%7D");
        self.send_authed(
            Method::POST,
            repo,
            &format!("pipelines/{encoded_uuid}/stopPipeline"),
            None,
            "pipeline cancel",
        )?;
        Ok(format!("Canceled Bitbucket pipeline #{run_id}."))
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
    state: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    draft: bool,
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

pub fn parse_bitbucket_pr_detail(
    bytes: &[u8],
    diffstat: Option<&[BitbucketDiffStatEntry]>,
) -> Result<PullRequestDetail, CommandError> {
    let pr: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR detail JSON: {e}")))?;
    let clean_body = sanitize_gh_body(&pr.description);
    let body_truncated = clean_body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while cut > 0 && !clean_body.is_char_boundary(cut) {
            cut -= 1;
        }
        clean_body[..cut].to_string()
    } else {
        clean_body
    };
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
    let (additions, deletions, changed_files) = match diffstat {
        Some(entries) => (
            entries.iter().map(|e| e.lines_added).sum(),
            entries.iter().map(|e| e.lines_removed).sum(),
            entries.len() as u64,
        ),
        None => (0, 0, 0),
    };
    let state = pr.state.to_ascii_uppercase();
    let mergeable = if state == "OPEN" {
        "MERGEABLE".to_string()
    } else {
        "UNKNOWN".to_string()
    };
    Ok(PullRequestDetail {
        number: pr.id,
        title: sanitize_gh_title(&pr.title),
        state,
        url: pr
            .links
            .and_then(|l| l.html)
            .map(|h| h.href)
            .unwrap_or_default(),
        is_draft: pr.draft,
        author,
        head_ref,
        base_ref,
        head_oid,
        body,
        body_truncated,
        additions,
        deletions,
        changed_files,
        mergeable,
        merge_state: "UNKNOWN".to_string(),
        review_decision: String::new(),
        ci_status: "unknown".to_string(),
    })
}

pub fn parse_bitbucket_created_pr(bytes: &[u8]) -> Result<String, CommandError> {
    let raw: BbPrRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR response JSON: {e}")))?;
    Ok(raw
        .links
        .and_then(|l| l.html)
        .map(|h| h.href)
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| format!("#{}", raw.id)))
}

pub fn parse_bitbucket_created_issue(bytes: &[u8]) -> Result<String, CommandError> {
    let raw: BbIssueRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket issue response JSON: {e}")))?;
    Ok(raw
        .links
        .and_then(|l| l.html)
        .map(|h| h.href)
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| format!("#{}", raw.id)))
}

pub fn parse_bitbucket_triggered_pipeline(
    bytes: &[u8],
    git_ref: &str,
) -> Result<String, CommandError> {
    let raw: BbPipelineRaw = serde_json::from_slice(bytes).map_err(|e| {
        CommandError::from(format!("Invalid Bitbucket pipeline response JSON: {e}"))
    })?;
    if raw.build_number > 0 {
        Ok(format!(
            "Triggered Bitbucket pipeline #{} on {git_ref}.",
            raw.build_number
        ))
    } else {
        Ok(format!("Triggered Bitbucket pipeline on {git_ref}."))
    }
}

pub fn parse_bitbucket_pipeline_uuid_for_build(
    bytes: &[u8],
    build_number: u64,
) -> Result<String, CommandError> {
    let page: BbPage<BbPipelineRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket pipelines JSON: {e}")))?;
    page.values
        .into_iter()
        .find(|p| p.build_number == build_number && !p.uuid.trim().is_empty())
        .map(|p| p.uuid)
        .ok_or_else(|| {
            CommandError::from(format!(
                "Could not locate Bitbucket pipeline UUID for build #{build_number}"
            ))
        })
}

/// Checks whether Bitbucket's reported head commit matches the reviewed `expected_oid`.
/// Bitbucket Cloud often returns 12-character hashes on PR endpoints, so a case-insensitive
/// prefix match (at least 7 hex chars) is accepted when both sides are hex SHAs.
pub fn bitbucket_head_matches(actual_oid: &str, expected_oid: &str) -> bool {
    let actual = actual_oid.trim().to_ascii_lowercase();
    let expected = expected_oid.trim().to_ascii_lowercase();
    if actual.len() < 7
        || expected.len() < 7
        || !actual.chars().all(|c| c.is_ascii_hexdigit())
        || !expected.chars().all(|c| c.is_ascii_hexdigit())
    {
        return false;
    }
    actual.starts_with(&expected) || expected.starts_with(&actual)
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
    fn parses_bitbucket_pr_detail_head_sha_and_pipeline_uuid() {
        let diffstat = parse_bitbucket_diffstat(
            br#"{"values":[{"status":"modified","lines_added":10,"lines_removed":2,"new":{"path":"src/main.rs"}}]}"#,
        )
        .unwrap();
        let detail = parse_bitbucket_pr_detail(
            br#"{
                "id": 21,
                "title": "Fix Bitbucket pipeline cancel",
                "state": "OPEN",
                "description": "Resolves UUID before stopPipeline.",
                "draft": false,
                "source": {"branch": {"name": "fix/bb-ci"}, "commit": {"hash": "1234567890ab"}},
                "destination": {"branch": {"name": "main"}},
                "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/21"}},
                "author": {"nickname": "grace"}
            }"#,
            Some(&diffstat),
        )
        .unwrap();
        assert_eq!(detail.number, 21);
        assert_eq!(detail.head_oid, "1234567890ab");
        assert_eq!(detail.additions, 10);
        assert_eq!(detail.deletions, 2);
        assert_eq!(detail.changed_files, 1);

        assert!(bitbucket_head_matches(
            "1234567890ab",
            "1234567890abcdef1234567890abcdef12345678"
        ));
        assert!(!bitbucket_head_matches("abcdef123456", "999999999999"));

        let uuid = parse_bitbucket_pipeline_uuid_for_build(
            br#"{"values":[{"uuid":"{abc-123}","build_number":44,"state":{"name":"IN_PROGRESS"}}]}"#,
            44,
        )
        .unwrap();
        assert_eq!(uuid, "{abc-123}");

        let guidance = forge_auth_guidance(ForgeKind::Bitbucket, "bitbucket.org", Some(403));
        assert!(guidance.contains(BITBUCKET_KEYCHAIN_SERVICE));
        assert!(guidance.contains("BITBUCKET_TOKEN"));
        assert!(guidance.contains("403"));
    }
}
