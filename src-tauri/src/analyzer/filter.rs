use crate::graph::RawCommitNode;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};

/// Merge topology predicate for `git log`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeFilter {
    Only,
    No,
}

/// GPG / SSH commit signature status predicate (`%G?`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignedFilter {
    Good,
    Bad,
    Unsigned,
}

/// Structured git-native filter specification passed to `GitReader::read_commit_history_paged`
/// and `history_log_args`.
///
/// Every predicate here is pushed directly into `git log` so git filters across
/// the full repository history and rewrites parents (`--parents`) to keep
/// surviving commits connected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct HistoryFilterSpec {
    pub path: Option<String>,
    pub author: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub first_parent: bool,
    pub merges: Option<MergeFilter>,
    pub grep: Vec<String>,
    pub pickaxe: Option<String>,
    pub diff_regex: Option<String>,
    pub regex: bool,
    pub case_sensitive: bool,
    /// When true, `git log` emits `%G?` in its record format so signature
    /// predicates can be evaluated without paying GPG verification cost on
    /// unfiltered walks.
    pub include_signature: bool,
}

impl HistoryFilterSpec {
    /// True when any git-native filtering predicate is active (so `--parents`
    /// parent rewriting should be enabled to keep surviving commits connected).
    pub fn has_git_predicates(&self) -> bool {
        self.path.is_some()
            || self.author.is_some()
            || self.since.is_some()
            || self.until.is_some()
            || self.first_parent
            || self.merges.is_some()
            || !self.grep.is_empty()
            || self.pickaxe.is_some()
            || self.diff_regex.is_some()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFilter {
    pub author: Option<String>,
    /// `path:` query token. Handed to `GitReader::read_commit_history_paged`
    /// so git limits the log to that path and rewrites parents.
    pub path: Option<String>,
    pub sha: Option<String>,
    pub commit_type: Option<String>,
    /// `date:YYYY-MM-DD` token, resolved to exact local-day `--since`/`--until`
    /// timestamps via `utc_offset_minutes` in [`Self::to_history_filter_spec`].
    pub date: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub merges: Option<MergeFilter>,
    pub first_parent: bool,
    pub grep: Option<String>,
    pub body: Option<String>,
    pub regex: bool,
    pub case_sensitive: bool,
    pub pickaxe: Option<String>,
    pub diff_regex: Option<String>,
    pub signed: Option<SignedFilter>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedToken {
    key: Option<String>,
    value: String,
    raw: String,
}

/// Quote-aware and escape-aware tokenizer for commit filter queries.
///
/// - Splits on ASCII/Unicode whitespace outside double quotes.
/// - Preserves whitespace inside `"..."` so `author:"Jane Doe"` and
///   `path:"src/my file.rs"` stay single tokens.
/// - Unescapes `\"` and `\\` inside quotes while preserving other backslash
///   sequences (such as `\d`, `\b`, `\s`) so regular expressions stay intact.
/// - Outside quotes, `\ ` keeps a literal space inside the token.
fn tokenize_query(query: &str) -> Vec<ParsedToken> {
    let mut tokens = Vec::new();
    let mut chars = query.chars().peekable();

    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }

        let mut key: Option<String> = None;
        let mut value = String::new();
        let mut raw = String::new();
        let mut in_quotes = false;
        let mut saw_quote = false;

        while let Some(&ch) = chars.peek() {
            if !in_quotes && ch.is_whitespace() {
                break;
            }
            chars.next();

            if in_quotes {
                if ch == '\\' {
                    if let Some(&next) = chars.peek() {
                        if next == '"' || next == '\\' {
                            chars.next();
                            value.push(next);
                            raw.push(next);
                            continue;
                        }
                    }
                    value.push('\\');
                    raw.push('\\');
                } else if ch == '"' {
                    in_quotes = false;
                } else {
                    value.push(ch);
                    raw.push(ch);
                }
            } else if ch == '"' {
                in_quotes = true;
                saw_quote = true;
            } else if ch == '\\' {
                if let Some(&next) = chars.peek() {
                    if next == ' ' || next == '"' {
                        chars.next();
                        value.push(next);
                        raw.push(next);
                        continue;
                    }
                }
                value.push('\\');
                raw.push('\\');
            } else if ch == ':' && key.is_none() && !saw_quote && !value.is_empty() {
                key = Some(value.to_lowercase());
                raw.push(':');
                value.clear();
            } else {
                value.push(ch);
                raw.push(ch);
            }
        }

        if key.is_some() || !value.is_empty() {
            tokens.push(ParsedToken { key, value, raw });
        }
    }

    tokens
}

fn parse_bool_flag(value: &str) -> Option<bool> {
    match value.to_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> Option<u32> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if is_leap_year(year) { 29 } else { 28 }),
        _ => None,
    }
}

