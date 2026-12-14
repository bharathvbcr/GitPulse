//! GitHub [`ForgeProvider`] implementation backed by `gh api` through `run_gh_in`
//! (`LockedSpawn` + `procguard`), supporting GraphQL `reviewThreads` with REST
//! fallback, `resolveReviewThread` / `unresolveReviewThread` mutations, and
//! batched `pulls/{number}/reviews` submission.

use super::{
    normalize_review_event, normalize_review_side, validate_review_comment_body,
    validate_review_commit_id, validate_review_path, validate_thread_id, ForgeBatchedReviewInput,
    ForgeInlineCommentInput, ForgeIssue, ForgeKind, ForgeNoteReceipt, ForgePipelineRun,
    ForgeProvider, ForgePullRequest, ForgeRepoRef, ForgeReviewCapabilities, ForgeReviewComment,
    ForgeReviewThread,
};
use crate::github::actions::{run_gh_in, run_gh_in_with_stdin};
use crate::github::{
    api_host_flags, gh_graphql_args, gh_unavailable_reason, probe_gh_cli, GitHubRepoRef,
};
use crate::ipc_error::CommandError;
use serde::Deserialize;
use std::collections::BTreeMap;

const PR_REVIEW_THREADS_QUERY: &str = r#"query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 100) {
        nodes {
          id
          path
          line
          originalLine
          diffSide
          isResolved
          isOutdated
          comments(first: 50) {
            nodes {
              databaseId
              body
              createdAt
              url
              author { login }
              replyTo { databaseId }
            }
          }
        }
      }
    }
  }
}"#;

const RESOLVE_THREAD_MUTATION: &str = r#"mutation($threadId: ID!) {
  resolveReviewThread(input: { threadId: $threadId }) {
    thread { id isResolved }
  }
}"#;

const UNRESOLVE_THREAD_MUTATION: &str = r#"mutation($threadId: ID!) {
  unresolveReviewThread(input: { threadId: $threadId }) {
    thread { id isResolved }
  }
}"#;

/// GitHub [`ForgeProvider`] backed by `gh api` (`run_gh_in` / `run_gh_in_with_stdin`).
#[derive(Debug, Clone)]
pub struct GitHubForgeProvider {
    repo_path: String,
}

impl GitHubForgeProvider {
    pub fn new(repo_path: impl Into<String>) -> Self {
        Self {
            repo_path: repo_path.into(),
        }
    }

    pub fn to_github_remote(repo: &ForgeRepoRef) -> GitHubRepoRef {
        GitHubRepoRef {
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            name: repo.name.clone(),
        }
    }

    /// Builds the exact `gh api` argv for posting a new inline review comment
    /// or replying to an existing comment. Shared by the Manvi command gate and
    /// [`Self::execute_inline_comment_argv`].
    pub fn build_inline_comment_argv(
        repo: &ForgeRepoRef,
        input: &ForgeInlineCommentInput,
    ) -> Result<Vec<String>, CommandError> {
        if input.pr_number == 0 {
            return Err(CommandError::plain("Invalid pull request number"));
        }
        let body = validate_review_comment_body(&input.body)?;
        let remote = Self::to_github_remote(repo);

        let mut args = vec![
            "gh".to_string(),
            "api".to_string(),
            "-X".to_string(),
            "POST".to_string(),
        ];

        let reply_id = input
            .in_reply_to_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(reply_raw) = reply_id {
            let reply_num: u64 = reply_raw
                .parse()
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| CommandError::plain("Invalid GitHub reply comment id"))?;
            args.push(format!(
                "repos/{}/{}/pulls/{}/comments/{reply_num}/replies",
                remote.owner, remote.name, input.pr_number
            ));
            args.push("-f".to_string());
            args.push(format!("body={body}"));
        } else {
            let path = validate_review_path(&input.path)?;
            if input.line == 0 {
                return Err(CommandError::plain("Line number must be at least 1"));
            }
            let side = normalize_review_side(&input.side)?;
            let commit_raw = input
                .commit_id
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .ok_or_else(|| {
                    CommandError::plain(
                        "Pull request head commit id is required to anchor an inline comment",
                    )
                })?;
            let commit_id = validate_review_commit_id(commit_raw)?;

            args.push(format!(
                "repos/{}/{}/pulls/{}/comments",
                remote.owner, remote.name, input.pr_number
            ));
            args.push("-f".to_string());
            args.push(format!("body={body}"));
            args.push("-f".to_string());
            args.push(format!("commit_id={commit_id}"));
            args.push("-f".to_string());
            args.push(format!("path={path}"));
            args.push("-F".to_string());
            args.push(format!("line={}", input.line));
            args.push("-f".to_string());
            args.push(format!("side={side}"));
        }

