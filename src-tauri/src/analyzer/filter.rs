use crate::graph::RawCommitNode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFilter {
    pub author: Option<String>,
    /// `path:` query token. Deliberately NOT consulted by
    /// [`CommitFilter::matches_commit`]: its only caller
    /// (`cmd_get_commit_graph`) hands it to the history walk itself
    /// (`GitReader::read_commit_history_filtered`), so git limits the log to
    /// that path AND (unless `--follow` or `-L` is active) rewrites each
    /// survivor's parents to its nearest surviving ancestors — connectivity a
    /// per-commit check here could never restore.
    /// The rows reaching this filter are therefore already path-limited.
    pub path: Option<String>,
    /// `pickaxe:<text>` token, passed to `git log -S<text>`.
    pub pickaxe: Option<String>,
    /// `diff:<regex>` token, passed to `git log -G<regex>`.
    pub diff_regex: Option<String>,
    /// `follow:true` token, passed to `git log --follow` (requires `path:`).
    pub follow: bool,
    /// `lines:<start>-<end>` token, passed to `git log -L<start>,<end>:<path>` (requires `path:`).
    pub lines: Option<(usize, usize)>,
    pub sha: Option<String>,
    pub commit_type: Option<String>,
    /// `date:YYYY-MM-DD` token. Consumed so it cannot fall through to free
    /// text (which would match nothing). Matching itself is a client concern:
    /// Pulse and the Graph filter by *local* calendar day, which this process
    /// cannot reconstruct without the user's timezone.
    pub date: Option<String>,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedToken {
    /// Raw text before the first double quote (used to detect `key:` prefixes
    /// only when the prefix itself was unquoted).
    leading_unquoted: String,
    /// Full unescaped token value with surrounding/inline double quotes removed.
    text: String,
    /// True if the token began with a double quote (so `"feat:"` stays free text).
    starts_quoted: bool,
}

fn tokenize_query(query: &str) -> Result<Vec<ParsedToken>, String> {
    let mut tokens = Vec::new();
    let mut chars = query.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }

        let starts_quoted = ch == '"';
        let mut leading_unquoted = String::new();
        let mut text = String::new();
        let mut seen_quote = false;
        let mut in_quotes = false;

        while let Some(&c) = chars.peek() {
            if in_quotes {
                chars.next();
                match c {
                    '"' => {
                        in_quotes = false;
                    }
                    '\\' => {
                        if let Some(&next) = chars.peek() {
                            if next == '"' || next == '\\' {
                                chars.next();
                                text.push(next);
                            } else {
                                // Preserve regex escapes like \s, \d, \w inside quoted diff: values.
                                text.push('\\');
                            }
                        } else {
                            text.push('\\');
                        }
                    }
                    other => text.push(other),
                }
            } else if c.is_whitespace() {
                break;
            } else if c == '"' {
                chars.next();
                in_quotes = true;
                seen_quote = true;
            } else {
                chars.next();
                if !seen_quote {
                    leading_unquoted.push(c);
                }
                text.push(c);
            }
        }

        if in_quotes {
            return Err(
                "Unclosed quote in filter query — close the double quote (\").".to_string(),
            );
        }

        tokens.push(ParsedToken {
            leading_unquoted,
            text,
            starts_quoted,
        });
    }

    Ok(tokens)
}

fn parse_line_range(value: &str) -> Result<(usize, usize), String> {
    let Some((start_raw, end_raw)) = value.split_once('-') else {
        return Err(
            "Invalid lines: range — expected lines:<start>-<end> (for example lines:10-40)."
                .to_string(),
        );
    };
    if end_raw.contains('-') || start_raw.is_empty() || end_raw.is_empty() {
        return Err(
            "Invalid lines: range — expected lines:<start>-<end> (for example lines:10-40)."
                .to_string(),
        );
    }
    let start = start_raw.parse::<usize>().map_err(|_| {
        "Invalid lines: range — start and end must be positive line numbers (for example lines:10-40)."
            .to_string()
    })?;
    let end = end_raw.parse::<usize>().map_err(|_| {
        "Invalid lines: range — start and end must be positive line numbers (for example lines:10-40)."
            .to_string()
    })?;
    if start == 0 || end < start {
        return Err(
            "Invalid lines: range — start must be at least 1 and less than or equal to end."
                .to_string(),
        );
    }
    Ok((start, end))
}

