//! Structured remote search query parsing, sanitization, and forge-specific compilation.
//!
//! Models GitKraken Desktop pull request / issue filter syntax (`author:`, `label:`,
//! `draft:`, `base:`, `head:`) while enforcing length and character safety before
//! queries reach GitHub GraphQL `search`, GitLab REST query parameters, or Bitbucket
//! `q=` filter expressions.

use super::GitHubRepoRef;

/// Upper bound for a user-supplied search query string.
pub const MAX_SEARCH_QUERY_LEN: usize = 256;

/// Target entity for remote forge search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTarget {
    PullRequests,
    Issues,
}

/// Parsed, sanitized structured search query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedSearchQuery {
    pub text: String,
    pub author: Option<String>,
    pub labels: Vec<String>,
    pub draft: Option<bool>,
    pub base: Option<String>,
    pub head: Option<String>,
}

impl ParsedSearchQuery {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
            && self.author.is_none()
            && self.labels.is_empty()
            && self.draft.is_none()
            && self.base.is_none()
            && self.head.is_none()
    }
}

/// Strips control characters and bidirectional overrides, collapses whitespace,
/// and enforces [`MAX_SEARCH_QUERY_LEN`].
pub fn sanitize_search_input(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_SEARCH_QUERY_LEN));
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_control() || is_bidi_override(ch) {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                if cleaned.len() + 1 > MAX_SEARCH_QUERY_LEN {
                    break;
                }
                cleaned.push(' ');
                prev_space = true;
            }
            continue;
        }
        let ch_len = ch.len_utf8();
        if cleaned.len() + ch_len > MAX_SEARCH_QUERY_LEN {
            break;
        }
        cleaned.push(ch);
        prev_space = false;
    }
    cleaned.trim().to_string()
}

fn is_bidi_override(ch: char) -> bool {
    matches!(
        ch,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}'
    )
}