        args.extend(api_host_flags(&remote));
        Ok(args)
    }

    /// Executes a pre-built, policy-judged inline comment `gh api` argv.
    pub fn execute_inline_comment_argv(
        &self,
        argv: &[String],
    ) -> Result<ForgeReviewComment, CommandError> {
        ensure_gh_api_argv(argv)?;
        let stdout = run_gh_in(&self.repo_path, argv)?;
        parse_github_rest_comment_response(&stdout)
    }

    /// Builds the exact `gh api graphql` argv for resolving or unresolving a
    /// GitHub review thread. Shared by the Manvi command gate and execution.
    pub fn build_resolve_thread_argv(
        repo: &ForgeRepoRef,
        thread_id: &str,
        resolved: bool,
    ) -> Result<Vec<String>, CommandError> {
        let tid = validate_thread_id(thread_id)?;
        if tid.starts_with("rest-") {
            return Err(CommandError::plain(
                "Thread resolution requires a GraphQL thread id (REST fallback threads cannot be resolved)",
            ));
        }
        let remote = Self::to_github_remote(repo);
        let mutation = if resolved {
            RESOLVE_THREAD_MUTATION
        } else {
            UNRESOLVE_THREAD_MUTATION
        };
        let mut args = vec![
            "gh".to_string(),
            "api".to_string(),
            "graphql".to_string(),
            "-f".to_string(),
            format!("query={mutation}"),
            "-f".to_string(),
            format!("threadId={tid}"),
        ];
        args.extend(api_host_flags(&remote));
        Ok(args)
    }

    /// Executes a pre-built, policy-judged resolve/unresolve `gh api graphql` argv.
    pub fn execute_resolve_thread_argv(
        &self,
        argv: &[String],
        resolved: bool,
    ) -> Result<bool, CommandError> {
        ensure_gh_api_argv(argv)?;
        let stdout = run_gh_in(&self.repo_path, argv)?;
        parse_github_resolve_response(&stdout, resolved)
    }

    /// Builds the exact `gh api` argv and JSON payload for submitting a batched
    /// pull request review via `pulls/{number}/reviews --input -`.
    pub fn build_batched_review_argv_and_payload(
        repo: &ForgeRepoRef,
        input: &ForgeBatchedReviewInput,
    ) -> Result<(Vec<String>, serde_json::Value), CommandError> {
        if input.pr_number == 0 {
            return Err(CommandError::plain("Invalid pull request number"));
        }
        let event = normalize_review_event(&input.event)?;
        let body = input.body.trim();
        if body.len() > super::MAX_REVIEW_COMMENT_BYTES || body.contains('\0') {
            return Err(CommandError::plain(
                "Review body is invalid or exceeds size limit",
            ));
        }
        if event != "APPROVE" && body.is_empty() && input.comments.is_empty() {
            return Err(CommandError::plain(
                "A review body or at least one inline comment is required",
            ));
        }

        let mut payload = serde_json::Map::new();
        payload.insert(
            "event".to_string(),
            serde_json::Value::String(event.to_string()),
        );
        if !body.is_empty() {
            payload.insert(
                "body".to_string(),
                serde_json::Value::String(body.to_string()),
            );
        }
        if let Some(commit_raw) = input
            .commit_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let commit_id = validate_review_commit_id(commit_raw)?;
            payload.insert(
                "commit_id".to_string(),
                serde_json::Value::String(commit_id.to_string()),
            );
        }

        if !input.comments.is_empty() {
            let mut items = Vec::with_capacity(input.comments.len());
            for c in &input.comments {
                let c_body = validate_review_comment_body(&c.body)?;
                let c_path = validate_review_path(&c.path)?;
                if c.line == 0 {
                    return Err(CommandError::plain("Line number must be at least 1"));
                }
                let c_side = normalize_review_side(&c.side)?;
                items.push(serde_json::json!({
                    "path": c_path,
                    "line": c.line,
                    "side": c_side,
                    "body": c_body,
                }));
            }
            payload.insert("comments".to_string(), serde_json::Value::Array(items));
        }

        let remote = Self::to_github_remote(repo);
        let mut args = vec![
            "gh".to_string(),
            "api".to_string(),
            "-X".to_string(),
            "POST".to_string(),
            format!(
                "repos/{}/{}/pulls/{}/reviews",
                remote.owner, remote.name, input.pr_number
            ),
            "--input".to_string(),
            "-".to_string(),
        ];
        args.extend(api_host_flags(&remote));

        Ok((args, serde_json::Value::Object(payload)))
    }

    /// Executes a pre-built, policy-judged batched review `gh api` argv with its JSON payload.
    pub fn execute_batched_review_argv(
        &self,
        argv: &[String],
        payload: &serde_json::Value,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        ensure_gh_api_argv(argv)?;
        let encoded = serde_json::to_vec(payload)
            .map_err(|e| CommandError::plain(format!("Failed to serialize review payload: {e}")))?;
        let stdout = run_gh_in_with_stdin(&self.repo_path, argv, &encoded)?;
        parse_github_review_receipt(&stdout)
    }
}