/// Converts a `YYYY-MM-DD` calendar date and client `utc_offset_minutes`
/// (minutes east of UTC, e.g. `-480` for UTC-08:00, `+330` for UTC+05:30)
/// into exact ISO-8601 local-day `--since` and `--until` bounds.
pub fn resolve_local_day_bounds(
    date: &str,
    utc_offset_minutes: Option<i32>,
) -> Result<(String, String), String> {
    let trimmed = date.trim();
    let mut parts = trimmed.split('-');
    let (Some(y_str), Some(m_str), Some(d_str), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!(
            "Invalid date filter '{trimmed}': expected YYYY-MM-DD."
        ));
    };
    if y_str.len() != 4 || m_str.len() != 2 || d_str.len() != 2 {
        return Err(format!(
            "Invalid date filter '{trimmed}': expected YYYY-MM-DD."
        ));
    }
    let year: i32 = y_str
        .parse()
        .map_err(|_| format!("Invalid year in date filter '{trimmed}'."))?;
    let month: u32 = m_str
        .parse()
        .map_err(|_| format!("Invalid month in date filter '{trimmed}'."))?;
    let day: u32 = d_str
        .parse()
        .map_err(|_| format!("Invalid day in date filter '{trimmed}'."))?;
    let max_day = days_in_month(year, month)
        .ok_or_else(|| format!("Invalid month in date filter '{trimmed}'."))?;
    if day < 1 || day > max_day {
        return Err(format!("Invalid calendar date '{trimmed}'."));
    }

    let offset = utc_offset_minutes.unwrap_or(0).clamp(-840, 840);
    let sign = if offset >= 0 { '+' } else { '-' };
    let abs = offset.abs();
    let hours = abs / 60;
    let mins = abs % 60;
    let tz = format!("{sign}{hours:02}:{mins:02}");
    Ok((
        format!("{trimmed}T00:00:00{tz}"),
        format!("{trimmed}T23:59:59{tz}"),
    ))
}

fn validate_regex_pattern(label: &str, pattern: &str, case_sensitive: bool) -> Result<(), String> {
    RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .map(|_| ())
        .map_err(|err| format!("Invalid regular expression in {label} filter: {err}"))
}

fn validate_git_value(label: &str, value: &str, reject_leading_dash: bool) -> Result<(), String> {
    if value.contains('\0') {
        return Err(format!("Invalid {label} filter: NUL byte is not allowed."));
    }
    if reject_leading_dash && value.trim_start().starts_with('-') {
        return Err(format!(
            "Invalid {label} filter '{value}': value must not start with '-'."
        ));
    }
    Ok(())
}

