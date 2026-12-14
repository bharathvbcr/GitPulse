use crate::graph::RawCommitNode;
use serde::{Deserialize, Serialize};

/// Line-range history filter parsed from `lines:"start,end:path"` (or `lines:start,end:path`),
/// forwarded to `git log -L <start>,<end>:<path>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineRangeFilter {
    pub start: usize,
    pub end: usize,
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommitFilter {
    pub author: Option<String>,
    /// `path:` query token. Deliberately NOT consulted by
    /// [`CommitFilter::matches_commit`]: its only caller
    /// (`cmd_get_commit_graph`) hands it to the history walk itself
    /// (`GitReader::read_commit_history_paged`), so git limits the log to that
    /// path AND rewrites each survivor's parents to its nearest surviving
    /// ancestors — connectivity a per-commit check here could never restore.
    /// The rows reaching this filter are therefore already path-limited.
    pub path: Option<String>,
    /// `follow:true` token: enables `--follow` rename tracking when paired with `path:`.
    #[serde(default)]
    pub follow: bool,
    /// `pickaxe:"..."` token: forwarded to `git log -S <pattern>`.
    #[serde(default)]
    pub pickaxe: Option<String>,
    /// `regex:"..."` token: forwarded to `git log -G <pattern>`.
    #[serde(default)]
    pub regex: Option<String>,
    /// `lines:"start,end:path"` token: forwarded to `git log -L <start>,<end>:<path>`.
    #[serde(default)]
    pub lines: Option<LineRangeFilter>,
    pub sha: Option<String>,
    pub commit_type: Option<String>,
    /// `date:YYYY-MM-DD` token. Consumed so it cannot fall through to free
    /// text (which would match nothing). Matching itself is a client concern:
    /// Pulse and the Graph filter by *local* calendar day, which this process
    /// cannot reconstruct without the user's timezone.
    pub date: Option<String>,
    pub text: String,
}

/// Splits a filter query into tokens while preserving double-quoted segments
/// (including `key:"value with spaces"`). Backslashes escape `"` and `\` inside
/// quoted segments; an unclosed trailing quote consumes to end of input.
fn tokenize_query(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut saw_token = false;
    let mut chars = query.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '\\' => {
                    if let Some(&next) = chars.peek() {
                        if next == '"' || next == '\\' {
                            current.push(chars.next().unwrap());
                        } else {
                            current.push('\\');
                        }
                    } else {
                        current.push('\\');
                    }
                }
                '"' => {
                    in_quotes = false;
                }
                _ => {
                    current.push(ch);
                }
            }
        } else if ch.is_whitespace() {
            if saw_token {
                tokens.push(std::mem::take(&mut current));
                saw_token = false;
            }
        } else if ch == '"' {
            in_quotes = true;
            saw_token = true;
        } else {
            current.push(ch);
            saw_token = true;
        }
    }

    if saw_token {
        tokens.push(current);
    }

    tokens
}

fn parse_line_range(value: &str) -> Option<LineRangeFilter> {
    let (range, path) = value.split_once(':')?;
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    let (start_str, end_str) = range.split_once(',')?;
    let start: usize = start_str.trim().parse().ok()?;
    let end: usize = end_str.trim().parse().ok()?;
    if start == 0 || end < start {
        return None;
    }
    Some(LineRangeFilter {
        start,
        end,
        path: path.to_string(),
    })
}

impl CommitFilter {
    /// Parses queries such as `author:alice path:"src/my file.rs" follow:true pickaxe:"token" lines:"10,40:src/auth.rs" feat: sha:abc123 oauth`.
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
            } else if let Some(value) = token.strip_prefix("follow:") {
                match value.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => filter.follow = true,
                    "false" | "0" | "no" => filter.follow = false,
                    _ => {}
                }
            } else if let Some(value) = token.strip_prefix("pickaxe:") {
                if !value.is_empty() {
                    filter.pickaxe = Some(value.to_string());
                }
            } else if let Some(value) = token.strip_prefix("regex:") {
                if !value.is_empty() {
                    filter.regex = Some(value.to_string());
                }
            } else if let Some(value) = token.strip_prefix("lines:") {
                if let Some(parsed) = parse_line_range(value) {
                    filter.lines = Some(parsed);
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
            } else if !token.is_empty() {
                free.push(token);
            }
        }

        filter.text = free.join(" ").to_lowercase();
        filter
    }

    pub fn is_empty(&self) -> bool {
        self.author.is_none()
            && self.path.is_none()
            && !self.follow
            && self.pickaxe.is_none()
            && self.regex.is_none()
            && self.lines.is_none()
            && self.sha.is_none()
            && self.commit_type.is_none()
            && self.date.is_none()
            && self.text.is_empty()
    }

    /// True when the filter activates git-level investigation flags
    /// (`--follow`, `-S`, `-G`, or `-L`) beyond plain path filtering.
    pub fn has_investigation_flags(&self) -> bool {
        (self.follow && self.path.is_some())
            || self.pickaxe.is_some()
            || self.regex.is_some()
            || self.lines.is_some()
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
            path_at_commit: None,
            line_patch: None,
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
    fn test_parse_quoted_path_and_follow() {
        let filter = CommitFilter::parse(r#"path:"docs/my notes.md" follow:true"#);
        assert_eq!(filter.path.as_deref(), Some("docs/my notes.md"));
        assert!(filter.follow);
        assert!(filter.text.is_empty());
        assert!(filter.has_investigation_flags());
        assert!(!filter.is_empty());
    }

    #[test]
    fn test_parse_pickaxe_and_regex_tokens() {
        let filter =
            CommitFilter::parse(r#"author:alice pickaxe:"auth token" regex:"fn\s+verify""#);
        assert_eq!(filter.author.as_deref(), Some("alice"));
        assert_eq!(filter.pickaxe.as_deref(), Some("auth token"));
        assert_eq!(filter.regex.as_deref(), Some(r#"fn\s+verify"#));
        assert!(filter.text.is_empty());
        assert!(filter.has_investigation_flags());
    }

    #[test]
    fn test_parse_escaped_quotes_in_tokens() {
        let filter = CommitFilter::parse(r#"pickaxe:"say \"hello\" \\ world""#);
        assert_eq!(filter.pickaxe.as_deref(), Some(r#"say "hello" \ world"#));
    }

    #[test]
    fn test_parse_lines_token_and_spaces_in_path() {
        let filter = CommitFilter::parse(r#"lines:"10,40:src/my module/auth.rs" author:bob"#);
        assert_eq!(
            filter.lines,
            Some(LineRangeFilter {
                start: 10,
                end: 40,
                path: "src/my module/auth.rs".to_string(),
            })
        );
        assert_eq!(filter.author.as_deref(), Some("bob"));
        assert!(filter.text.is_empty());
        assert!(filter.has_investigation_flags());
    }

    #[test]
    fn test_malformed_lines_token_is_ignored_without_becoming_free_text() {
        let filter = CommitFilter::parse("lines:0,10:a.rs");
        assert!(filter.lines.is_none());
        assert!(filter.text.is_empty());

        let filter = CommitFilter::parse("lines:20,10:a.rs");
        assert!(filter.lines.is_none());
        assert!(filter.text.is_empty());

        let filter = CommitFilter::parse("lines:10,20:");
        assert!(filter.lines.is_none());
        assert!(filter.text.is_empty());
    }

    #[test]
    fn test_unclosed_quote_consumes_gracefully() {
        let filter = CommitFilter::parse(r#"path:"docs/my notes.md"#);
        assert_eq!(filter.path.as_deref(), Some("docs/my notes.md"));
        assert!(filter.text.is_empty());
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
}
