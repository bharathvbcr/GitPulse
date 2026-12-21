// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::graph::RawCommitNode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFilter {
    /// `author:` query token. When executed through `cmd_get_commit_graph`
    /// (`commit_graph_page_full`), this predicate is pushed down into
    /// `git log --author=...` via `HistoryWalkFilter` and cleared on the
    /// post-filter copy (`CommitFilter::for_post_filter`) so older commits
    /// past `max_commits` are never truncated before author matching.
    /// Direct callers of [`CommitFilter::matches_commit`] that do not perform
    /// a pushdown walk still evaluate `author` in memory.
    pub author: Option<String>,
    /// `path:` query token. Deliberately NOT consulted by
    /// [`CommitFilter::matches_commit`]: its only caller
    /// (`cmd_get_commit_graph`) hands it to the history walk itself
    /// (`GitReader::read_commit_history_paged_with_refs`), so git limits the
    /// log to that path AND rewrites each survivor's parents to its nearest
    /// surviving ancestors — connectivity a per-commit check here could never
    /// restore. The rows reaching this filter are therefore already
    /// path-limited.
    pub path: Option<String>,
    pub sha: Option<String>,
    pub commit_type: Option<String>,
    /// `date:YYYY-MM-DD` token. Consumed so it cannot fall through to free
    /// text (which would match nothing). Matching itself is a client concern:
    /// Pulse and the Graph filter by *local* calendar day, which this process
    /// cannot reconstruct without the user's timezone.
    pub date: Option<String>,
    /// `since:` date/refspec lower bound pushed to `git log --since=<val>`.
    #[serde(default)]
    pub since: Option<String>,
    /// `until:` date/refspec upper bound pushed to `git log --until=<val>`.
    #[serde(default)]
    pub until: Option<String>,
    /// `grep:` commit-message search pattern pushed to `git log --grep=<val>`.
    #[serde(default)]
    pub grep: Option<String>,
    /// `grep-regex` flag: use `--extended-regexp` instead of `--fixed-strings`.
    #[serde(default)]
    pub grep_regex: bool,
    /// `grep-case` flag: omit `--regexp-ignore-case` for case-sensitive matching.
    /// Note: Git applies `--regexp-ignore-case` to both `--grep` and `--author`,
    /// so enabling `grep-case` also makes `--author` matching case-sensitive.
    #[serde(default)]
    pub grep_case_sensitive: bool,
    /// `invert-grep` flag: pass `--invert-grep` when `grep` is present.
    #[serde(default)]
    pub invert_grep: bool,
    /// `no-merges` flag: pass `--no-merges` to `git log`.
    #[serde(default)]
    pub no_merges: bool,
    /// `first-parent` flag: pass `--first-parent` to `git log`.
    #[serde(default)]
    pub first_parent: bool,
    /// `-S:` or `S:` string pickaxe pushed to `git log -S<val>`.
    #[serde(default)]
    pub pickaxe_string: Option<String>,
    /// `-G:` or `G:` regex pickaxe pushed to `git log -G<val>`.
    #[serde(default)]
    pub pickaxe_regex: Option<String>,
    pub text: String,
}