fn ensure_gh_api_argv(argv: &[String]) -> Result<(), CommandError> {
    if argv.first().map(String::as_str) != Some("gh")
        || argv.get(1).map(String::as_str) != Some("api")
    {
        return Err(CommandError::plain(
            "Refused unexpected GitHub review command",
        ));
    }
    Ok(())
}

impl ForgeProvider for GitHubForgeProvider {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn review_capabilities(&self) -> ForgeReviewCapabilities {
        ForgeReviewCapabilities {
            supports_inline_comments: true,
            supports_replies: true,
            supports_resolve: true,
            supports_batched_review: true,
        }
    }

    fn list_pull_requests(
        &self,
        _repo: &ForgeRepoRef,
    ) -> Result<Vec<ForgePullRequest>, CommandError> {
        Err(CommandError::plain(
            "Use cmd_github_context for GitHub pull request listings",
        ))
    }

    fn list_pipelines(&self, _repo: &ForgeRepoRef) -> Result<Vec<ForgePipelineRun>, CommandError> {
        Err(CommandError::plain(
            "Use cmd_github_context for GitHub workflow listings",
        ))
    }

    fn list_issues(&self, _repo: &ForgeRepoRef) -> Result<Vec<ForgeIssue>, CommandError> {
        Err(CommandError::plain(
            "Use cmd_github_context for GitHub issue listings",
        ))
    }

    fn post_note(
        &self,
        _repo: &ForgeRepoRef,
        _pr_number: u64,
        _body: &str,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        Err(CommandError::plain(
            "Use cmd_github_pr_action for top-level GitHub pull request comments",
        ))
    }

    fn list_review_threads(
        &self,
        repo: &ForgeRepoRef,
        pr_number: u64,
    ) -> Result<Vec<ForgeReviewThread>, CommandError> {
        if pr_number == 0 {
            return Err(CommandError::plain("Invalid pull request number"));
        }
        if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
            return Err(CommandError::plain(reason));
        }

        let remote = Self::to_github_remote(repo);

        // Primary: GraphQL reviewThreads (carries isResolved & isOutdated).
        let mut gql_args = vec!["gh".to_string()];
        gql_args.extend(gh_graphql_args(&remote, PR_REVIEW_THREADS_QUERY));
        gql_args.push("-F".to_string());
        gql_args.push(format!("number={pr_number}"));

