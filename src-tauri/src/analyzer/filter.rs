use crate::graph::RawCommitNode;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Which part of a commit a structured text query searches.
///
/// Mirrors `CommitSearchScope` in `src/lib/graph/commitFilter.ts`
/// (`enum-variant-contract.test.ts` pins both sides).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommitSearchScope {
    /// Commit subject line only.
    #[default]
    Summary,
    /// Full commit message (subject + body) via `git log --grep`.
    Message,
    /// Pickaxe literal change count (`git log -S`).
    PickaxeLiteral,
    /// Pickaxe diff regex (`git log -G`).
    PickaxeRegex,
}

/// Commit-graph merge topology mode pushed down to `git log`.
///
/// Mirrors `CommitTopology` in `src/lib/graph/commitFilter.ts`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommitTopology {
    /// All reachable commits.
    #[default]
    All,
    /// Follow only the first parent upon seeing a merge (`--first-parent`).
    FirstParent,
    /// Exclude merge commits (`--no-merges`).
    NoMerges,
    /// Include only merge commits (`--merges`).
    MergesOnly,
}

/// Commit signature filter applied via conditional `%G?` formatting.
///
/// Mirrors `CommitSignatureFilter` in `src/lib/graph/commitFilter.ts`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommitSignatureFilter {
    /// Do not inspect signatures (zero GPG overhead).
    #[default]
    Any,
    /// Valid signature (`%G?` is `G` or `U`).
    Good,
    /// Bad, expired, revoked, or unverifiable signature (`B`, `X`, `Y`, `R`, `E`).
    Bad,
    /// Unsigned commit (`%G?` is `N`).
    Unsigned,
}

impl CommitSignatureFilter {
    /// Returns whether a git `%G?` code satisfies this signature filter.
    pub fn matches_code(self, code: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Good => matches!(code, Some("G" | "U")),
            Self::Bad => matches!(code, Some("B" | "X" | "Y" | "R" | "E")),
            Self::Unsigned => matches!(code, Some("N") | None),
        }
    }
}

/// Typed structured filter accepted by `cmd_get_commit_graph`.
///
/// Every field maps directly to a `git log` pushdown flag (plus post-walk
/// verification for `Summary`-only matching and `%G?` signature verdicts) so
/// paths and authors with spaces never rely on whitespace tokenization.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitGraphFilterInput {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub search_scope: CommitSearchScope,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub date_from: Option<String>,
    #[serde(default)]
    pub date_to: Option<String>,
    #[serde(default)]
    pub topology: CommitTopology,
    #[serde(default)]
    pub signature: CommitSignatureFilter,
}

impl CommitGraphFilterInput {
    /// Canonicalizes whitespace and removes empty/duplicate entries so cache
    /// keys and `view_key` hashes agree on semantically identical filters.
    pub fn normalized(&self) -> Self {
        let mut authors = Vec::new();
        for raw in &self.authors {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !authors.iter().any(|a| a == trimmed) {
                authors.push(trimmed.to_string());
            }
        }
        let mut paths = Vec::new();
        for raw in &self.paths {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !paths.iter().any(|p| p == trimmed) {
                paths.push(trimmed.to_string());
            }
        }
        Self {
            text: self.text.trim().to_string(),
            search_scope: self.search_scope,
            regex: self.regex,
            case_sensitive: self.case_sensitive,
            authors,
            paths,
            date_from: self
                .date_from
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            date_to: self
                .date_to
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            topology: self.topology,
            signature: self.signature,
        }
    }