/// Splits a filter query on whitespace while keeping quoted segments intact
/// (e.g. `author:"Jane Doe"`, `grep:"auth token"`, `-S:"foo bar"`).
///
/// Quotes are stripped from the resulting token so prefix parsing sees the
/// unquoted value directly. Inside double quotes, `\"` and `\\` unescape to
/// literal `"` and `\`. Unclosed quotes consume the rest of the query safely.
pub fn tokenize_query(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quote: Option<char> = None;
    let mut chars = query.chars().peekable();

    while let Some(ch) = chars.next() {
        match in_quote {
            Some(q) => {
                if q == '"' && ch == '\\' {
                    if let Some(&next) = chars.peek() {
                        if next == '"' || next == '\\' {
                            current.push(chars.next().unwrap());
                            continue;
                        }
                    }
                    current.push(ch);
                } else if ch == q {
                    in_quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch.is_whitespace() {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                } else if ch == '"' || ch == '\'' {
                    in_quote = Some(ch);
                } else {
                    current.push(ch);
                }
            }
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

impl CommitFilter {
    /// Parses queries such as
    /// `author:"Jane Doe" path:src/ grep:"auth token" grep-regex -S:"foo bar" feat: sha:abc123 oauth`.
    pub fn parse(query: &str) -> Self {
        let mut filter = CommitFilter::default();
        let mut free = Vec::new();

        for token in tokenize_query(query) {
            if let Some(value) = token.strip_prefix("author:") {
                if !value.is_empty() {
                    filter.author = Some(value.to_lowercase());
                }
            } else if let Some(value) = token.strip_prefix("path:") {
                if !value.is_empty() {
                    filter.path = Some(value.to_string());
                }
            } else if let Some(value) = token.strip_prefix("sha:") {
                if !value.is_empty() {
                    filter.sha = Some(value.to_lowercase());
                }
            } else if let Some(value) = token.strip_prefix("type:") {
                if !value.is_empty() {
                    filter.commit_type = Some(value.to_lowercase());
                }
            } else if let Some(value) = token.strip_prefix("date:") {
                if !value.is_empty() {
                    filter.date = Some(value.to_string());
                }
            } else if let Some(value) = token.strip_prefix("since:") {
                if !value.is_empty() {
                    filter.since = Some(value.to_string());
                }
            } else if let Some(value) = token.strip_prefix("until:") {
                if !value.is_empty() {
                    filter.until = Some(value.to_string());
                }
            } else if let Some(value) = token.strip_prefix("grep:") {
                if !value.is_empty() {
                    filter.grep = Some(value.to_string());
                }
            } else if let Some(value) = token
                .strip_prefix("-S:")
                .or_else(|| token.strip_prefix("S:"))
            {
                if !value.is_empty() {
                    filter.pickaxe_string = Some(value.to_string());
                }
            } else if let Some(value) = token
                .strip_prefix("-G:")
                .or_else(|| token.strip_prefix("G:"))
            {
                if !value.is_empty() {
                    filter.pickaxe_regex = Some(value.to_string());
                }
            } else if token == "grep-regex" {
                filter.grep_regex = true;
            } else if token == "grep-case" {
                filter.grep_case_sensitive = true;
            } else if token == "invert-grep" {
                filter.invert_grep = true;
            } else if token == "no-merges" {
                filter.no_merges = true;
            } else if token == "first-parent" {
                filter.first_parent = true;
            } else if token.ends_with(':') {
                let kind = token.trim_end_matches(':').to_lowercase();
                if matches!(
                    kind.as_str(),
                    "feat"
                        | "fix"
                        | "chore"
                        | "docs"
                        | "refactor"
                        | "perf"
                        | "test"
                        | "build"
                        | "ci"
                ) {
                    filter.commit_type = Some(kind);
                } else {
                    free.push(token);
                }
            } else {
                free.push(token);
            }
        }

        filter.text = free.join(" ");
        filter
    }

    pub fn is_empty(&self) -> bool {
        self.author.is_none()
            && self.path.is_none()
            && self.sha.is_none()
            && self.commit_type.is_none()
            && self.date.is_none()
            && self.since.is_none()
            && self.until.is_none()
            && self.grep.is_none()
            && !self.no_merges
            && !self.first_parent
            && self.pickaxe_string.is_none()
            && self.pickaxe_regex.is_none()
            && self.text.is_empty()
    }

    /// Compiles `self.text` as a regular expression when `grep_regex` is active
    /// and free text is present.
    ///
    /// Exposed separately from [`Self::matches_commit`] so graph assembly can
    /// compile once per request rather than once per commit, and IPC handlers
    /// can surface syntax errors before starting the git walk.
    pub fn compile_text_regex(&self) -> Result<Option<regex::Regex>, String> {
        if !self.grep_regex || self.text.is_empty() {
            return Ok(None);
        }
        regex::RegexBuilder::new(&self.text)
            .case_insensitive(!self.grep_case_sensitive)
            .build()
            .map(Some)
            .map_err(|err| format!("Invalid regex pattern '{}': {err}", self.text))
    }

    /// Validates that any free-text regex pattern compiles cleanly.
    pub fn validate(&self) -> Result<(), String> {
        self.compile_text_regex().map(|_| ())
    }

    /// Returns a copy of this filter containing only the predicates that still
    /// need in-memory evaluation after `git log` pushdown (`sha`,
    /// `commit_type`, `date`, and free `text`).
    ///
    /// Pushdown-handled fields (`author`, `path`, `since`, `until`, `grep`,
    /// `no_merges`, `first_parent`, and `-S`/`-G` pickaxe) are cleared so
    /// [`crate::graph::assemble_commit_graph_full`] does not redundantly
    /// re-filter or re-simplify commits already selected by Git. Grep mode
    /// flags are retained when free `text` is present so in-memory matching
    /// honors them, except `invert_grep` is cleared whenever explicit `grep:`
    /// was already pushed down to avoid inverting free text twice or
    /// unexpectedly.
    pub fn for_post_filter(&self) -> Self {
        let has_text = !self.text.is_empty();
        Self {
            author: None,
            path: None,
            sha: self.sha.clone(),
            commit_type: self.commit_type.clone(),
            date: self.date.clone(),
            since: None,
            until: None,
            grep: None,
            grep_regex: has_text && self.grep_regex,
            grep_case_sensitive: has_text && self.grep_case_sensitive,
            invert_grep: has_text && self.grep.is_none() && self.invert_grep,
            no_merges: false,
            first_parent: false,
            pickaxe_string: None,
            pickaxe_regex: None,
            text: self.text.clone(),
        }
    }

    pub fn matches_commit(&self, commit: &RawCommitNode) -> bool {
        let compiled_regex = match self.compile_text_regex() {
            Ok(re) => re,
            Err(_) => return false,
        };
        self.matches_commit_with_regex(commit, compiled_regex.as_ref())
    }

    /// Evaluates this filter against a single commit using an optional
    /// pre-compiled regex from [`Self::compile_text_regex`].
    pub fn matches_commit_with_regex(
        &self,
        commit: &RawCommitNode,
        compiled_regex: Option<&regex::Regex>,
    ) -> bool {
        // When `author` was pushed to `git log`, `commit_graph_page_full`
        // passes `filter.for_post_filter()` (where `author` is `None`),
        // skipping this in-memory check. Direct callers without a git walk
        // still evaluate `author` here.
        if let Some(ref author) = self.author {
            let hay = format!(
                "{} {}",
                commit.author_name.to_lowercase(),
                commit.author_email.to_lowercase()
            );
            if !hay.contains(author) {
                return false;
            }
        }
        if let Some(ref sha) = self.sha {
            if !commit.id.to_lowercase().starts_with(sha) {
                return false;
            }
        }
        if let Some(ref kind) = self.commit_type {
            let header = commit.summary.to_lowercase();
            if !header.starts_with(&format!("{}:", kind))
                && !header.starts_with(&format!("{}(", kind))
                && !header.starts_with(&format!("{}!:", kind))
                && !header.starts_with(&format!("{}!(", kind))
            {
                return false;
            }
        }
        if !self.text.is_empty() {
            let matched = if self.grep_regex {
                let Some(re) = compiled_regex else {
                    return false;
                };
                let hay = format!(
                    "{} {} {} {}",
                    commit.summary, commit.author_name, commit.author_email, commit.id
                );
                re.is_match(&hay)
            } else if self.grep_case_sensitive {
                let hay = format!(
                    "{} {} {} {}",
                    commit.summary, commit.author_name, commit.author_email, commit.id
                );
                self.text.split_whitespace().all(|word| hay.contains(word))
            } else {
                let hay = format!(
                    "{} {} {} {}",
                    commit.summary.to_lowercase(),
                    commit.author_name.to_lowercase(),
                    commit.author_email.to_lowercase(),
                    commit.id.to_lowercase()
                );
                self.text
                    .split_whitespace()
                    .all(|word| hay.contains(&word.to_lowercase()))
            };

            let invert_text = self.invert_grep && self.grep.is_none();
            if matched == invert_text {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(summary: &str, author: &str, id: &str) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: vec![],
            timestamp: 1,
            author_name: author.to_string(),
            author_email: format!("{}@example.com", author.to_lowercase()),
            summary: summary.to_string(),
        }
    }

    #[test]
    fn test_parse_mixed_query() {
        let filter = CommitFilter::parse("author:Alice feat: oauth sha:abc123");
        assert_eq!(filter.author.as_deref(), Some("alice"));
        assert_eq!(filter.commit_type.as_deref(), Some("feat"));
        assert_eq!(filter.sha.as_deref(), Some("abc123"));
        assert_eq!(filter.text, "oauth");
    }

    #[test]
    fn date_token_is_consumed_and_never_becomes_free_text() {
        // Heatmap click writes `date:YYYY-MM-DD`. If that token fell through
        // to free text, every Graph row would miss because the subject does
        // not contain the literal "date:2026-09-02".
        let filter = CommitFilter::parse("date:2026-09-02");
        assert_eq!(filter.date.as_deref(), Some("2026-09-02"));
        assert!(filter.text.is_empty());
        let row = commit("feat: add login", "Alice", "aaa111");
        assert!(
            filter.matches_commit(&row),
            "date: is a client-side predicate; the backend must not reject the row"
        );
    }

    #[test]
    fn test_matches_author_and_type() {
        let filter = CommitFilter::parse("author:alice feat:");
        assert!(filter.matches_commit(&commit("feat: add login", "Alice", "aaa111")));
        assert!(filter.matches_commit(&commit("feat!: breaking api change", "Alice", "aaa112")));
        assert!(filter.matches_commit(&commit("feat(auth)!: breaking login", "Alice", "aaa113")));
        assert!(!filter.matches_commit(&commit("fix: typo", "Alice", "aaa111")));
        assert!(!filter.matches_commit(&commit("feat: add login", "Bob", "aaa111")));
    }

    #[test]
    fn test_matches_multiword_free_text() {
        let filter = CommitFilter::parse("alice oauth");
        assert!(filter.matches_commit(&commit("feat: oauth flow", "Alice", "aaa111")));
        assert!(!filter.matches_commit(&commit("feat: oauth flow", "Bob", "aaa111")));
    }

    #[test]
    fn test_parse_quoted_author_grep_modes_and_pickaxe() {
        let filter = CommitFilter::parse(
            r#"author:"Jane Doe" grep:"Auth Token" grep-regex grep-case invert-grep since:2026-01-01 until:"2026-06-30" no-merges first-parent -S:"foo bar" -G:"fn\s+login" path:"src/auth/" fix: extra"#,
        );
        assert_eq!(filter.author.as_deref(), Some("jane doe"));
        assert_eq!(filter.grep.as_deref(), Some("Auth Token"));
        assert!(filter.grep_regex);
        assert!(filter.grep_case_sensitive);
        assert!(filter.invert_grep);
        assert_eq!(filter.since.as_deref(), Some("2026-01-01"));
        assert_eq!(filter.until.as_deref(), Some("2026-06-30"));
        assert!(filter.no_merges);
        assert!(filter.first_parent);
        assert_eq!(filter.pickaxe_string.as_deref(), Some("foo bar"));
        assert_eq!(filter.pickaxe_regex.as_deref(), Some(r"fn\s+login"));
        assert_eq!(filter.path.as_deref(), Some("src/auth/"));
        assert_eq!(filter.commit_type.as_deref(), Some("fix"));
        assert_eq!(filter.text, "extra");
        assert!(!filter.is_empty());
    }

    #[test]
    fn test_parse_short_pickaxe_aliases_and_empty_rejection() {
        let filter = CommitFilter::parse("S:needle G:pat.* -S: -G:");
        assert_eq!(filter.pickaxe_string.as_deref(), Some("needle"));
        assert_eq!(filter.pickaxe_regex.as_deref(), Some("pat.*"));
        assert!(filter.text.is_empty());

        let empty_pickaxe = CommitFilter::parse("-S: -G: S: G: grep: author:");
        assert!(empty_pickaxe.is_empty());
    }

    #[test]
    fn test_is_empty_and_for_post_filter() {
        for q in [
            "since:2026-01-01",
            "until:2026-02-01",
            "grep:oauth",
            "no-merges",
            "first-parent",
            "-S:needle",
            "-G:pat",
        ] {
            let f = CommitFilter::parse(q);
            assert!(!f.is_empty(), "expected non-empty filter for `{q}`");
            assert!(
                f.for_post_filter().is_empty(),
                "pushdown-only query `{q}` should leave empty post-filter"
            );
        }

        // Standalone grep mode flags without any search target must be treated
        // as empty so cached graph windows remain eligible.
        for q in [
            "grep-regex",
            "grep-case",
            "invert-grep",
            "grep-regex grep-case invert-grep",
        ] {
            let f = CommitFilter::parse(q);
            assert!(f.is_empty(), "expected standalone flag `{q}` to be empty");
            assert!(
                f.for_post_filter().is_empty(),
                "standalone flag `{q}` should leave empty post-filter"
            );
        }

        let mixed = CommitFilter::parse("author:alice grep:auth sha:abc123 feat: oauth");
        let post = mixed.for_post_filter();
        assert!(post.author.is_none());
        assert!(post.grep.is_none());
        assert_eq!(post.sha.as_deref(), Some("abc123"));
        assert_eq!(post.commit_type.as_deref(), Some("feat"));
        assert_eq!(post.text, "oauth");
        // Post-filter skips author matching because git log already applied --author.
        assert!(post.matches_commit(&commit("feat: oauth flow", "Bob", "abc12345")));
    }

    #[test]
    fn test_free_text_grep_case_sensitive() {
        let filter = CommitFilter::parse("OAuth grep-case");
        assert_eq!(filter.text, "OAuth");
        let post = filter.for_post_filter();
        assert!(post.grep_case_sensitive);
        assert!(post.matches_commit(&commit("feat: OAuth login", "Alice", "aaa111")));
        assert!(!post.matches_commit(&commit("feat: oauth login", "Alice", "aaa112")));

        // Without grep-case, original-case free text still matches case-insensitively.
        let insensitive = CommitFilter::parse("OAuth").for_post_filter();
        assert!(!insensitive.grep_case_sensitive);
        assert!(insensitive.matches_commit(&commit("feat: oauth login", "Alice", "aaa112")));
    }

    #[test]
    fn test_free_text_grep_regex() {
        let filter = CommitFilter::parse(r#"OAuth[0-9]+ grep-regex"#);
        assert!(filter.validate().is_ok());
        let post = filter.for_post_filter();
        assert!(post.grep_regex);
        assert!(post.matches_commit(&commit("feat: OAuth2 login", "Alice", "aaa111")));
        assert!(post.matches_commit(&commit("feat: oauth99 login", "Alice", "aaa112")));
        assert!(!post.matches_commit(&commit("feat: OAuth login", "Alice", "aaa113")));

        // Combined with grep-case: regex becomes case-sensitive.
        let sensitive =
            CommitFilter::parse(r#"OAuth[0-9]+ grep-regex grep-case"#).for_post_filter();
        assert!(sensitive.matches_commit(&commit("feat: OAuth2 login", "Alice", "aaa111")));
        assert!(!sensitive.matches_commit(&commit("feat: oauth2 login", "Alice", "aaa112")));
    }

    #[test]
    fn test_free_text_invert_grep() {
        let filter = CommitFilter::parse("wip invert-grep");
        let post = filter.for_post_filter();
        assert!(post.invert_grep);
        assert!(!post.matches_commit(&commit("WIP: draft", "Alice", "aaa111")));
        assert!(post.matches_commit(&commit("feat: ready", "Alice", "aaa112")));

        // Combined with grep-regex and grep-case.
        let regex_invert =
            CommitFilter::parse(r#"^WIP: grep-regex grep-case invert-grep"#).for_post_filter();
        assert!(!regex_invert.matches_commit(&commit("WIP: draft", "Alice", "aaa111")));
        assert!(regex_invert.matches_commit(&commit("wip: draft", "Alice", "aaa112")));
        assert!(regex_invert.matches_commit(&commit("feat: ready", "Alice", "aaa113")));
    }

    #[test]
    fn test_explicit_grep_with_free_text_does_not_invert_free_text() {
        let filter = CommitFilter::parse("grep:wip oauth invert-grep");
        assert!(filter.invert_grep);
        let post = filter.for_post_filter();
        // `invert-grep` was already applied to `grep:wip` in git log pushdown,
        // so post-filter must not also invert the free-text `oauth` predicate.
        assert!(!post.invert_grep);
        assert!(post.matches_commit(&commit("feat: oauth flow", "Alice", "aaa111")));
        assert!(!post.matches_commit(&commit("fix: typo", "Alice", "aaa112")));
    }

    #[test]
    fn test_invalid_free_text_regex_validation_and_safe_match() {
        let filter = CommitFilter::parse("[unclosed grep-regex");
        assert!(filter.validate().is_err());
        assert!(!filter.matches_commit(&commit("feat: [unclosed", "Alice", "aaa111")));

        // Even with invert-grep, an invalid regex must fail validation and never match.
        let inverted = CommitFilter::parse("[unclosed grep-regex invert-grep");
        assert!(inverted.validate().is_err());
        assert!(!inverted.matches_commit(&commit("feat: anything", "Alice", "aaa111")));
    }
}