        if let Ok(stdout) = run_gh_in(&self.repo_path, &gql_args) {
            if let Ok(threads) = parse_github_review_threads_graphql(&stdout) {
                return Ok(threads);
            }
        }

        // Fallback: REST pulls/{number}/comments.
        let endpoint = format!(
            "repos/{}/{}/pulls/{pr_number}/comments",
            remote.owner, remote.name
        );
        let mut rest_args = vec!["gh".to_string(), "api".to_string(), endpoint];
        rest_args.extend(api_host_flags(&remote));

        let stdout = run_gh_in(&self.repo_path, &rest_args)?;
        parse_github_review_comments_rest(&stdout)
    }

    fn post_inline_comment(
        &self,
        repo: &ForgeRepoRef,
        input: &ForgeInlineCommentInput,
    ) -> Result<ForgeReviewComment, CommandError> {
        let argv = Self::build_inline_comment_argv(repo, input)?;
        self.execute_inline_comment_argv(&argv)
    }

    fn set_thread_resolved(
        &self,
        repo: &ForgeRepoRef,
        _pr_number: u64,
        thread_id: &str,
        resolved: bool,
    ) -> Result<bool, CommandError> {
        let argv = Self::build_resolve_thread_argv(repo, thread_id, resolved)?;
        self.execute_resolve_thread_argv(&argv, resolved)
    }

    fn submit_batched_review(
        &self,
        repo: &ForgeRepoRef,
        input: &ForgeBatchedReviewInput,
    ) -> Result<ForgeNoteReceipt, CommandError> {
        let (argv, payload) = Self::build_batched_review_argv_and_payload(repo, input)?;
        self.execute_batched_review_argv(&argv, &payload)
    }
}

#[derive(Debug, Deserialize)]
struct GqlResponse {
    data: Option<GqlData>,
}
#[derive(Debug, Deserialize)]
struct GqlData {
    repository: Option<GqlRepo>,
}
#[derive(Debug, Deserialize)]
struct GqlRepo {
    #[serde(rename = "pullRequest")]
    pull_request: Option<GqlPr>,
}
#[derive(Debug, Deserialize)]
struct GqlPr {
    #[serde(rename = "reviewThreads")]
    review_threads: Option<GqlThreadConn>,
}
#[derive(Debug, Deserialize)]
struct GqlThreadConn {
    #[serde(default)]
    nodes: Vec<GqlThread>,
}
#[derive(Debug, Deserialize)]
struct GqlThread {
    id: String,
    #[serde(default)]
    path: String,
    line: Option<u64>,
    #[serde(rename = "originalLine")]
    original_line: Option<u64>,
    #[serde(rename = "diffSide", default)]
    diff_side: Option<String>,
    #[serde(rename = "isResolved", default)]
    is_resolved: bool,
    #[serde(rename = "isOutdated", default)]
    is_outdated: bool,
    comments: Option<GqlCommentConn>,
}
#[derive(Debug, Deserialize)]
struct GqlCommentConn {
    #[serde(default)]
    nodes: Vec<GqlComment>,
}
#[derive(Debug, Deserialize)]
struct GqlComment {
    #[serde(rename = "databaseId", default)]
    database_id: Option<u64>,
    #[serde(default)]
    body: String,
    #[serde(rename = "createdAt", default)]
    created_at: String,
    #[serde(default)]
    url: String,
    author: Option<GqlAuthor>,
    #[serde(rename = "replyTo")]
    reply_to: Option<GqlReplyRef>,
}
#[derive(Debug, Deserialize)]
struct GqlAuthor {
    login: String,
}
#[derive(Debug, Deserialize)]
struct GqlReplyRef {
    #[serde(rename = "databaseId")]
    database_id: Option<u64>,
}

