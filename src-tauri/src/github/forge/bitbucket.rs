//! Bitbucket 2.0 REST provider (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints and OS Keychain
//! (`com.gitpulse.desktop.forge.bitbucket`) with `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, lookup_forge_token, normalize_review_side, validate_https_api_base,
    validate_review_comment_body, validate_review_path, ForgeBatchedReviewInput,
    ForgeInlineCommentInput, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun,
    ForgeProvider, ForgePullRequest, ForgeRepoRef, ForgeReviewCapabilities, ForgeReviewComment,
    ForgeReviewThread,
};
use crate::ipc_error::CommandError;
use base64::Engine;
use http::Method;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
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

    fn review_capabilities(&self) -> ForgeReviewCapabilities {
        ForgeReviewCapabilities {
            supports_inline_comments: true,
            supports_replies: true,
            supports_resolve: false,
            supports_batched_review: false,
        }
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

    fn list_review_threads(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<Vec<ForgeReviewThread>, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::plain("Invalid Bitbucket pull request number"));
        }
        let body = self.get_json(
            repo,
            &format!("pullrequests/{pr_number}/comments?pagelen=100"),
        )?;
        parse_bitbucket_inline_threads(&body)
    }

    fn post_inline_comment(
        &self,
        repo: &ForgeRepoRef,
        input: &ForgeInlineCommentInput,
    ) -> Result<ForgeReviewComment, CommandError> {
        if input.pr_number == 0 {
            return Err(CommandError::plain("Invalid Bitbucket pull request number"));
        }
        let payload = build_bitbucket_inline_comment_payload(input)?;
        let auth = Self::auth_header_value(&repo.host).ok_or_else(|| {
            CommandError::from(
                "Posting a Bitbucket inline comment requires a token in Keychain or BITBUCKET_TOKEN",
            )
        })?;
        let url = Self::repo_endpoint(repo, &format!("pullrequests/{}/comments", input.pr_number))?;
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket inline comment post failed with HTTP {}",
                resp.status
            )));
        }
        parse_bitbucket_inline_comment_response(&resp.body)
    }

    fn set_thread_resolved(
        &self,
        _repo: &ForgeRepoRef,
        _pr_number: u64,
        _thread_id: &str,
        _resolved: bool,
    ) -> Result<bool, CommandError> {
        Err(CommandError::plain(
            "Bitbucket does not support resolving review threads via API.",
        ))
    }

    fn submit_batched_review(
        &self,
        _repo: &ForgeRepoRef,
        _input: &ForgeBatchedReviewInput,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        Err(CommandError::plain(
            "Bitbucket does not support batched pending reviews via API.",
        ))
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
struct BbInlineAnchor {
    #[serde(default)]
    path: String,
    #[serde(default)]
    from: Option<u64>,
    #[serde(default)]
    to: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct BbParentRef {
    id: u64,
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
    #[serde(default)]
    inline: Option<BbInlineAnchor>,
    #[serde(default)]
    parent: Option<BbParentRef>,
    #[serde(default)]
    deleted: bool,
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

pub fn build_bitbucket_inline_comment_payload(
    input: &ForgeInlineCommentInput,
) -> Result<serde_json::Value, CommandError> {
    let body = validate_review_comment_body(&input.body)?;
    let reply_raw = input
        .in_reply_to_id
        .as_deref()
        .or(input.thread_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(parent_str) = reply_raw {
        let parent_id: u64 = parent_str
            .parse()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| CommandError::plain("Invalid Bitbucket parent comment id"))?;
        return Ok(serde_json::json!({
            "content": { "raw": body },
            "parent": { "id": parent_id },
        }));
    }

    let path = validate_review_path(&input.path)?;
    if input.line == 0 {
        return Err(CommandError::plain("Line number must be at least 1"));
    }
    let side = normalize_review_side(&input.side)?;
    let mut inline = serde_json::Map::new();
    inline.insert(
        "path".to_string(),
        serde_json::Value::String(path.to_string()),
    );
    if side == "LEFT" {
        inline.insert("from".to_string(), serde_json::json!(input.line));
    } else {
        inline.insert("to".to_string(), serde_json::json!(input.line));
    }
    Ok(serde_json::json!({
        "content": { "raw": body },
        "inline": serde_json::Value::Object(inline),
    }))
}

pub fn parse_bitbucket_inline_threads(
    bytes: &[u8],
) -> Result<Vec<ForgeReviewThread>, CommandError> {
    let page: BbPage<BbCommentRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket comments JSON: {e}")))?;

    let mut parent_map: HashMap<u64, u64> = HashMap::new();
    for item in &page.values {
        if let Some(ref parent) = item.parent {
            parent_map.insert(item.id, parent.id);
        }
    }

    let resolve_root = |mut id: u64| -> u64 {
        let mut hops = 0usize;
        while let Some(&p) = parent_map.get(&id) {
            if p == id || hops > 64 {
                break;
            }
            id = p;
            hops += 1;
        }
        id
    };

    let mut by_root: BTreeMap<u64, ForgeReviewThread> = BTreeMap::new();
    for item in page.values {
        if item.deleted {
            continue;
        }
        let root_id = resolve_root(item.id);
        let author = item
            .user
            .map(|u| {
                if !u.nickname.is_empty() {
                    u.nickname
                } else {
                    u.display_name
                }
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "ghost".to_string());
        let comment = ForgeReviewComment {
            id: item.id.to_string(),
            author,
            body: item.content.map(|c| c.raw).unwrap_or_default(),
            created_at: item.created_on,
            html_url: item
                .links
                .and_then(|l| l.html)
                .map(|h| h.href)
                .unwrap_or_default(),
            in_reply_to_id: item.parent.as_ref().map(|p| p.id.to_string()),
        };

        if let Some(anchor) = item.inline {
            if anchor.path.is_empty() {
                continue;
            }
            let side = if anchor.from.is_some() && anchor.to.is_none() {
                "LEFT".to_string()
            } else {
                "RIGHT".to_string()
            };
            let line = if side == "LEFT" {
                anchor.from
            } else {
                anchor.to.or(anchor.from)
            };
            let entry = by_root.entry(root_id).or_insert_with(|| ForgeReviewThread {
                id: root_id.to_string(),
                path: anchor.path,
                line,
                original_line: anchor.from.or(anchor.to),
                side,
                is_resolved: false,
                is_outdated: line.is_none(),
                comments: Vec::new(),
            });
            entry.comments.push(comment);
        } else if let Some(entry) = by_root.get_mut(&root_id) {
            entry.comments.push(comment);
        }
    }

    Ok(by_root.into_values().collect())
}

pub fn parse_bitbucket_inline_comment_response(
    bytes: &[u8],
) -> Result<ForgeReviewComment, CommandError> {
    let raw: BbCommentRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket comment JSON: {e}")))?;
    let author = raw
        .user
        .map(|u| {
            if !u.nickname.is_empty() {
                u.nickname
            } else {
                u.display_name
            }
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "you".to_string());
    Ok(ForgeReviewComment {
        id: raw.id.to_string(),
        author,
        body: raw.content.map(|c| c.raw).unwrap_or_default(),
        created_at: raw.created_on,
        html_url: raw
            .links
            .and_then(|l| l.html)
            .map(|h| h.href)
            .unwrap_or_default(),
        in_reply_to_id: raw.parent.map(|p| p.id.to_string()),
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
    fn parses_bitbucket_inline_threads_and_builds_payloads() {
        let threads = parse_bitbucket_inline_threads(
            br#"{"values":[
              {
                "id": 100,
                "content": {"raw": "Prefer slice here"},
                "created_on": "2026-02-03T10:00:00Z",
                "user": {"nickname": "ada", "display_name": "Ada"},
                "inline": {"path": "src/lib.rs", "to": 31},
                "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/12#comment-100"}}
              },
              {
                "id": 101,
                "content": {"raw": "Updated!"},
                "created_on": "2026-02-03T10:05:00Z",
                "user": {"nickname": "linus", "display_name": "Linus"},
                "parent": {"id": 100},
                "links": {"html": {"href": "https://bitbucket.org/acme/app/pull-requests/12#comment-101"}}
              },
              {
                "id": 102,
                "content": {"raw": "Top-level PR note"},
                "created_on": "2026-02-03T10:06:00Z",
                "user": {"nickname": "grace"}
              }
            ]}"#,
        )
        .unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].id, "100");
        assert_eq!(threads[0].path, "src/lib.rs");
        assert_eq!(threads[0].line, Some(31));
        assert_eq!(threads[0].side, "RIGHT");
        assert!(!threads[0].is_resolved);
        assert_eq!(threads[0].comments.len(), 2);
        assert_eq!(
            threads[0].comments[1].in_reply_to_id.as_deref(),
            Some("100")
        );

        let new_payload = build_bitbucket_inline_comment_payload(&ForgeInlineCommentInput {
            pr_number: 12,
            path: "src/lib.rs".to_string(),
            line: 14,
            side: "LEFT".to_string(),
            body: "Why removed?".to_string(),
            commit_id: None,
            in_reply_to_id: None,
            thread_id: None,
        })
        .unwrap();
        assert_eq!(new_payload["content"]["raw"], "Why removed?");
        assert_eq!(new_payload["inline"]["path"], "src/lib.rs");
        assert_eq!(new_payload["inline"]["from"], 14);
        assert!(new_payload["inline"].get("to").is_none());

        let reply_payload = build_bitbucket_inline_comment_payload(&ForgeInlineCommentInput {
            pr_number: 12,
            path: String::new(),
            line: 0,
            side: String::new(),
            body: "Good catch".to_string(),
            commit_id: None,
            in_reply_to_id: Some("100".to_string()),
            thread_id: None,
        })
        .unwrap();
        assert_eq!(reply_payload["parent"]["id"], 100);

        let caps = BitbucketProvider::new().review_capabilities();
        assert!(caps.supports_inline_comments);
        assert!(caps.supports_replies);
        assert!(!caps.supports_resolve);
        assert!(!caps.supports_batched_review);
    }
}
