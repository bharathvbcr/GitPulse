//! Bitbucket Cloud 2.0 & Bitbucket Server / Data Center 1.0 REST provider
//! (Pull Requests, Diffstat, Comments, Issues, Pipelines).
//!
//! Uses SSRF-validated `https://api.bitbucket.org/2.0` endpoints for Bitbucket Cloud
//! and `https://<host[:port]>/rest/api/1.0/projects/<owner>/repos/<name>` for self-hosted
//! Bitbucket Server / Data Center, with OS Keychain (`com.gitpulse.desktop.forge.bitbucket`)
//! and `BITBUCKET_TOKEN` / `BITBUCKET_APP_PASSWORD` fallback.

use super::{
    forge_http_request, lookup_forge_token, validate_https_api_base, ForgeIssue, ForgeKind,
    ForgeNoteReceipt, ForgePipelineRun, ForgeProvider, ForgePullRequest, ForgeRepoRef,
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

    /// True when the repository is hosted on Bitbucket Cloud (`bitbucket.org` / `*.bitbucket.org`
    /// without a custom port). Self-hosted domains route to Bitbucket Server / Data Center REST 1.0.
    pub fn is_cloud(repo: &ForgeRepoRef) -> bool {
        let h = repo.host.trim().to_ascii_lowercase();
        repo.port.is_none() && (h == "bitbucket.org" || h.ends_with(".bitbucket.org"))
    }

    pub fn repo_endpoint(repo: &ForgeRepoRef, suffix: &str) -> Result<Url, CommandError> {
        let raw = if Self::is_cloud(repo) {
            format!(
                "https://api.bitbucket.org/2.0/repositories/{}/{}/{suffix}",
                repo.owner, repo.name
            )
        } else {
            format!(
                "https://{}/rest/api/1.0/projects/{}/repos/{}/{suffix}",
                repo.authority(),
                repo.owner,
                repo.name
            )
        };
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
        if Self::is_cloud(repo) {
            let body =
                self.get_json(repo, &format!("pullrequests/{pr_id}/diffstat?pagelen=100"))?;
            parse_bitbucket_diffstat(&body)
        } else {
            let body = self.get_json(repo, &format!("pull-requests/{pr_id}/changes?limit=100"))?;
            parse_bitbucket_server_diffstat(&body)
        }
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
        if Self::is_cloud(repo) {
            let body = self.get_json(repo, "pullrequests?state=OPEN&pagelen=30")?;
            parse_bitbucket_prs(&body)
        } else {
            let body = self.get_json(repo, "pull-requests?state=OPEN&limit=30")?;
            parse_bitbucket_server_prs(&body, repo)
        }
    }

    fn list_pipelines(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        if !Self::is_cloud(repo) {
            return Ok(Vec::new());
        }
        let body = self.get_json(repo, "pipelines/?pagelen=20&sort=-created_on")?;
        parse_bitbucket_pipelines(&body)
    }

    fn list_issues(&self, repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        if !Self::is_cloud(repo) {
            return Ok(Vec::new());
        }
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
        let is_cloud = Self::is_cloud(repo);
        let suffix = if is_cloud {
            format!("pullrequests/{pr_number}/comments")
        } else {
            format!("pull-requests/{pr_number}/comments")
        };
        let url = Self::repo_endpoint(repo, &suffix)?;
        let payload = if is_cloud {
            serde_json::json!({ "content": { "raw": trimmed } })
        } else {
            serde_json::json!({ "text": trimmed })
        };
        let headers = [("Authorization", auth.as_str(), true)];
        let resp = forge_http_request(Method::POST, url, &headers, Some(&payload))?;
        if !(200..300).contains(&resp.status) {
            return Err(CommandError::from(format!(
                "Bitbucket comment post failed with HTTP {}",
                resp.status
            )));
        }
        if is_cloud {
            parse_bitbucket_comment(&resp.body)
        } else {
            parse_bitbucket_server_comment(&resp.body)
        }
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

#[derive(Debug, Deserialize)]
struct BbServerRef {
    #[serde(default, rename = "displayId")]
    display_id: String,
    #[serde(default)]
    id: String,
}

#[derive(Debug, Deserialize)]
struct BbServerUser {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "displayName")]
    display_name: String,
}