/// Parses GitHub GraphQL `reviewThreads` JSON into normalized [`ForgeReviewThread`] items.
pub fn parse_github_review_threads_graphql(
    stdout: &str,
) -> Result<Vec<ForgeReviewThread>, CommandError> {
    let parsed: GqlResponse = serde_json::from_str(stdout).map_err(|e| {
        CommandError::plain(format!("GitHub returned invalid review thread data: {e}"))
    })?;
    let nodes = parsed
        .data
        .and_then(|d| d.repository)
        .and_then(|r| r.pull_request)
        .and_then(|p| p.review_threads)
        .map(|c| c.nodes)
        .ok_or_else(|| CommandError::plain("GitHub response omitted pullRequest.reviewThreads"))?;

    let mut threads = Vec::with_capacity(nodes.len());
    for node in nodes {
        let comments: Vec<ForgeReviewComment> = node
            .comments
            .map(|c| c.nodes)
            .unwrap_or_default()
            .into_iter()
            .map(|c| ForgeReviewComment {
                id: c.database_id.unwrap_or(0).to_string(),
                author: c
                    .author
                    .map(|a| a.login)
                    .unwrap_or_else(|| "ghost".to_string()),
                body: c.body,
                created_at: c.created_at,
                html_url: c.url,
                in_reply_to_id: c
                    .reply_to
                    .and_then(|r| r.database_id)
                    .map(|id| id.to_string()),
            })
            .collect();
        if comments.is_empty() {
            continue;
        }
        threads.push(ForgeReviewThread {
            id: node.id,
            path: node.path,
            line: node.line,
            original_line: node.original_line,
            side: node
                .diff_side
                .filter(|s| s == "LEFT" || s == "RIGHT")
                .unwrap_or_else(|| "RIGHT".to_string()),
            is_resolved: node.is_resolved,
            is_outdated: node.is_outdated,
            comments,
        });
    }

    Ok(threads)
}

#[derive(Debug, Deserialize)]
struct RestReviewComment {
    id: u64,
    #[serde(default)]
    path: String,
    line: Option<u64>,
    original_line: Option<u64>,
    #[serde(default)]
    side: Option<String>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    html_url: String,
    in_reply_to_id: Option<u64>,
    user: Option<GqlAuthor>,
}

/// Parses GitHub REST `pulls/{number}/comments` JSON and groups replies into threads.
pub fn parse_github_review_comments_rest(
    stdout: &str,
) -> Result<Vec<ForgeReviewThread>, CommandError> {
    let rows: Vec<RestReviewComment> = serde_json::from_str(stdout).map_err(|e| {
        CommandError::plain(format!("GitHub returned invalid REST review comments: {e}"))
    })?;
    let mut by_root: BTreeMap<u64, ForgeReviewThread> = BTreeMap::new();
    for row in rows {
        let root_id = row.in_reply_to_id.unwrap_or(row.id);
        let comment = ForgeReviewComment {
            id: row.id.to_string(),
            author: row
                .user
                .map(|u| u.login)
                .unwrap_or_else(|| "ghost".to_string()),
            body: row.body,
            created_at: row.created_at,
            html_url: row.html_url,
            in_reply_to_id: row.in_reply_to_id.map(|id| id.to_string()),
        };
        let entry = by_root.entry(root_id).or_insert_with(|| ForgeReviewThread {
            id: format!("rest-{root_id}"),
            path: row.path.clone(),
            line: row.line,
            original_line: row.original_line,
            side: row
                .side
                .clone()
                .filter(|s| s == "LEFT" || s == "RIGHT")
                .unwrap_or_else(|| "RIGHT".to_string()),
            is_resolved: false,
            is_outdated: row.line.is_none() && row.original_line.is_some(),
            comments: Vec::new(),
        });
        entry.comments.push(comment);
    }
    Ok(by_root.into_values().collect())
}

pub fn parse_github_rest_comment_response(
    stdout: &str,
) -> Result<ForgeReviewComment, CommandError> {
    let created: RestReviewComment = serde_json::from_str(stdout).map_err(|e| {
        CommandError::plain(format!("GitHub returned unexpected comment response: {e}"))
    })?;
    Ok(ForgeReviewComment {
        id: created.id.to_string(),
        author: created
            .user
            .map(|u| u.login)
            .unwrap_or_else(|| "you".to_string()),
        body: created.body,
        created_at: created.created_at,
        html_url: created.html_url,
        in_reply_to_id: created.in_reply_to_id.map(|id| id.to_string()),
    })
}