impl CommitFilter {
    /// Parses queries such as `author:alice path:"src/my file.ts" follow:true pickaxe:parseConfig feat: sha:abc123 oauth`.
    ///
    /// Returns a clear inline validation error for unclosed quotes, malformed
    /// `lines:` ranges, or invalid operator usage rather than silently falling
    /// back to free-text search.
    pub fn parse(query: &str) -> Result<Self, String> {
        let mut filter = CommitFilter::default();
        let mut free = Vec::new();

        for token in tokenize_query(query)? {
            let prefix_src = if token.starts_quoted {
                ""
            } else {
                token.leading_unquoted.as_str()
            };

            if prefix_src.starts_with("author:") {
                let value = &token.text["author:".len()..];
                if !value.is_empty() {
                    filter.author = Some(value.to_lowercase());
                }
            } else if prefix_src.starts_with("path:") {
                let value = &token.text["path:".len()..];
                if !value.is_empty() {
                    filter.path = Some(value.to_string());
                }
            } else if prefix_src.starts_with("pickaxe:") {
                let value = &token.text["pickaxe:".len()..];
                if value.is_empty() {
                    return Err(
                        "pickaxe: requires a search term (for example pickaxe:parseConfig)."
                            .to_string(),
                    );
                }
                filter.pickaxe = Some(value.to_string());
            } else if prefix_src.starts_with("diff:") {
                let value = &token.text["diff:".len()..];
                if value.is_empty() {
                    return Err(
                        "diff: requires a regular expression (for example diff:parseConfig.*)."
                            .to_string(),
                    );
                }
                filter.diff_regex = Some(value.to_string());
            } else if prefix_src.starts_with("follow:") {
                let value = &token.text["follow:".len()..];
                match value.to_lowercase().as_str() {
                    "true" => filter.follow = true,
                    "false" => filter.follow = false,
                    _ => {
                        return Err(
                            "Invalid follow: value — expected follow:true or follow:false."
                                .to_string(),
                        );
                    }
                }
            } else if prefix_src.starts_with("lines:") {
                let value = &token.text["lines:".len()..];
                filter.lines = Some(parse_line_range(value)?);
            } else if prefix_src.starts_with("sha:") {
                let value = &token.text["sha:".len()..];
                if !value.is_empty() {
                    filter.sha = Some(value.to_lowercase());
                }
            } else if prefix_src.starts_with("type:") {
                let value = &token.text["type:".len()..];
                if !value.is_empty() {
                    filter.commit_type = Some(value.to_lowercase());
                }
            } else if prefix_src.starts_with("date:") {
                let value = &token.text["date:".len()..];
                if !value.is_empty() {
                    filter.date = Some(value.to_string());
                }
            } else if !token.starts_quoted && token.text.ends_with(':') {
                let kind = token.text.trim_end_matches(':').to_lowercase();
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
                    free.push(token.text);
                }
            } else {
                free.push(token.text);
            }
        }

        if filter.lines.is_some() && filter.path.is_none() {
            return Err(
                "lines: requires a path: filter (for example path:src/main.rs lines:10-40)."
                    .to_string(),
            );
        }
        if filter.follow && filter.path.is_none() {
            return Err(
                "follow:true requires a path: filter (for example follow:true path:src/main.rs)."
                    .to_string(),
            );
        }
        if filter.lines.is_some() && filter.follow {
            return Err(
                "lines: cannot be combined with follow:true (line history already tracks line movement)."
                    .to_string(),
            );
        }

