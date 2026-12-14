//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, lookup_forge_token, paginate_body, validate_https_api_base, ForgeBodyPage,
    ForgeCheckLog, ForgeCheckRun, ForgeCheckSummary, ForgeConversationItem, ForgeFileStat,
    ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun, ForgePrDetail, ForgeProvider,
    ForgePullRequest, ForgeRepoRef, FORGE_BODY_PAGE_BYTES,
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
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Posting a Bitbucket comment requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{pr_number}/comments"))?;
        let payload = serde_json::json!({ "content": { "raw": trimmed } });
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket comment post failed with HTTP {}",
                resp.status
            )));
        }
        parse_bitbucket_comment(&resp.body)
    }

    fn get_pr_detail(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<ForgePrDetail, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request id"));
        }
        let pr_bytes = self.get_json(repo, &format!("pullrequests/{pr_number}"))?;
        let pr = parse_bitbucket_pr_single(&pr_bytes)?;
        let checks = self.list_pr_checks(repo, pr_number).unwrap_or_default();
        let conversation = self
            .get_json(
                repo,
                &format!("pullrequests/{pr_number}/comments?pagelen=50"),
            )
            .ok()
            .and_then(|bytes| parse_bitbucket_comments_list(&bytes).ok())
            .unwrap_or_default();
        let diffstat = self.fetch_pr_diffstat(repo, pr_number).unwrap_or_default();
        let files: Vec<ForgeFileStat> = diffstat
            .into_iter()
            .map(|entry| ForgeFileStat {
                path: entry.path,
                status: entry.status.to_ascii_lowercase(),
                additions: entry.lines_added,
                deletions: entry.lines_removed,
            })
            .collect();
        Ok(build_bitbucket_pr_detail(pr, checks, conversation, files))
    }

    fn get_pr_body_page(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        offset: usize,
    ) -> Result<ForgeBodyPage, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request id"));
        }
        let pr_bytes = self.get_json(repo, &format!("pullrequests/{pr_number}"))?;
        let pr = parse_bitbucket_pr_single(&pr_bytes)?;
        Ok(paginate_body(
            &pr.description,
            offset,
            FORGE_BODY_PAGE_BYTES,
        ))
    }

    fn list_pr_checks(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<Vec<ForgeCheckRun>, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::from("Invalid Bitbucket pull request id"));
        }
        let bytes = self.get_json(
            repo,
            &format!("pullrequests/{pr_number}/statuses?pagelen=50"),
        )?;
        parse_bitbucket_pr_statuses(&bytes)
    }

    fn get_check_log(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
        check_id: &str,
    ) -> Result<ForgeCheckLog, CommandError> {
        let web_url = self
            .list_pr_checks(repo, pr_number)
            .ok()
            .and_then(|checks| checks.into_iter().find(|c| c.id == check_id).map(|c| c.url))
            .filter(|u| !u.is_empty());
        Ok(ForgeCheckLog {
            check_id: check_id.to_string(),
            available: false,
            log: String::new(),
            truncated: false,
            unavailable_reason: Some(
                "Bitbucket commit statuses link to external build systems and do not expose inline job logs."
                    .to_string(),
            ),
            web_url,
        })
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
struct BbCommitRef {
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Deserialize)]
struct BbEndpoint {
    #[serde(default)]
    branch: Option<BbBranch>,
    #[serde(default)]
    commit: Option<BbCommitRef>,
}

#[derive(Debug, Deserialize)]
struct BbParticipant {
    #[serde(default)]
    approved: bool,
    #[serde(default)]
    state: Option<String>,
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
    #[serde(default)]
    participants: Vec<BbParticipant>,
}

#[derive(Debug, Deserialize)]
struct BbStatusRaw {
    #[serde(default)]
    key: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    url: String,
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
    #[serde(default)]
    created_on: String,
    #[serde(default)]
    user: Option<BbAuthor>,
}

fn bitbucket_review_decision(participants: &[BbParticipant]) -> String {
    if participants.iter().any(|p| {
        p.state
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("changes_requested"))
    }) {
        "CHANGES_REQUESTED".to_string()
    } else if participants.iter().any(|p| {
        p.approved
            || p.state
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("approved"))
    }) {
        "APPROVED".to_string()
    } else {
        String::new()
    }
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
            let review_decision = bitbucket_review_decision(&pr.participants);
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
                ci_status: "unknown".to_string(),
                created_at: pr.created_on,
                updated_at: pr.updated_on,
                author,
                labels: Vec::new(),
                review_decision,
                first_review_at: String::new(),
                additions: 0,
                deletions: 0,
                changed_files: 0,
                check_summary: ForgeCheckSummary::default(),
            }
        })
        .collect())
}