#[derive(Debug, Deserialize)]
struct ResolveMutationResponse {
    data: Option<ResolveMutationData>,
}
#[derive(Debug, Deserialize)]
struct ResolveMutationData {
    #[serde(rename = "resolveReviewThread")]
    resolve_review_thread: Option<ResolveMutationPayload>,
    #[serde(rename = "unresolveReviewThread")]
    unresolve_review_thread: Option<ResolveMutationPayload>,
}
#[derive(Debug, Deserialize)]
struct ResolveMutationPayload {
    thread: Option<ResolvedThreadNode>,
}
#[derive(Debug, Deserialize)]
struct ResolvedThreadNode {
    #[serde(rename = "isResolved")]
    is_resolved: bool,
}

pub fn parse_github_resolve_response(
    stdout: &str,
    expected_resolved: bool,
) -> Result<bool, CommandError> {
    let parsed: ResolveMutationResponse = serde_json::from_str(stdout).map_err(|e| {
        CommandError::plain(format!(
            "GitHub returned invalid thread resolution response: {e}"
        ))
    })?;
    let data = parsed
        .data
        .ok_or_else(|| CommandError::plain("GitHub resolve mutation returned no data"))?;
    let payload = if expected_resolved {
        data.resolve_review_thread
    } else {
        data.unresolve_review_thread
    };
    let thread = payload
        .and_then(|p| p.thread)
        .ok_or_else(|| CommandError::plain("GitHub resolve mutation omitted thread state"))?;
    Ok(thread.is_resolved)
}

#[derive(Debug, Deserialize)]
struct RestReviewResponse {
    id: u64,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    body: String,
}