#[derive(Debug, Deserialize)]
struct BbServerAuthor {
    #[serde(default)]
    user: Option<BbServerUser>,
}

#[derive(Debug, Deserialize)]
struct BbServerLinks {
    #[serde(default, rename = "self")]
    self_links: Vec<BbHref>,
}

#[derive(Debug, Deserialize)]
struct BbServerPrRaw {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default, rename = "fromRef")]
    from_ref: Option<BbServerRef>,
    #[serde(default, rename = "toRef")]
    to_ref: Option<BbServerRef>,
    #[serde(default)]
    author: Option<BbServerAuthor>,
    #[serde(default, rename = "createdDate")]
    created_date: Option<i64>,
    #[serde(default, rename = "updatedDate")]
    updated_date: Option<i64>,
    #[serde(default)]
    links: Option<BbServerLinks>,
}

#[derive(Debug, Deserialize)]
struct BbServerCommentRaw {
    id: u64,
    #[serde(default)]
    text: String,
}

#[derive(Debug, Deserialize)]
struct BbServerChangePath {
    #[serde(default, rename = "toString")]
    to_string: String,
}

#[derive(Debug, Deserialize)]
struct BbServerChangeRaw {
    #[serde(default)]
    path: Option<BbServerChangePath>,
    #[serde(default, rename = "type")]
    change_type: String,
}

fn format_epoch_millis(ms: Option<i64>) -> String {
    let Some(ms) = ms else {
        return String::new();
    };
    if ms < 0 {
        return String::new();
    }
    let secs = ms / 1000;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    // Howard Hinnant's civil_from_days algorithm (UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Parses Bitbucket Server / Data Center REST 1.0 pull request listings.
pub fn parse_bitbucket_server_prs(
    bytes: &[u8],
    repo: &ForgeRepoRef,
) -> Result<Vec<ForgePullRequest>, CommandError> {
    let page: BbPage<BbServerPrRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket Server PR JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|pr| {
            let author = pr
                .author
                .and_then(|a| a.user)
                .map(|u| {
                    if !u.slug.is_empty() {
                        u.slug
                    } else if !u.name.is_empty() {
                        u.name
                    } else {
                        u.display_name
                    }
                })
                .unwrap_or_default();
            let head_ref = pr
                .from_ref
                .map(|r| {
                    if !r.display_id.is_empty() {
                        r.display_id
                    } else {
                        r.id
                    }
                })
                .unwrap_or_default();
            let base_ref = pr
                .to_ref
                .map(|r| {
                    if !r.display_id.is_empty() {
                        r.display_id
                    } else {
                        r.id
                    }
                })
                .unwrap_or_default();
            let url = pr
                .links
                .and_then(|l| l.self_links.into_iter().next())
                .map(|h| h.href)
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "https://{}/projects/{}/repos/{}/pull-requests/{}",
                        repo.authority(),
                        repo.owner,
                        repo.name,
                        pr.id
                    )
                });
            ForgePullRequest {
                number: pr.id,
                title: pr.title,
                state: pr.state.to_ascii_uppercase(),
                head_ref,
                base_ref,
                url,
                is_draft: false,
                ci_status: String::new(),
                created_at: format_epoch_millis(pr.created_date),
                updated_at: format_epoch_millis(pr.updated_date),
                author,
            }
        })
        .collect())
}

/// Parses Bitbucket Server / Data Center REST 1.0 PR comment responses.
pub fn parse_bitbucket_server_comment(bytes: &[u8]) -> Result<ForgeNoteReceipt, CommandError> {
    let raw: BbServerCommentRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket Server comment JSON: {e}")))?;
    Ok(ForgeNoteReceipt {
        id: raw.id.to_string(),
        url: None,
        body: raw.text,
    })
}