/// Tokenizes a sanitized query while respecting double-quoted qualifier values
/// (e.g. `label:"good first issue"`).
fn tokenize_query(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
            }
            '\\' if in_quotes => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn sanitize_qualifier_value(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .replace(['"', '\\', '\r', '\n'], "");
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Parses a raw user filter string into structured qualifiers and free-text terms.
///
/// Supported qualifiers:
/// - `author:<login>` (strips optional leading `@`)
/// - `label:<name>` or `label:"multi word"` (repeatable)
/// - `draft:true|false|yes|no` or `is:draft`
/// - `base:<branch>`
/// - `head:<branch>`
pub fn parse_search_query(raw: &str) -> ParsedSearchQuery {
    let sanitized = sanitize_search_input(raw);
    if sanitized.is_empty() {
        return ParsedSearchQuery::default();
    }

    let mut parsed = ParsedSearchQuery::default();
    let mut free_terms: Vec<String> = Vec::new();

    for token in tokenize_query(&sanitized) {
        if let Some((key, val)) = token.split_once(':') {
            match key.to_ascii_lowercase().as_str() {
                "author" => {
                    if let Some(v) = sanitize_qualifier_value(val.trim_start_matches('@')) {
                        parsed.author = Some(v);
                        continue;
                    }
                }
                "label" => {
                    if let Some(v) = sanitize_qualifier_value(val) {
                        if !parsed.labels.iter().any(|existing| existing == &v) {
                            parsed.labels.push(v);
                        }
                        continue;
                    }
                }
                "draft" => match val.trim().to_ascii_lowercase().as_str() {
                    "true" | "yes" | "1" => {
                        parsed.draft = Some(true);
                        continue;
                    }
                    "false" | "no" | "0" => {
                        parsed.draft = Some(false);
                        continue;
                    }
                    _ => {}
                },
                "is" if val.eq_ignore_ascii_case("draft") => {
                    parsed.draft = Some(true);
                    continue;
                }
                "base" => {
                    if let Some(v) = sanitize_qualifier_value(val) {
                        parsed.base = Some(v);
                        continue;
                    }
                }
                "head" => {
                    if let Some(v) = sanitize_qualifier_value(val) {
                        parsed.head = Some(v);
                        continue;
                    }
                }
                _ => {}
            }
        }
        let safe_term = token.replace(['"', '\\'], "");
        if !safe_term.is_empty() {
            free_terms.push(safe_term);
        }
    }

    parsed.text = free_terms.join(" ");
    parsed
}

/// Builds a GitHub GraphQL `search(query: ...)` string scoped strictly to `remote`.
pub fn build_github_search_query(
    remote: &GitHubRepoRef,
    target: SearchTarget,
    parsed: &ParsedSearchQuery,
) -> String {
    let kind_token = match target {
        SearchTarget::PullRequests => "is:pr",
        SearchTarget::Issues => "is:issue",
    };
    let mut parts = vec![
        format!("repo:{}/{}", remote.owner, remote.name),
        kind_token.to_string(),
        "is:open".to_string(),
    ];

    if let Some(ref author) = parsed.author {
        parts.push(format!("author:{author}"));
    }
    for label in &parsed.labels {
        if label.contains(' ') {
            parts.push(format!("label:\"{label}\""));
        } else {
            parts.push(format!("label:{label}"));
        }
    }
    if target == SearchTarget::PullRequests {
        if let Some(draft) = parsed.draft {
            parts.push(format!("draft:{draft}"));
        }
        if let Some(ref base) = parsed.base {
            parts.push(format!("base:{base}"));
        }
        if let Some(ref head) = parsed.head {
            parts.push(format!("head:{head}"));
        }
    }
    if !parsed.text.is_empty() {
        parts.push(parsed.text.clone());
    }

    parts.join(" ")
}

/// Builds percent-encoded GitLab REST v4 query parameters for MR or Issue search.
pub fn build_gitlab_query_params(
    target: SearchTarget,
    parsed: &ParsedSearchQuery,
) -> Vec<(String, String)> {
    let mut params: Vec<(String, String)> = Vec::new();
    if let Some(ref author) = parsed.author {
        params.push(("author_username".to_string(), author.clone()));
    }
    if !parsed.labels.is_empty() {
        params.push(("labels".to_string(), parsed.labels.join(",")));
    }
    if target == SearchTarget::PullRequests {
        if let Some(draft) = parsed.draft {
            params.push((
                "wip".to_string(),
                if draft { "yes" } else { "no" }.to_string(),
            ));
        }
        if let Some(ref base) = parsed.base {
            params.push(("target_branch".to_string(), base.clone()));
        }
        if let Some(ref head) = parsed.head {
            params.push(("source_branch".to_string(), head.clone()));
        }
    }
    if !parsed.text.is_empty() {
        params.push(("search".to_string(), parsed.text.clone()));
    }
    params
}

/// Builds a Bitbucket 2.0 `q=` filter expression for PR or Issue search.
pub fn build_bitbucket_q(target: SearchTarget, parsed: &ParsedSearchQuery) -> String {
    let mut clauses: Vec<String> = Vec::new();
    match target {
        SearchTarget::PullRequests => {
            clauses.push("state=\"OPEN\"".to_string());
            if let Some(ref author) = parsed.author {
                clauses.push(format!("author.nickname=\"{author}\""));
            }
            if let Some(ref base) = parsed.base {
                clauses.push(format!("destination.branch.name=\"{base}\""));
            }
            if let Some(ref head) = parsed.head {
                clauses.push(format!("source.branch.name=\"{head}\""));
            }
            if !parsed.text.is_empty() {
                clauses.push(format!("title~\"{}\"", parsed.text));
            }
        }
        SearchTarget::Issues => {
            if let Some(ref author) = parsed.author {
                clauses.push(format!("reporter.nickname=\"{author}\""));
            }
            if let Some(label) = parsed.labels.first() {
                clauses.push(format!("kind=\"{label}\""));
            }
            if !parsed.text.is_empty() {
                clauses.push(format!("title~\"{}\"", parsed.text));
            }
        }
    }
    clauses.join(" AND ")
}

/// Percent-encodes a query-parameter value (RFC 3986 unreserved characters kept verbatim).
pub fn encode_query_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for b in value.bytes() {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_remote() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            name: "widgets".to_string(),
        }
    }

    #[test]
    fn parses_structured_qualifiers_and_free_text() {
        let parsed = parse_search_query(
            "author:@alice label:bug label:\"good first issue\" draft:true base:main head:feat/paging pagination",
        );
        assert_eq!(parsed.author.as_deref(), Some("alice"));
        assert_eq!(parsed.labels, vec!["bug", "good first issue"]);
        assert_eq!(parsed.draft, Some(true));
        assert_eq!(parsed.base.as_deref(), Some("main"));
        assert_eq!(parsed.head.as_deref(), Some("feat/paging"));
        assert_eq!(parsed.text, "pagination");
    }

    #[test]
    fn strips_control_characters_quotes_and_bidi_overrides() {
        let parsed = parse_search_query("author:ali\x00ce\u{202E} \"bad\nquery\"\r\t");
        assert_eq!(parsed.author.as_deref(), Some("alice"));
        assert_eq!(parsed.text, "badquery");
    }

    #[test]
    fn enforces_max_search_query_length() {
        let long = "a".repeat(MAX_SEARCH_QUERY_LEN + 100);
        let sanitized = sanitize_search_input(&long);
        assert_eq!(sanitized.len(), MAX_SEARCH_QUERY_LEN);
    }

    #[test]
    fn builds_github_graphql_search_query() {
        let parsed =
            parse_search_query("author:alice label:\"high prio\" draft:false base:main fix");
        let q = build_github_search_query(&sample_remote(), SearchTarget::PullRequests, &parsed);
        assert_eq!(
            q,
            "repo:acme/widgets is:pr is:open author:alice label:\"high prio\" draft:false base:main fix"
        );
    }

    #[test]
    fn builds_gitlab_query_params_for_mrs_and_issues() {
        let parsed = parse_search_query(
            "author:bob label:bug label:ci draft:true base:main head:feat/x crash",
        );
        let mr_params = build_gitlab_query_params(SearchTarget::PullRequests, &parsed);
        assert_eq!(
            mr_params,
            vec![
                ("author_username".to_string(), "bob".to_string()),
                ("labels".to_string(), "bug,ci".to_string()),
                ("wip".to_string(), "yes".to_string()),
                ("target_branch".to_string(), "main".to_string()),
                ("source_branch".to_string(), "feat/x".to_string()),
                ("search".to_string(), "crash".to_string()),
            ]
        );
        let issue_params = build_gitlab_query_params(SearchTarget::Issues, &parsed);
        assert_eq!(
            issue_params,
            vec![
                ("author_username".to_string(), "bob".to_string()),
                ("labels".to_string(), "bug,ci".to_string()),
                ("search".to_string(), "crash".to_string()),
            ]
        );
    }

    #[test]
    fn builds_bitbucket_q_filter_expression() {
        let parsed = parse_search_query("author:carol base:main head:fix/race race condition");
        let q = build_bitbucket_q(SearchTarget::PullRequests, &parsed);
        assert_eq!(
            q,
            "state=\"OPEN\" AND author.nickname=\"carol\" AND destination.branch.name=\"main\" AND source.branch.name=\"fix/race\" AND title~\"race condition\""
        );
    }
}