pub fn parse_github_review_receipt(stdout: &str) -> Result<ForgeNoteReceipt, CommandError> {
    let parsed: RestReviewResponse = serde_json::from_str(stdout).map_err(|e| {
        CommandError::plain(format!("GitHub returned unexpected review response: {e}"))
    })?;
    Ok(ForgeNoteReceipt {
        id: parsed.id.to_string(),
        url: parsed.html_url.filter(|u| !u.is_empty()),
        body: parsed.body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_repo() -> ForgeRepoRef {
        ForgeRepoRef {
            kind: ForgeKind::GitHub,
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            name: "waylode".to_string(),
            full_path: "acme/waylode".to_string(),
        }
    }

    #[test]
    fn parses_graphql_review_threads_and_rest_fallback() {
        let gql = r#"{
          "data": {
            "repository": {
              "pullRequest": {
                "reviewThreads": {
                  "nodes": [
                    {
                      "id": "PRRT_kwDO123",
                      "path": "src/lib.rs",
                      "line": 42,
                      "originalLine": 42,
                      "diffSide": "RIGHT",
                      "isResolved": true,
                      "isOutdated": false,
                      "comments": {
                        "nodes": [
                          {
                            "databaseId": 101,
                            "body": "Looks clean",
                            "createdAt": "2026-11-25T10:00:00Z",
                            "url": "https://github.com/acme/waylode/pull/7#discussion_r101",
                            "author": { "login": "alice" },
                            "replyTo": null
                          },
                          {
                            "databaseId": 102,
                            "body": "Thanks!",
                            "createdAt": "2026-11-25T10:05:00Z",
                            "url": "https://github.com/acme/waylode/pull/7#discussion_r102",
                            "author": { "login": "bob" },
                            "replyTo": { "databaseId": 101 }
                          }
                        ]
                      }
                    }
                  ]
                }
              }
            }
          }
        }"#;
        let threads = parse_github_review_threads_graphql(gql).unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].id, "PRRT_kwDO123");
        assert!(threads[0].is_resolved);
        assert_eq!(threads[0].comments.len(), 2);
        assert_eq!(threads[0].comments[0].id, "101");
        assert_eq!(
            threads[0].comments[1].in_reply_to_id.as_deref(),
            Some("101")
        );

        let rest = r#"[
          {
            "id": 201,
            "path": "src/main.rs",
            "line": null,
            "original_line": 12,
            "side": "LEFT",
            "body": "Old line note",
            "created_at": "2026-11-26T00:00:00Z",
            "html_url": "https://github.com/acme/waylode/pull/7#discussion_r201",
            "in_reply_to_id": null,
            "user": { "login": "carol" }
          },
          {
            "id": 202,
            "path": "src/main.rs",
            "line": null,
            "original_line": 12,
            "side": "LEFT",
            "body": "Fixed",
            "created_at": "2026-11-26T00:01:00Z",
            "html_url": "https://github.com/acme/waylode/pull/7#discussion_r202",
            "in_reply_to_id": 201,
            "user": { "login": "dave" }
          }
        ]"#;
        let rest_threads = parse_github_review_comments_rest(rest).unwrap();
        assert_eq!(rest_threads.len(), 1);
        assert_eq!(rest_threads[0].id, "rest-201");
        assert!(rest_threads[0].is_outdated);
        assert_eq!(rest_threads[0].side, "LEFT");
        assert_eq!(rest_threads[0].comments.len(), 2);
    }

    #[test]
    fn builds_inline_comment_resolve_and_batched_review_argvs() {
        let repo = sample_repo();
        let comment_argv = GitHubForgeProvider::build_inline_comment_argv(
            &repo,
            &ForgeInlineCommentInput {
                pr_number: 7,
                path: "src/lib.rs".to_string(),
                line: 42,
                side: "RIGHT".to_string(),
                body: "Nit: rename helper".to_string(),
                commit_id: Some("deadbeef1234".to_string()),
                in_reply_to_id: None,
                thread_id: None,
            },
        )
        .unwrap();
        assert_eq!(comment_argv[0], "gh");
        assert_eq!(comment_argv[4], "repos/acme/waylode/pulls/7/comments");
        assert!(comment_argv.contains(&"line=42".to_string()));

        let reply_argv = GitHubForgeProvider::build_inline_comment_argv(
            &repo,
            &ForgeInlineCommentInput {
                pr_number: 7,
                path: String::new(),
                line: 0,
                side: String::new(),
                body: "Done!".to_string(),
                commit_id: None,
                in_reply_to_id: Some("101".to_string()),
                thread_id: Some("PRRT_kwDO123".to_string()),
            },
        )
        .unwrap();
        assert_eq!(
            reply_argv[4],
            "repos/acme/waylode/pulls/7/comments/101/replies"
        );

        let resolve_argv =
            GitHubForgeProvider::build_resolve_thread_argv(&repo, "PRRT_kwDO123", true).unwrap();
        assert!(resolve_argv
            .iter()
            .any(|a| a.contains("resolveReviewThread")));
        assert!(resolve_argv.contains(&"threadId=PRRT_kwDO123".to_string()));
        assert!(GitHubForgeProvider::build_resolve_thread_argv(&repo, "rest-201", true).is_err());

        let (batch_argv, payload) = GitHubForgeProvider::build_batched_review_argv_and_payload(
            &repo,
            &ForgeBatchedReviewInput {
                pr_number: 7,
                commit_id: Some("deadbeef1234".to_string()),
                event: "request_changes".to_string(),
                body: "Please address inline notes".to_string(),
                comments: vec![ForgeInlineCommentInput {
                    pr_number: 7,
                    path: "src/lib.rs".to_string(),
                    line: 18,
                    side: "RIGHT".to_string(),
                    body: "Handle error".to_string(),
                    commit_id: None,
                    in_reply_to_id: None,
                    thread_id: None,
                }],
            },
        )
        .unwrap();
        assert_eq!(batch_argv[4], "repos/acme/waylode/pulls/7/reviews");
        assert_eq!(payload["event"], "REQUEST_CHANGES");
        assert_eq!(payload["comments"][0]["path"], "src/lib.rs");
        assert_eq!(payload["comments"][0]["line"], 18);

        let resolved = parse_github_resolve_response(
            r#"{"data":{"resolveReviewThread":{"thread":{"id":"PRRT_1","isResolved":true}}}}"#,
            true,
        )
        .unwrap();
        assert!(resolved);
    }
}