        filter.text = free.join(" ").to_lowercase();
        Ok(filter)
    }

    pub fn is_empty(&self) -> bool {
        self.author.is_none()
            && self.path.is_none()
            && self.pickaxe.is_none()
            && self.diff_regex.is_none()
            && !self.follow
            && self.lines.is_none()
            && self.sha.is_none()
            && self.commit_type.is_none()
            && self.date.is_none()
            && self.text.is_empty()
    }

    /// True when the query activates a `git log` walk modifier that cannot
    /// share the unfiltered chunk cache (`-S`, `-G`, `--follow`, or `-L`).
    pub fn has_walk_modifiers(&self) -> bool {
        self.pickaxe.is_some() || self.diff_regex.is_some() || self.follow || self.lines.is_some()
    }

    /// True when Git cannot reliably combine this walk with multi-ref
    /// `--topo-order --parents` graphs, so the Commit Graph renders a linear
    /// commit list instead of parent-rewritten merge lanes.
    pub fn is_linear_walk(&self) -> bool {
        self.follow || self.lines.is_some()
    }

    pub fn matches_commit(&self, commit: &RawCommitNode) -> bool {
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
            let hay = format!(
                "{} {} {} {}",
                commit.summary.to_lowercase(),
                commit.author_name.to_lowercase(),
                commit.author_email.to_lowercase(),
                commit.id.to_lowercase()
            );
            for word in self.text.split_whitespace() {
                if !hay.contains(word) {
                    return false;
                }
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
        let filter = CommitFilter::parse("author:Alice feat: oauth sha:abc123").unwrap();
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
        let filter = CommitFilter::parse("date:2026-09-02").unwrap();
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
        let filter = CommitFilter::parse("author:alice feat:").unwrap();
        assert!(filter.matches_commit(&commit("feat: add login", "Alice", "aaa111")));
        assert!(filter.matches_commit(&commit("feat!: breaking api change", "Alice", "aaa112")));
        assert!(filter.matches_commit(&commit("feat(auth)!: breaking login", "Alice", "aaa113")));
        assert!(!filter.matches_commit(&commit("fix: typo", "Alice", "aaa111")));
        assert!(!filter.matches_commit(&commit("feat: add login", "Bob", "aaa111")));
    }

    #[test]
    fn test_matches_multiword_free_text() {
        let filter = CommitFilter::parse("alice oauth").unwrap();
        assert!(filter.matches_commit(&commit("feat: oauth flow", "Alice", "aaa111")));
        assert!(!filter.matches_commit(&commit("feat: oauth flow", "Bob", "aaa111")));
    }

    #[test]
    fn test_parse_quoted_paths_and_new_operators() {
        let filter =
            CommitFilter::parse(r#"follow:true path:"src/my file.ts" pickaxe:"parse config""#)
                .unwrap();
        assert!(filter.follow);
        assert_eq!(filter.path.as_deref(), Some("src/my file.ts"));
        assert_eq!(filter.pickaxe.as_deref(), Some("parse config"));
        assert!(filter.has_walk_modifiers());
        assert!(filter.is_linear_walk());
        assert!(filter.text.is_empty());
        assert!(!filter.is_empty());

        let diff_filter =
            CommitFilter::parse(r#"diff:"fn\s+parseConfig" author:"Jane Doe""#).unwrap();
        assert_eq!(diff_filter.diff_regex.as_deref(), Some(r"fn\s+parseConfig"));
        assert_eq!(diff_filter.author.as_deref(), Some("jane doe"));
        assert!(diff_filter.has_walk_modifiers());
        assert!(!diff_filter.is_linear_walk());

        let lines_filter = CommitFilter::parse(r#"path:"docs/my notes.md" lines:10-42"#).unwrap();
        assert_eq!(lines_filter.path.as_deref(), Some("docs/my notes.md"));
        assert_eq!(lines_filter.lines, Some((10, 42)));
        assert!(lines_filter.has_walk_modifiers());
        assert!(lines_filter.is_linear_walk());
    }

    #[test]
    fn test_rejects_unclosed_quotes_and_malformed_ranges() {
        let err = CommitFilter::parse(r#"path:"src/my file.ts"#).unwrap_err();
        assert!(err.to_lowercase().contains("unclosed quote"), "{err}");

        for bad in [
            "path:a.rs lines:",
            "path:a.rs lines:10",
            "path:a.rs lines:10-",
            "path:a.rs lines:-10",
            "path:a.rs lines:0-10",
            "path:a.rs lines:20-10",
            "path:a.rs lines:abc-def",
            "path:a.rs lines:1-2-3",
        ] {
            let err = CommitFilter::parse(bad).unwrap_err();
            assert!(
                err.contains("lines:"),
                "expected lines: error for {bad}, got {err}"
            );
        }

        assert!(CommitFilter::parse("lines:1-5").is_err());
        assert!(CommitFilter::parse("follow:true").is_err());
        assert!(CommitFilter::parse("follow:maybe path:a.rs").is_err());
        assert!(CommitFilter::parse("follow:true path:a.rs lines:1-5").is_err());
        assert!(CommitFilter::parse("pickaxe:").is_err());
        assert!(CommitFilter::parse("diff:").is_err());
    }
}