fn parse_bitbucket_pr_single(bytes: &[u8]) -> Result<BbPrRaw, CommandError> {
    serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket PR detail JSON: {e}")))
}

pub fn parse_bitbucket_pr_statuses(bytes: &[u8]) -> Result<Vec<ForgeCheckRun>, CommandError> {
    let page: BbPage<BbStatusRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket statuses JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .enumerate()
        .map(|(idx, st)| {
            let (status, conclusion) = match st.state.to_ascii_uppercase().as_str() {
                "SUCCESSFUL" => ("completed", "success"),
                "FAILED" => ("completed", "failure"),
                "STOPPED" => ("completed", "cancelled"),
                "INPROGRESS" => ("in_progress", ""),
                _ => ("completed", "neutral"),
            };
            let id = if !st.key.is_empty() {
                st.key
            } else {
                format!("status-{idx}")
            };
            let name = if !st.name.is_empty() {
                st.name
            } else {
                id.clone()
            };
            ForgeCheckRun {
                id,
                name,
                status: status.to_string(),
                conclusion: conclusion.to_string(),
                url: st.url,
                job_id: None,
                run_id: None,
                log_available: false,
            }
        })
        .collect())
}

pub fn parse_bitbucket_comments_list(
    bytes: &[u8],
) -> Result<Vec<ForgeConversationItem>, CommandError> {
    let page: BbPage<BbCommentRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket comments JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|c| {
            let author = c
                .user
                .map(|u| {
                    if !u.nickname.is_empty() {
                        u.nickname
                    } else {
                        u.display_name
                    }
                })
                .unwrap_or_default();
            ForgeConversationItem {
                id: c.id.to_string(),
                author,
                body: c.content.map(|x| x.raw).unwrap_or_default(),
                created_at: c.created_on,
                kind: "comment".to_string(),
                state: String::new(),
                url: c
                    .links
                    .and_then(|l| l.html)
                    .map(|h| h.href)
                    .unwrap_or_default(),
            }
        })
        .collect())
}

fn build_bitbucket_pr_detail(
    pr: BbPrRaw,
    checks: Vec<ForgeCheckRun>,
    conversation: Vec<ForgeConversationItem>,
    files: Vec<ForgeFileStat>,
) -> ForgePrDetail {
    let page = paginate_body(&pr.description, 0, FORGE_BODY_PAGE_BYTES);
    let (check_summary, ci_status) = ForgeCheckSummary::from_checks(&checks);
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
    let additions: u64 = files.iter().map(|f| f.additions).sum();
    let deletions: u64 = files.iter().map(|f| f.deletions).sum();
    let changed_files = files.len() as u64;
    let review_decision = bitbucket_review_decision(&pr.participants);
    ForgePrDetail {
        number: pr.id,
        title: pr.title,
        state: pr.state.to_ascii_uppercase(),
        url: pr
            .links
            .and_then(|l| l.html)
            .map(|h| h.href)
            .unwrap_or_default(),
        is_draft: false,
        author,
        head_ref,
        base_ref,
        head_oid,
        body: page.body,
        body_truncated: page.has_more,
        body_total_bytes: page.total_bytes,
        body_next_offset: page.next_offset,
        additions,
        deletions,
        changed_files,
        mergeable: "UNKNOWN".to_string(),
        merge_state: String::new(),
        review_decision,
        ci_status,
        labels: Vec::new(),
        check_summary,
        checks,
        conversation,
        files,
    }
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

        let statuses = parse_bitbucket_pr_statuses(
            br#"{"values":[
                {"key":"ci/test","name":"Unit tests","state":"FAILED","url":"https://ci.example.com/1"},
                {"key":"ci/lint","name":"Lint","state":"SUCCESSFUL","url":"https://ci.example.com/2"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(statuses.len(), 2);
        let (summary, ci) = ForgeCheckSummary::from_checks(&statuses);
        assert_eq!(ci, "failure");
        assert_eq!(summary.total, 2);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.passed, 1);

        let comments = parse_bitbucket_comments_list(
            br#"{"values":[{"id":88,"content":{"raw":"Please add a test"},"created_on":"2026-02-02T01:00:00Z","user":{"nickname":"grace"}}]}"#,
        )
        .unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].author, "grace");
        assert_eq!(comments[0].body, "Please add a test");
    }
}
