// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Open pull requests waiting for the signed-in person's review, across every
//! repository.
//!
//! One bounded, read-only `gh api graphql` search, made only when a person opens
//! or refreshes the list. No repository is named, so it runs against whichever
//! host and account `gh` uses by default, and nothing is stored.

use super::{
    bounded_error, capture_gh_args, gh_api_error_message, gh_unavailable_reason, probe_gh_cli,
    sanitize_gh_title, summarize_checks,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// Most pull requests one read lists; the total says how many there are.
const MAX_REVIEW_REQUESTS: usize = 50;

/// `review-requested:@me` covers a request made to the person and one made to a
/// team they are in.
const REVIEW_REQUESTS_SEARCH: &str =
    "is:pr is:open archived:false review-requested:@me sort:updated-desc";

/// One pull request waiting for the person's review.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewRequest {
    /// `owner/name` of the repository it is in.
    pub repo_slug: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    /// Empty when the account that opened it is gone.
    pub author: String,
    pub is_draft: bool,
    /// `success`, `failure`, `pending`, `unknown`, or `none` without checks.
    pub ci_status: String,
    pub created_at: String,
    pub updated_at: String,
}

/// The answer to one read of [`load_review_requests`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewRequestInbox {
    pub pull_requests: Vec<ReviewRequest>,
    /// Every match on GitHub, including those past the ones listed.
    pub total_count: u64,
    /// What GitHub said it left out, such as an organization that wants a
    /// single sign-on first. The list is then not the whole answer.
    #[serde(default)]
    pub warning: Option<String>,
}

fn review_requests_argv() -> Vec<String> {
    let query = format!(
        "query($search: String!) {{ \
         search(query: $search, type: ISSUE, first: {MAX_REVIEW_REQUESTS}) {{ \
         issueCount \
         nodes {{ ... on PullRequest {{ \
         number title url isDraft createdAt updatedAt \
         author {{ login }} \
         repository {{ nameWithOwner }} \
         commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ state }} }} }} }} \
         }} }} }} }}"
    );
    vec![
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("search={REVIEW_REQUESTS_SEARCH}"),
        "-f".to_string(),
        format!("query={query}"),
    ]
}