impl CommitFilter {
    /// Parses queries such as `author:"Jane Doe" path:"docs/Release Notes.md" since:2026-11-01 first-parent:true feat: oauth`.
    pub fn parse(query: &str) -> Self {
        let tokens = tokenize_query(query);
        let mut filter = CommitFilter::default();
        let mut raw_author: Option<String> = None;
        let mut free: Vec<String> = Vec::new();

        for token in tokens {
            match token.key.as_deref() {
                Some("author") => {
                    if !token.value.is_empty() {
                        raw_author = Some(token.value);
                    }
                }
                Some("path") => {
                    if !token.value.is_empty() {
                        filter.path = Some(token.value);
                    }
                }
                Some("sha") => {
                    if !token.value.is_empty() {
                        filter.sha = Some(token.value.to_lowercase());
                    }
                }
                Some("type") => {
                    if !token.value.is_empty() {
                        filter.commit_type = Some(token.value.to_lowercase());
                    }
                }
                Some("date") => {
                    if !token.value.is_empty() {
                        filter.date = Some(token.value);
                    }
                }
                Some("since") => {
                    if !token.value.is_empty() {
                        filter.since = Some(token.value);
                    }
                }
                Some("until") => {
                    if !token.value.is_empty() {
                        filter.until = Some(token.value);
                    }
                }
                Some("merges") => match token.value.to_lowercase().as_str() {
                    "only" => filter.merges = Some(MergeFilter::Only),
                    "no" | "none" | "false" => filter.merges = Some(MergeFilter::No),
                    _ => {}
                },
                Some("first-parent") => {
                    if let Some(flag) = parse_bool_flag(&token.value) {
                        filter.first_parent = flag;
                    }
                }
                Some("grep") => {
                    if !token.value.is_empty() {
                        filter.grep = Some(token.value);
                    }
                }
                Some("body") => {
                    if !token.value.is_empty() {
                        filter.body = Some(token.value);
                    }
                }
                Some("regex") => {
                    if let Some(flag) = parse_bool_flag(&token.value) {
                        filter.regex = flag;
                    }
                }
                Some("case") => match token.value.to_lowercase().as_str() {
                    "sensitive" | "true" | "exact" => filter.case_sensitive = true,
                    "insensitive" | "false" | "ignore" => filter.case_sensitive = false,
                    _ => {}
                },
                Some("pickaxe") => {
                    if !token.value.is_empty() {
                        filter.pickaxe = Some(token.value);
                    }
                }
                Some("diff-regex") => {
                    if !token.value.is_empty() {
                        filter.diff_regex = Some(token.value);
                    }
                }
                Some("signed") => match token.value.to_lowercase().as_str() {
                    "good" | "valid" => filter.signed = Some(SignedFilter::Good),
                    "bad" | "invalid" => filter.signed = Some(SignedFilter::Bad),
                    "unsigned" | "none" | "no" => filter.signed = Some(SignedFilter::Unsigned),
                    _ => {}
                },
                Some(kind)
                    if token.value.is_empty()
                        && matches!(
                            kind,
                            "feat"
                                | "fix"
                                | "chore"
                                | "docs"
                                | "refactor"
                                | "perf"
                                | "test"
                                | "build"
                                | "ci"
                        ) =>
                {
                    filter.commit_type = Some(kind.to_string());
                }
                _ => {
                    free.push(token.raw);
                }
            }
        }

        if let Some(author) = raw_author {
            filter.author = Some(if filter.case_sensitive {
                author
            } else {
                author.to_lowercase()
            });
        }

        let joined = free.join(" ");
        filter.text = if filter.case_sensitive {
            joined
        } else {
            joined.to_lowercase()
        };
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
            && self.merges.is_none()
            && !self.first_parent
            && self.grep.is_none()
            && self.body.is_none()
            && !self.regex
            && !self.case_sensitive
            && self.pickaxe.is_none()
            && self.diff_regex.is_none()
            && self.signed.is_none()
            && self.text.is_empty()
    }

    /// Converts this parsed filter into a validated [`HistoryFilterSpec`] for
    /// `git log` pushdown, resolving `date:YYYY-MM-DD` to local-day bounds and
    /// validating any regular expressions before spawning git.
    pub fn to_history_filter_spec(
        &self,
        utc_offset_minutes: Option<i32>,
    ) -> Result<HistoryFilterSpec, String> {
        let mut since = self.since.clone();
        let mut until = self.until.clone();

        if let Some(ref date) = self.date {
            let (day_start, day_end) = resolve_local_day_bounds(date, utc_offset_minutes)?;
            if since.is_none() {
                since = Some(day_start);
            }
            if until.is_none() {
                until = Some(day_end);
            }
        }

        if let Some(ref s) = since {
            validate_git_value("since", s, true)?;
        }
        if let Some(ref u) = until {
            validate_git_value("until", u, true)?;
        }
        if let Some(ref author) = self.author {
            validate_git_value("author", author, false)?;
            if self.regex {
                validate_regex_pattern("author", author, self.case_sensitive)?;
            }
        }

        let mut grep = Vec::new();
        if let Some(ref pattern) = self.grep {
            validate_git_value("grep", pattern, false)?;
            if self.regex {
                validate_regex_pattern("grep", pattern, self.case_sensitive)?;
            }
            grep.push(pattern.clone());
        }
        if let Some(ref pattern) = self.body {
            validate_git_value("body", pattern, false)?;
            if self.regex {
                validate_regex_pattern("body", pattern, self.case_sensitive)?;
            }
            grep.push(pattern.clone());
        }
        if let Some(ref pickaxe) = self.pickaxe {
            validate_git_value("pickaxe", pickaxe, false)?;
            if self.regex {
                validate_regex_pattern("pickaxe", pickaxe, self.case_sensitive)?;
            }
        }
        if let Some(ref diff_regex) = self.diff_regex {
            validate_git_value("diff-regex", diff_regex, false)?;
            // `git log -G` always interprets its argument as a regular expression.
            validate_regex_pattern("diff-regex", diff_regex, self.case_sensitive)?;
        }
        if self.regex && !self.text.is_empty() {
            validate_regex_pattern("search", &self.text, self.case_sensitive)?;
        }

        Ok(HistoryFilterSpec {
            path: self.path.clone(),
            author: self.author.clone(),
            since,
            until,
            first_parent: self.first_parent,
            merges: self.merges,
            grep,
            pickaxe: self.pickaxe.clone(),
            diff_regex: self.diff_regex.clone(),
            regex: self.regex,
            case_sensitive: self.case_sensitive,
            include_signature: self.signed.is_some(),
        })
    }