    /// True when no structured facet or search text is active.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.search_scope == CommitSearchScope::Summary
            && !self.regex
            && !self.case_sensitive
            && self.authors.iter().all(|a| a.trim().is_empty())
            && self.paths.iter().all(|p| p.trim().is_empty())
            && self
                .date_from
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && self
                .date_to
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && self.topology == CommitTopology::All
            && self.signature == CommitSignatureFilter::Any
    }

    /// Validates date bounds and regular expressions before spawning `git log`.
    /// Returns a map of field name -> human-readable error message on failure.
    pub fn validate(&self) -> Result<(), BTreeMap<String, String>> {
        let mut errors = BTreeMap::new();
        let text = self.text.trim();
        let uses_regex = self.regex || self.search_scope == CommitSearchScope::PickaxeRegex;

        if !text.is_empty() && uses_regex {
            if let Err(err) = RegexBuilder::new(text)
                .case_insensitive(!self.case_sensitive)
                .build()
            {
                errors.insert(
                    "text".to_string(),
                    format!("Invalid regular expression: {err}"),
                );
            }
        }

        let from_key = match self
            .date_from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match parse_comparable_date(raw, false) {
                Some(key) => Some(key),
                None => {
                    errors.insert(
                        "dateFrom".to_string(),
                        "Enter a valid start date (YYYY-MM-DD).".to_string(),
                    );
                    None
                }
            },
            None => None,
        };

        let to_key = match self
            .date_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match parse_comparable_date(raw, true) {
                Some(key) => Some(key),
                None => {
                    errors.insert(
                        "dateTo".to_string(),
                        "Enter a valid end date (YYYY-MM-DD).".to_string(),
                    );
                    None
                }
            },
            None => None,
        };

        if let (Some(from), Some(to)) = (from_key, to_key) {
            if to < from {
                errors.insert(
                    "dateRange".to_string(),
                    "End date must be on or after the start date.".to_string(),
                );
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Returns true if `assemble_commit_graph` needs to run post-walk
    /// predicates (currently `Summary`-only text matching after `--grep`
    /// pushdown, or `%G?` signature filtering).
    pub fn needs_post_walk_filter(&self) -> bool {
        let has_summary_text =
            !self.text.trim().is_empty() && self.search_scope == CommitSearchScope::Summary;
        has_summary_text || self.signature != CommitSignatureFilter::Any
    }

    /// Evaluates post-walk predicates on a commit returned by `git log`.
    pub fn matches_post_walk(&self, commit: &RawCommitNode) -> bool {
        if self.signature != CommitSignatureFilter::Any
            && !self
                .signature
                .matches_code(commit.signature_status.as_deref())
        {
            return false;
        }
        let text = self.text.trim();
        if !text.is_empty() && self.search_scope == CommitSearchScope::Summary {
            if self.regex {
                let Ok(re) = RegexBuilder::new(text)
                    .case_insensitive(!self.case_sensitive)
                    .build()
                else {
                    return false;
                };
                if !re.is_match(&commit.summary) {
                    return false;
                }
            } else if self.case_sensitive {
                if !commit.summary.contains(text) {
                    return false;
                }
            } else if !commit.summary.to_lowercase().contains(&text.to_lowercase()) {
                return false;
            }
        }
        true
    }
}

/// Parses a `YYYY-MM-DD` date or ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS...`)
/// into a comparable `(year, month, day, hour, minute, second)` tuple in UTC
/// (or local wall-clock when no offset is given), returning `None` if invalid.
fn parse_comparable_date(raw: &str, end_of_day: bool) -> Option<(i32, u32, u32, u32, u32, u32)> {
    if raw.len() == 10 {
        let (y, m, d) = parse_ymd(raw)?;
        return Some(if end_of_day {
            (y, m, d, 23, 59, 59)
        } else {
            (y, m, d, 0, 0, 0)
        });
    }
    if raw.len() >= 19 && raw.as_bytes().get(10) == Some(&b'T') {
        let (y, m, d) = parse_ymd(&raw[..10])?;
        let time_part = &raw[11..19];
        if time_part.as_bytes().get(2) != Some(&b':') || time_part.as_bytes().get(5) != Some(&b':')
        {
            return None;
        }
        let hh: u32 = time_part[0..2].parse().ok()?;
        let mm: u32 = time_part[3..5].parse().ok()?;
        let ss: u32 = time_part[6..8].parse().ok()?;
        if hh > 23 || mm > 59 || ss > 59 {
            return None;
        }
        let rest = &raw[19..];
        let tz_part = if let Some(after_dot) = rest.strip_prefix('.') {
            let digits = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits == 0 {
                return None;
            }
            &after_dot[digits..]
        } else {
            rest
        };
        let valid_tz = tz_part.is_empty()
            || tz_part == "Z"
            || (tz_part.len() == 6
                && matches!(tz_part.as_bytes()[0], b'+' | b'-')
                && tz_part.as_bytes()[3] == b':'
                && tz_part[1..3].parse::<u32>().is_ok_and(|h| h <= 23)
                && tz_part[4..6].parse::<u32>().is_ok_and(|m| m <= 59));
        if !valid_tz {
            return None;
        }
        return Some((y, m, d, hh, mm, ss));
    }
    None
}

fn parse_ymd(raw: &str) -> Option<(i32, u32, u32)> {
    if raw.len() != 10 || raw.as_bytes()[4] != b'-' || raw.as_bytes()[7] != b'-' {
        return None;
    }
    let y: i32 = raw[0..4].parse().ok()?;
    let m: u32 = raw[5..7].parse().ok()?;
    let d: u32 = raw[8..10].parse().ok()?;
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || d < 1 {
        return None;
    }
    let max_day = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if d > max_day {
        return None;
    }
    Some((y, m, d))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    pub sha: Option<String>,
    pub commit_type: Option<String>,
    /// `date:YYYY-MM-DD` token. Consumed so it cannot fall through to free
    /// text (which would match nothing). Matching itself is a client concern:
    /// Pulse and the Graph filter by *local* calendar day, which this process
    /// cannot reconstruct without the user's timezone.
    pub date: Option<String>,
    pub text: String,
}

impl CommitFilter {
    /// Parses queries such as `author:alice path:src/ feat: sha:abc123 oauth`.
    pub fn parse(query: &str) -> Self {
        let mut filter = CommitFilter::default();
        let mut free = Vec::new();

        for token in query.split_whitespace() {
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
                    free.push(token.to_string());
                }
            } else {
                free.push(token.to_string());
            }
        }

        filter.text = free.join(" ").to_lowercase();
        filter
    }

    pub fn is_empty(&self) -> bool {
        self.author.is_none()
            && self.path.is_none()
            && self.sha.is_none()
            && self.commit_type.is_none()
            && self.date.is_none()
            && self.text.is_empty()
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
            signature_status: None,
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
    fn structured_filter_validates_regex_and_date_range() {
        let bad_regex = CommitGraphFilterInput {
            text: "[unclosed".to_string(),
            regex: true,
            ..Default::default()
        };
        let err = bad_regex.validate().expect_err("invalid regex must fail");
        assert!(err.contains_key("text"));

        let bad_pickaxe_regex = CommitGraphFilterInput {
            text: "(unclosed".to_string(),
            search_scope: CommitSearchScope::PickaxeRegex,
            ..Default::default()
        };
        let err = bad_pickaxe_regex
            .validate()
            .expect_err("pickaxe regex must validate even when regex flag is false");
        assert!(err.contains_key("text"));

        let inverted_dates = CommitGraphFilterInput {
            date_from: Some("2026-09-15".to_string()),
            date_to: Some("2026-09-10".to_string()),
            ..Default::default()
        };
        let err = inverted_dates
            .validate()
            .expect_err("inverted date range must fail");
        assert!(err.contains_key("dateRange"));

        let invalid_calendar_date = CommitGraphFilterInput {
            date_from: Some("2026-02-30".to_string()),
            ..Default::default()
        };
        let err = invalid_calendar_date
            .validate()
            .expect_err("Feb 30 must fail");
        assert!(err.contains_key("dateFrom"));

        let valid = CommitGraphFilterInput {
            text: "^feat\\(".to_string(),
            search_scope: CommitSearchScope::Message,
            regex: true,
            date_from: Some("2026-09-01".to_string()),
            date_to: Some("2026-09-14".to_string()),
            ..Default::default()
        };
        assert!(valid.validate().is_ok());
    }

    #[test]
    fn structured_filter_signature_verdict_matching() {
        assert!(CommitSignatureFilter::Good.matches_code(Some("G")));
        assert!(CommitSignatureFilter::Good.matches_code(Some("U")));
        assert!(!CommitSignatureFilter::Good.matches_code(Some("B")));
        assert!(!CommitSignatureFilter::Good.matches_code(Some("N")));

        assert!(CommitSignatureFilter::Bad.matches_code(Some("B")));
        assert!(CommitSignatureFilter::Bad.matches_code(Some("X")));
        assert!(CommitSignatureFilter::Bad.matches_code(Some("R")));
        assert!(!CommitSignatureFilter::Bad.matches_code(Some("G")));

        assert!(CommitSignatureFilter::Unsigned.matches_code(Some("N")));
        assert!(CommitSignatureFilter::Unsigned.matches_code(None));
        assert!(!CommitSignatureFilter::Unsigned.matches_code(Some("G")));
    }
}