/// Parses Bitbucket Server / Data Center REST 1.0 PR changes responses.
pub fn parse_bitbucket_server_diffstat(
    bytes: &[u8],
) -> Result<Vec<BitbucketDiffStatEntry>, CommandError> {
    let page: BbPage<BbServerChangeRaw> = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid Bitbucket Server changes JSON: {e}")))?;
    Ok(page
        .values
        .into_iter()
        .map(|entry| BitbucketDiffStatEntry {
            path: entry.path.map(|p| p.to_string).unwrap_or_default(),
            status: entry.change_type.to_ascii_lowercase(),
            lines_added: 0,
            lines_removed: 0,
        })
        .collect())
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
    fn routes_cloud_to_v2_and_server_to_rest_1_0_with_custom_port() {
        let cloud = ForgeRepoRef {
            kind: ForgeKind::Bitbucket,
            host: "bitbucket.org".to_string(),
            port: None,
            owner: "acme".to_string(),
            name: "web".to_string(),
            full_path: "acme/web".to_string(),
        };
        assert!(BitbucketProvider::is_cloud(&cloud));
        let cloud_url = BitbucketProvider::repo_endpoint(&cloud, "pullrequests").unwrap();
        assert_eq!(
            cloud_url.as_str(),
            "https://api.bitbucket.org/2.0/repositories/acme/web/pullrequests"
        );

        let server = ForgeRepoRef {
            kind: ForgeKind::Bitbucket,
            host: "bitbucket.corp.example".to_string(),
            port: Some(8443),
            owner: "ENG".to_string(),
            name: "core".to_string(),
            full_path: "ENG/core".to_string(),
        };
        assert!(!BitbucketProvider::is_cloud(&server));
        let server_url = BitbucketProvider::repo_endpoint(&server, "pull-requests").unwrap();
        assert_eq!(
            server_url.as_str(),
            "https://bitbucket.corp.example:8443/rest/api/1.0/projects/ENG/repos/core/pull-requests"
        );
        assert!(!server_url.as_str().contains("api.bitbucket.org"));

        // Issues and pipelines on Bitbucket Server return empty without calling api.bitbucket.org.
        let provider = BitbucketProvider::new();
        assert!(provider.list_issues(&server).unwrap().is_empty());
        assert!(provider.list_pipelines(&server).unwrap().is_empty());
    }

    #[test]
    fn parses_bitbucket_server_prs_comments_and_changes() {
        let server = ForgeRepoRef {
            kind: ForgeKind::Bitbucket,
            host: "bb.corp.example".to_string(),
            port: Some(8443),
            owner: "PLAT".to_string(),
            name: "api".to_string(),
            full_path: "PLAT/api".to_string(),
        };
        let prs = parse_bitbucket_server_prs(
            br#"{"values":[{
                "id": 42,
                "title": "Support Bitbucket Server",
                "state": "OPEN",
                "fromRef": {"displayId": "feat/bb-server", "id": "refs/heads/feat/bb-server"},
                "toRef": {"displayId": "main", "id": "refs/heads/main"},
                "author": {"user": {"slug": "jdoe", "displayName": "Jane Doe"}},
                "createdDate": 1706745600000,
                "updatedDate": 1706749200000,
                "links": {"self": [{"href": "https://bb.corp.example:8443/projects/PLAT/repos/api/pull-requests/42"}]}
            }]}"#,
            &server,
        )
        .unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 42);
        assert_eq!(prs[0].head_ref, "feat/bb-server");
        assert_eq!(prs[0].base_ref, "main");
        assert_eq!(prs[0].author, "jdoe");
        assert_eq!(
            prs[0].url,
            "https://bb.corp.example:8443/projects/PLAT/repos/api/pull-requests/42"
        );

        let comment = parse_bitbucket_server_comment(br#"{"id": 99, "text": "Ship it"}"#).unwrap();
        assert_eq!(comment.id, "99");
        assert_eq!(comment.body, "Ship it");

        let changes = parse_bitbucket_server_diffstat(
            br#"{"values":[{"path":{"toString":"src/main.rs"},"type":"MODIFY"}]}"#,
        )
        .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "src/main.rs");
        assert_eq!(changes[0].status, "modify");
    }
}