fn parse_review_request(node: &Value) -> Option<ReviewRequest> {
    let text = |pointer: &str| {
        node.pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let number = node.get("number").and_then(Value::as_u64)?;
    let repo_slug = text("/repository/nameWithOwner");
    if repo_slug.is_empty() {
        return None;
    }
    let rollup = node
        .pointer("/commits/nodes/0/commit/statusCheckRollup")
        .filter(|rollup| !rollup.is_null());
    let ci_status = match rollup {
        // One verdict for the whole head, judged as the listings judge a check.
        Some(rollup) => summarize_checks(&Some(rollup.clone())),
        None => "none".to_string(),
    };
    Some(ReviewRequest {
        repo_slug,
        number,
        title: sanitize_gh_title(&text("/title")),
        url: text("/url"),
        author: text("/author/login"),
        is_draft: node
            .get("isDraft")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ci_status,
        created_at: text("/createdAt"),
        updated_at: text("/updatedAt"),
    })
}

fn parse_review_requests(stdout: &str) -> Result<ReviewRequestInbox, String> {
    let value: Value = serde_json::from_str(stdout.trim())
        .map_err(|error| format!("GitHub returned invalid review requests: {error}"))?;
    let reported = value
        .pointer("/errors/0/message")
        .and_then(Value::as_str)
        .map(|message| bounded_error(message.to_string()));
    let Some(nodes) = value
        .pointer("/data/search/nodes")
        .and_then(Value::as_array)
    else {
        return Err(reported.unwrap_or_else(|| "GitHub returned no review requests".into()));
    };
    let pull_requests: Vec<ReviewRequest> = nodes.iter().filter_map(parse_review_request).collect();
    let total_count = value
        .pointer("/data/search/issueCount")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .max(pull_requests.len() as u64);
    Ok(ReviewRequestInbox {
        pull_requests,
        total_count,
        warning: reported,
    })
}

/// Reads the open pull requests that ask for the signed-in person's review, in
/// one `gh` call for all repositories. Read-only.
pub fn load_review_requests() -> Result<ReviewRequestInbox, CommandError> {
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(reason.into());
    }
    let out = capture_gh_args(&review_requests_argv(), Duration::from_secs(30))?;
    // gh exits non-zero on a GraphQL error but still prints what GitHub could answer.
    match parse_review_requests(&out.stdout_text()) {
        Ok(inbox) => Ok(inbox),
        Err(_) if !out.success => Err(bounded_error(gh_api_error_message(&out)).into()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(number: u64, rollup: Value) -> Value {
        json!({
            "number": number,
            "title": "Fix\u{202E} the sync",
            "url": format!("https://github.com/acme/app/pull/{number}"),
            "isDraft": false,
            "createdAt": "2026-12-01T10:00:00Z",
            "updatedAt": "2026-12-02T10:00:00Z",
            "author": { "login": "ada" },
            "repository": { "nameWithOwner": "acme/app" },
            "commits": { "nodes": [{ "commit": { "statusCheckRollup": rollup } }] },
        })
    }

    #[test]
    fn the_read_is_one_bounded_query_with_the_search_as_a_raw_variable() {
        let argv = review_requests_argv();
        assert_eq!(argv[..2], ["api", "graphql"]);
        assert!(argv[3].starts_with("search=is:pr is:open"));
        assert!(argv[3].contains("review-requested:@me"));
        let query = &argv[5];
        assert!(query.starts_with("query=query($search: String!)"));
        assert!(query.contains("first: 50"));
        assert!(!query.contains("mutation"));
        assert_eq!(query.matches('{').count(), query.matches('}').count());
        // `-F` would read `@me` as a file name.
        assert!(!argv.iter().any(|arg| arg == "-F"));
    }

    #[test]
    fn rows_carry_their_repository_and_one_verdict_for_the_head() {
        let mut ghost = node(3, Value::Null);
        ghost["author"] = Value::Null;
        let payload = json!({ "data": { "search": { "issueCount": 70, "nodes": [
            node(1, json!({ "state": "SUCCESS" })),
            node(2, json!({ "state": "ERROR" })),
            ghost,
            node(4, json!({ "state": "EXPECTED" })),
            node(5, json!({ "state": "SOMETHING_NEW" })),
            null,
            {},
        ] } } });
        let inbox = parse_review_requests(&payload.to_string()).expect("parses");
        let verdicts: Vec<(u64, &str)> = inbox
            .pull_requests
            .iter()
            .map(|pr| (pr.number, pr.ci_status.as_str()))
            .collect();
        assert_eq!(
            verdicts,
            [
                (1, "success"),
                (2, "failure"),
                (3, "none"),
                (4, "pending"),
                (5, "unknown")
            ]
        );
        assert_eq!(inbox.pull_requests[0].title, "Fix the sync");
        assert_eq!(inbox.pull_requests[0].repo_slug, "acme/app");
        assert_eq!(inbox.pull_requests[2].author, "");
        assert_eq!(inbox.total_count, 70);
        assert_eq!(inbox.warning, None);
    }

    #[test]
    fn a_partial_answer_keeps_githubs_reason_and_a_refusal_is_an_error() {
        let partial = json!({
            "data": { "search": { "issueCount": 0, "nodes": [node(1, Value::Null)] } },
            "errors": [{ "message": "Resource protected by organization SAML enforcement" }],
        });
        let inbox = parse_review_requests(&partial.to_string()).expect("parses");
        assert_eq!(inbox.total_count, 1);
        assert!(inbox.warning.is_some_and(|w| w.contains("SAML")));

        let refused = json!({ "data": null, "errors": [{ "message": "API rate limit exceeded" }] });
        assert!(parse_review_requests(&refused.to_string())
            .unwrap_err()
            .contains("rate limit"));
        assert!(parse_review_requests("").is_err());
    }
}