    pub fn matches_commit(&self, commit: &RawCommitNode) -> bool {
        if let Some(ref author) = self.author {
            if self.regex {
                let hay = format!("{} {}", commit.author_name, commit.author_email);
                let matched = RegexBuilder::new(author)
                    .case_insensitive(!self.case_sensitive)
                    .build()
                    .is_ok_and(|re| re.is_match(&hay));
                if !matched {
                    return false;
                }
            } else if self.case_sensitive {
                let hay = format!("{} {}", commit.author_name, commit.author_email);
                if !hay.contains(author) {
                    return false;
                }
            } else {
                let hay = format!(
                    "{} {}",
                    commit.author_name.to_lowercase(),
                    commit.author_email.to_lowercase()
                );
                if !hay.contains(&author.to_lowercase()) {
                    return false;
                }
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
        if let Some(signed) = self.signed {
            let status = commit.signature_status.as_deref().unwrap_or("");
            let matches_sig = match signed {
                SignedFilter::Good => matches!(status, "G" | "U"),
                SignedFilter::Bad => matches!(status, "B" | "X" | "Y" | "R" | "E"),
                SignedFilter::Unsigned => status == "N",
            };
            if !matches_sig {
                return false;
            }
        }
        if !self.text.is_empty() {
            if self.regex {
                let hay = format!(
                    "{} {} {} {}",
                    commit.summary, commit.author_name, commit.author_email, commit.id
                );
                let matched = RegexBuilder::new(&self.text)
                    .case_insensitive(!self.case_sensitive)
                    .build()
                    .is_ok_and(|re| re.is_match(&hay));
                if !matched {
                    return false;
                }
            } else if self.case_sensitive {
                let hay = format!(
                    "{} {} {} {}",
                    commit.summary, commit.author_name, commit.author_email, commit.id
                );
                for word in self.text.split_whitespace() {
                    if !hay.contains(word) {
                        return false;
                    }
                }
            } else {
                let hay = format!(
                    "{} {} {} {}",
                    commit.summary.to_lowercase(),
                    commit.author_name.to_lowercase(),
                    commit.author_email.to_lowercase(),
                    commit.id.to_lowercase()
                );
                for word in self.text.to_lowercase().split_whitespace() {
                    if !hay.contains(word) {
                        return false;
                    }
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
        let filter = CommitFilter::parse("date:2026-09-02");
        assert_eq!(filter.date.as_deref(), Some("2026-09-02"));
        assert!(filter.text.is_empty());
        let row = commit("feat: add login", "Alice", "aaa111");
        assert!(filter.matches_commit(&row));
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
    fn test_quote_and_escape_aware_parsing() {
        let filter = CommitFilter::parse(
            r#"author:"Jane Doe" path:"docs/Release Notes.md" grep:"say \"hello\" \d+""#,
        );
        assert_eq!(filter.author.as_deref(), Some("jane doe"));
        assert_eq!(filter.path.as_deref(), Some("docs/Release Notes.md"));
        assert_eq!(filter.grep.as_deref(), Some(r#"say "hello" \d+"#));
        assert!(filter.text.is_empty());
    }

    #[test]
    fn test_parse_all_git_native_tokens() {
        let filter = CommitFilter::parse(
            r#"since:2026-11-01 until:2026-11-30 merges:no first-parent:true grep:issue-42 body:"root cause" regex:true case:sensitive pickaxe:parse_token diff-regex:"fn\s+parse" signed:good author:"Jane Doe""#,
        );
        assert_eq!(filter.since.as_deref(), Some("2026-11-01"));
        assert_eq!(filter.until.as_deref(), Some("2026-11-30"));
        assert_eq!(filter.merges, Some(MergeFilter::No));
        assert!(filter.first_parent);
        assert_eq!(filter.grep.as_deref(), Some("issue-42"));
        assert_eq!(filter.body.as_deref(), Some("root cause"));
        assert!(filter.regex);
        assert!(filter.case_sensitive);
        assert_eq!(filter.pickaxe.as_deref(), Some("parse_token"));
        assert_eq!(filter.diff_regex.as_deref(), Some(r"fn\s+parse"));
        assert_eq!(filter.signed, Some(SignedFilter::Good));
        assert_eq!(filter.author.as_deref(), Some("Jane Doe"));
        assert!(!filter.is_empty());
    }

    #[test]
    fn test_local_day_bounds_conversion() {
        let (since, until) = resolve_local_day_bounds("2026-11-15", Some(-480)).unwrap();
        assert_eq!(since, "2026-11-15T00:00:00-08:00");
        assert_eq!(until, "2026-11-15T23:59:59-08:00");

        let (since_ist, until_ist) = resolve_local_day_bounds("2026-11-15", Some(330)).unwrap();
        assert_eq!(since_ist, "2026-11-15T00:00:00+05:30");
        assert_eq!(until_ist, "2026-11-15T23:59:59+05:30");

        let (since_utc, until_utc) = resolve_local_day_bounds("2024-02-29", None).unwrap();
        assert_eq!(since_utc, "2024-02-29T00:00:00+00:00");
        assert_eq!(until_utc, "2024-02-29T23:59:59+00:00");

        assert!(resolve_local_day_bounds("2026-02-29", Some(0)).is_err());
        assert!(resolve_local_day_bounds("2026-13-01", Some(0)).is_err());
    }

    #[test]
    fn test_to_history_filter_spec_validates_regex_and_dashes() {
        let bad_regex = CommitFilter::parse("regex:true grep:(unclosed");
        assert!(bad_regex.to_history_filter_spec(Some(0)).is_err());

        let bad_diff_regex = CommitFilter::parse("diff-regex:[unclosed");
        assert!(bad_diff_regex.to_history_filter_spec(Some(0)).is_err());

        let bad_since = CommitFilter::parse("since:--exec=evil");
        assert!(bad_since.to_history_filter_spec(Some(0)).is_err());

        let ok = CommitFilter::parse("date:2026-11-15 first-parent:true merges:only signed:good");
        let spec = ok.to_history_filter_spec(Some(-300)).unwrap();
        assert_eq!(spec.since.as_deref(), Some("2026-11-15T00:00:00-05:00"));
        assert_eq!(spec.until.as_deref(), Some("2026-11-15T23:59:59-05:00"));
        assert!(spec.first_parent);
        assert_eq!(spec.merges, Some(MergeFilter::Only));
        assert!(spec.include_signature);
    }

    #[test]
    fn test_matches_signed_status() {
        let mut good_commit = commit("feat: signed", "Alice", "aaa111");
        good_commit.signature_status = Some("G".to_string());
        let mut bad_commit = commit("feat: bad sig", "Alice", "aaa112");
        bad_commit.signature_status = Some("B".to_string());
        let mut unsigned_commit = commit("feat: unsigned", "Alice", "aaa113");
        unsigned_commit.signature_status = Some("N".to_string());

        let f_good = CommitFilter::parse("signed:good");
        assert!(f_good.matches_commit(&good_commit));
        assert!(!f_good.matches_commit(&bad_commit));
        assert!(!f_good.matches_commit(&unsigned_commit));

        let f_bad = CommitFilter::parse("signed:bad");
        assert!(!f_bad.matches_commit(&good_commit));
        assert!(f_bad.matches_commit(&bad_commit));
        assert!(!f_bad.matches_commit(&unsigned_commit));

        let f_unsigned = CommitFilter::parse("signed:unsigned");
        assert!(!f_unsigned.matches_commit(&good_commit));
        assert!(!f_unsigned.matches_commit(&bad_commit));
        assert!(f_unsigned.matches_commit(&unsigned_commit));
    }
}
