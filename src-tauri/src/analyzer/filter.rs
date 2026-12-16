use crate::graph::RawCommitNode;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Maximum byte length for any single filter value to prevent oversized argv or abuse.
pub const MAX_FILTER_VALUE_LEN: usize = 512;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFilter {
    pub author: Option<String>,
    /// `path:` query token. Deliberately NOT consulted by
    /// [`CommitFilter::matches_commit`]: `commit_graph_page` hands it to the
    /// history walk itself (`git log --parents -- <path>`), so git limits the
    /// log to that path AND rewrites each survivor's parents to its nearest
    /// surviving ancestors — connectivity a per-commit check here could never
    /// restore. The rows reaching this filter are therefore already path-limited.
    pub path: Option<String>,
    pub sha: Option<String>,
    pub commit_type: Option<String>,
    /// `date:YYYY-MM-DD` token. Consumed so it cannot fall through to free
    /// text (which would match nothing). Matching itself is a client concern:
    /// Pulse and the Graph filter by *local* calendar day, which this process
    /// cannot reconstruct without the user's timezone.
    pub date: Option<String>,
    /// Original raw `since:` / `after:` token preserved for validation and diagnostics.
    #[serde(default)]
    pub since_raw: Option<String>,
    /// Original raw `until:` / `before:` token preserved for validation and diagnostics.
    #[serde(default)]
    pub until_raw: Option<String>,
    /// Inclusive lower timestamp bound (UTC epoch seconds), evaluated in memory.
    #[serde(default)]
    pub since_ts: Option<i64>,
    /// Inclusive upper timestamp bound (UTC epoch seconds), evaluated in memory.
    #[serde(default)]
    pub until_ts: Option<i64>,
    /// Case-insensitive substring matched against commit subject and body in memory.
    #[serde(default)]
    pub grep: Option<String>,
    /// When true, exclude merge commits (`parent_ids.len() > 1`) in memory.
    #[serde(default)]
    pub no_merges: bool,
    /// When true, keep only commits on the first-parent chain from scoped tips in memory.
    #[serde(default)]
    pub first_parent: bool,
    pub text: String,
}

impl CommitFilter {
    /// Parses queries such as
    /// `author:alice path:src/ since:2026-06-01 until:2026-06-20 grep:"fix graph" no-merges first-parent feat: sha:abc123 oauth`.
    pub fn parse(query: &str) -> Self {
        let mut filter = CommitFilter::default();
        let mut free = Vec::new();

        for token in tokenize_filter_input(query) {
            if let Some(value) = strip_key(&token, "author:") {
                if !value.is_empty() {
                    filter.author = Some(value.to_lowercase());
                }
            } else if let Some(value) =
                strip_key(&token, "path:").or_else(|| strip_key(&token, "file:"))
            {
                if !value.is_empty() {
                    filter.path = Some(value.to_string());
                }
            } else if let Some(value) = strip_key(&token, "sha:") {
                if !value.is_empty() {
                    filter.sha = Some(value.to_lowercase());
                }
            } else if let Some(value) = strip_key(&token, "type:") {
                if !value.is_empty() {
                    filter.commit_type = Some(value.to_lowercase());
                }
            } else if let Some(value) = strip_key(&token, "date:") {
                if !value.is_empty() {
                    filter.date = Some(value.to_string());
                }
            } else if let Some(value) =
                strip_key(&token, "since:").or_else(|| strip_key(&token, "after:"))
            {
                if !value.is_empty() {
                    filter.since_raw = Some(value.to_string());
                    filter.since_ts = parse_date_bound(value, false);
                }
            } else if let Some(value) =
                strip_key(&token, "until:").or_else(|| strip_key(&token, "before:"))
            {
                if !value.is_empty() {
                    filter.until_raw = Some(value.to_string());
                    filter.until_ts = parse_date_bound(value, true);
                }
            } else if let Some(value) = strip_key(&token, "grep:") {
                if !value.is_empty() {
                    filter.grep = Some(value.to_lowercase());
                }
            } else if token.eq_ignore_ascii_case("no-merges")
                || token.eq_ignore_ascii_case("no_merges")
                || token.eq_ignore_ascii_case("--no-merges")
            {
                filter.no_merges = true;
            } else if token.eq_ignore_ascii_case("first-parent")
                || token.eq_ignore_ascii_case("first_parent")
                || token.eq_ignore_ascii_case("--first-parent")
            {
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
            && self.sha.is_none()
            && self.commit_type.is_none()
            && self.date.is_none()
            && self.since_raw.is_none()
            && self.until_raw.is_none()
            && self.since_ts.is_none()
            && self.until_ts.is_none()
            && self.grep.is_none()
            && !self.no_merges
            && !self.first_parent
            && self.text.is_empty()
    }

    /// Returns true when at least one non-`path`, non-`date` predicate must be
    /// evaluated in memory over the scanned commit window.
    pub fn has_in_memory_predicates(&self) -> bool {
        self.author.is_some()
            || self.sha.is_some()
            || self.commit_type.is_some()
            || self.since_raw.is_some()
            || self.until_raw.is_some()
            || self.since_ts.is_some()
            || self.until_ts.is_some()
            || self.grep.is_some()
            || self.no_merges
            || self.first_parent
            || !self.text.is_empty()
    }

    /// Returns true when full commit bodies (`%B`) are needed from `git log`.
    pub fn requires_body(&self) -> bool {
        self.grep.is_some()
    }

    /// Validates every filter facet against oversized values (> 512 bytes),
    /// NUL/control characters, leading hyphens on dates, unparseable date
    /// expressions, inverted date ranges, and path traversal.
    pub fn validate(&self) -> Result<(), CommandError> {
        let check_value = |label: &str, v: &str| -> Result<(), CommandError> {
            if v.len() > MAX_FILTER_VALUE_LEN {
                return Err(CommandError::from(format!(
                    "Filter {label} exceeds maximum length of {MAX_FILTER_VALUE_LEN} bytes"
                )));
            }
            if v.contains('\0') || v.chars().any(|c| c.is_control()) {
                return Err(CommandError::from(format!(
                    "Filter {label} contains disallowed control characters"
                )));
            }
            Ok(())
        };

        if let Some(ref author) = self.author {
            check_value("author", author)?;
        }
        if let Some(ref sha) = self.sha {
            check_value("sha", sha)?;
        }
        if let Some(ref commit_type) = self.commit_type {
            check_value("type", commit_type)?;
        }
        if let Some(ref date) = self.date {
            check_value("date", date)?;
        }
        if let Some(ref grep) = self.grep {
            check_value("grep", grep)?;
        }
        if !self.text.is_empty() {
            check_value("text", &self.text)?;
        }
        if let Some(ref since) = self.since_raw {
            check_value("since", since)?;
            if since.starts_with('-') {
                return Err(CommandError::from("Filter since must not start with '-'"));
            }
            if self.since_ts.is_none() {
                return Err(CommandError::from(format!(
                    "Filter since value '{since}' is not a supported date; use an ISO date (YYYY-MM-DD), RFC3339 timestamp, or Unix epoch seconds"
                )));
            }
        }
        if let Some(ref until) = self.until_raw {
            check_value("until", until)?;
            if until.starts_with('-') {
                return Err(CommandError::from("Filter until must not start with '-'"));
            }
            if self.until_ts.is_none() {
                return Err(CommandError::from(format!(
                    "Filter until value '{until}' is not a supported date; use an ISO date (YYYY-MM-DD), RFC3339 timestamp, or Unix epoch seconds"
                )));
            }
        }
        if let (Some(s), Some(u)) = (self.since_ts, self.until_ts) {
            if s > u {
                return Err(CommandError::from(
                    "Filter date range is inverted: since is after until",
                ));
            }
        }
        if let Some(ref path) = self.path {
            check_value("path", path)?;
            let norm = path.replace('\\', "/");
            if norm.starts_with('/') || norm.split('/').any(|seg| seg == "..") {
                return Err(CommandError::from(
                    "Filter path must be repository-relative without '..' segments",
                ));
            }
        }
        Ok(())
    }

    pub fn matches_commit(&self, commit: &RawCommitNode) -> bool {
        self.matches_commit_with_context(commit, None, None)
    }

    /// Evaluates all in-memory predicates against `commit`, optionally using
    /// the full commit `body` (for `grep:`) and the precomputed
    /// `first_parent_set` (for `first-parent`).
    pub fn matches_commit_with_context(
        &self,
        commit: &RawCommitNode,
        body: Option<&str>,
        first_parent_set: Option<&HashSet<&str>>,
    ) -> bool {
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
        if let Some(since_ts) = self.since_ts {
            if commit.timestamp < since_ts {
                return false;
            }
        }
        if let Some(until_ts) = self.until_ts {
            if commit.timestamp > until_ts {
                return false;
            }
        }
        if self.no_merges && commit.parent_ids.len() > 1 {
            return false;
        }
        if self.first_parent {
            if let Some(set) = first_parent_set {
                if !set.contains(commit.id.as_str()) {
                    return false;
                }
            }
        }
        if let Some(ref needle) = self.grep {
            let subject_hit = commit.summary.to_lowercase().contains(needle);
            let body_hit = body.is_some_and(|b| b.to_lowercase().contains(needle));
            if !subject_hit && !body_hit {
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

/// Computes the set of commit IDs lying on the first-parent chain from any
/// scoped tip present in `commits`. When no tip in `tips` appears in the
/// window (for example, a revision walk or synthetic fixture with no refs),
/// seeds from row 0 (the newest commit in the window).
pub fn compute_first_parent_set<'a>(
    commits: &'a [RawCommitNode],
    tips: &[&str],
) -> HashSet<&'a str> {
    let mut keep = HashSet::new();
    if commits.is_empty() {
        return keep;
    }
    let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(commits.len());
    for (idx, commit) in commits.iter().enumerate() {
        row_of.entry(commit.id.as_str()).or_insert(idx);
    }

    let mut seeds: Vec<usize> = Vec::new();
    for tip in tips {
        if let Some(&idx) = row_of.get(tip) {
            seeds.push(idx);
        }
    }
    if seeds.is_empty() {
        seeds.push(0);
    }

    for start in seeds {
        let mut cur = start;
        loop {
            let id = commits[cur].id.as_str();
            if !keep.insert(id) {
                break;
            }
            let Some(first_parent) = commits[cur].parent_ids.first() else {
                break;
            };
            match row_of.get(first_parent.as_str()) {
                Some(&next) if next > cur => cur = next,
                _ => break,
            }
        }
    }
    keep
}

fn strip_key<'a>(token: &'a str, key: &str) -> Option<&'a str> {
    if token.len() >= key.len() && token[..key.len()].eq_ignore_ascii_case(key) {
        Some(&token[key.len()..])
    } else {
        None
    }
}

/// Splits input on whitespace while respecting `"..."` double-quoted values
/// attached to a key (e.g. `author:"Ada Lovelace" grep:"fix graph"`).
fn tokenize_filter_input(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Parses a `YYYY-MM-DD` ISO date, RFC3339 timestamp (`YYYY-MM-DDTHH:MM:SSZ`
/// or `±HH:MM`), or integer Unix epoch timestamp (optionally `@`-prefixed)
/// into a UTC epoch second bound.
///
/// When `end_of_day` is true, a bare calendar day resolves to `23:59:59` UTC
/// so `until:2026-06-20` includes every commit on June 20.
pub fn parse_date_bound(raw: &str, end_of_day: bool) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let epoch_candidate = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if !epoch_candidate.is_empty() && epoch_candidate.bytes().all(|b| b.is_ascii_digit()) {
        return epoch_candidate.parse::<i64>().ok();
    }

    let (date_part, time_part) = match trimmed.find(['T', 't', ' ']) {
        Some(idx) => (&trimmed[..idx], Some(&trimmed[idx + 1..])),
        None => (trimmed, None),
    };

    let mut date_parts = date_part.split('-');
    let year_s = date_parts.next()?;
    let month_s = date_parts.next()?;
    let day_s = date_parts.next()?;
    if date_parts.next().is_some()
        || year_s.len() != 4
        || month_s.len() != 2
        || day_s.len() != 2
        || !year_s.bytes().all(|b| b.is_ascii_digit())
        || !month_s.bytes().all(|b| b.is_ascii_digit())
        || !day_s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year: i64 = year_s.parse().ok()?;
    let month: i64 = month_s.parse().ok()?;
    let day: i64 = day_s.parse().ok()?;
    let days = days_from_civil(year, month, day)?;
    let day_start = days.checked_mul(86_400)?;

    let Some(time_raw) = time_part else {
        return if end_of_day {
            day_start.checked_add(86_399)
        } else {
            Some(day_start)
        };
    };

    // Parse HH:MM:SS[.frac](Z|+HH:MM|-HH:MM)
    let (hms_and_frac, tz_offset_secs) = if let Some(stripped) = time_raw.strip_suffix(['Z', 'z']) {
        (stripped, 0i64)
    } else if let Some(pos) = time_raw.rfind(['+', '-']) {
        let sign = if &time_raw[pos..pos + 1] == "+" {
            1i64
        } else {
            -1i64
        };
        let tz = &time_raw[pos + 1..];
        let (tz_h_s, tz_m_s) = tz.split_once(':')?;
        if tz_h_s.len() != 2 || tz_m_s.len() != 2 {
            return None;
        }
        let tz_h: i64 = tz_h_s.parse().ok()?;
        let tz_m: i64 = tz_m_s.parse().ok()?;
        if !(0..=23).contains(&tz_h) || !(0..=59).contains(&tz_m) {
            return None;
        }
        (&time_raw[..pos], sign * (tz_h * 3600 + tz_m * 60))
    } else {
        return None;
    };

    let hms = hms_and_frac.split('.').next()?;
    let mut t_parts = hms.split(':');
    let hour: i64 = t_parts.next()?.parse().ok()?;
    let min: i64 = t_parts.next()?.parse().ok()?;
    let sec: i64 = t_parts.next()?.parse().ok()?;
    if t_parts.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=59).contains(&sec)
    {
        return None;
    }
    let secs_in_day = hour * 3600 + min * 60 + sec;
    day_start
        .checked_add(secs_in_day)?
        .checked_sub(tz_offset_secs)
}

/// Howard Hinnant's civil-from-epoch algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if day < 1 || day > max_day {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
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

    fn commit_full(
        id: &str,
        parents: &[&str],
        ts: i64,
        author: &str,
        summary: &str,
    ) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: parents.iter().map(|p| p.to_string()).collect(),
            timestamp: ts,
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
    fn test_parse_extended_non_path_tokens_and_quotes() {
        let filter = CommitFilter::parse(
            r#"since:2026-06-01 until:2026-06-20 grep:"Fix Graph" no-merges first-parent path:src/engine"#,
        );
        assert_eq!(filter.since_raw.as_deref(), Some("2026-06-01"));
        assert_eq!(filter.until_raw.as_deref(), Some("2026-06-20"));
        assert!(filter.since_ts.is_some());
        assert!(filter.until_ts.is_some());
        assert!(filter.since_ts.unwrap() < filter.until_ts.unwrap());
        assert_eq!(filter.grep.as_deref(), Some("fix graph"));
        assert!(filter.no_merges);
        assert!(filter.first_parent);
        assert_eq!(filter.path.as_deref(), Some("src/engine"));
        assert!(filter.has_in_memory_predicates());
        assert!(filter.requires_body());
        assert!(filter.validate().is_ok());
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
    fn test_matches_since_until_grep_no_merges_and_first_parent() {
        let ts_in = parse_date_bound("2026-06-10", false).unwrap();
        let ts_early = parse_date_bound("2026-05-01", false).unwrap();
        let ts_late = parse_date_bound("2026-07-01", false).unwrap();

        let date_filter = CommitFilter::parse("since:2026-06-01 until:2026-06-20");
        assert!(date_filter.matches_commit(&commit_full("c1", &[], ts_in, "Alice", "ok")));
        assert!(!date_filter.matches_commit(&commit_full("c2", &[], ts_early, "Alice", "old")));
        assert!(!date_filter.matches_commit(&commit_full("c3", &[], ts_late, "Alice", "new")));

        let grep_filter = CommitFilter::parse("grep:Graph");
        let c = commit_full("c4", &[], ts_in, "Alice", "chore: routine");
        assert!(!grep_filter.matches_commit_with_context(&c, None, None));
        assert!(grep_filter.matches_commit_with_context(
            &c,
            Some("chore: routine\n\nImproves commit graph layout"),
            None,
        ));

        let no_merge_filter = CommitFilter::parse("no-merges");
        assert!(no_merge_filter.matches_commit(&commit_full("s1", &["p1"], ts_in, "A", "single")));
        assert!(no_merge_filter.matches_commit(&commit_full("r1", &[], ts_in, "A", "root")));
        assert!(!no_merge_filter.matches_commit(&commit_full(
            "m1",
            &["p1", "p2"],
            ts_in,
            "A",
            "merge"
        )));

        let commits = vec![
            commit_full("m0", &["m1", "f1"], ts_in, "A", "merge"),
            commit_full("f1", &["m2"], ts_in, "A", "side"),
            commit_full("m1", &["m2"], ts_in, "A", "main 1"),
            commit_full("m2", &[], ts_in, "A", "root"),
        ];
        let fp_set = compute_first_parent_set(&commits, &["m0"]);
        let fp_filter = CommitFilter::parse("first-parent");
        assert!(fp_filter.matches_commit_with_context(&commits[0], None, Some(&fp_set)));
        assert!(!fp_filter.matches_commit_with_context(&commits[1], None, Some(&fp_set)));
        assert!(fp_filter.matches_commit_with_context(&commits[2], None, Some(&fp_set)));
        assert!(fp_filter.matches_commit_with_context(&commits[3], None, Some(&fp_set)));
    }

    #[test]
    fn test_validate_rejects_oversized_control_leading_hyphen_inverted_traversal_and_relative_dates(
    ) {
        // > 512 bytes
        let long = format!("grep:{}", "a".repeat(MAX_FILTER_VALUE_LEN + 1));
        assert!(CommitFilter::parse(&long).validate().is_err());

        // Control characters
        let mut ctrl = CommitFilter::parse("grep:ok");
        ctrl.grep = Some("bad\x07bell".to_string());
        assert!(ctrl.validate().is_err());

        // Leading hyphen on since/until
        assert!(CommitFilter::parse("since:-2026-01-01").validate().is_err());
        assert!(CommitFilter::parse("until:-1").validate().is_err());

        // Relative date rejected with ISO recommendation
        let rel_err = CommitFilter::parse(r#"since:"2 weeks ago""#)
            .validate()
            .expect_err("relative date must be rejected");
        assert!(
            rel_err.message().contains("YYYY-MM-DD"),
            "unexpected error: {}",
            rel_err.message()
        );

        // Inverted range
        let inv_err = CommitFilter::parse("since:2026-06-20 until:2026-06-01")
            .validate()
            .expect_err("inverted range must be rejected");
        assert!(inv_err.message().contains("inverted"));

        // Path traversal & absolute paths
        assert!(CommitFilter::parse("path:../secrets").validate().is_err());
        assert!(CommitFilter::parse("path:/etc/passwd").validate().is_err());
        assert!(CommitFilter::parse("path:src/../secret")
            .validate()
            .is_err());
        assert!(CommitFilter::parse("path:src/engine").validate().is_ok());
    }

    #[test]
    fn test_parse_date_bound_iso_rfc3339_and_epoch() {
        let start = parse_date_bound("2026-06-01", false).unwrap();
        let end = parse_date_bound("2026-06-01", true).unwrap();
        assert_eq!(end - start, 86_399);
        assert_eq!(parse_date_bound("2026-06-01T00:00:00Z", false), Some(start));
        assert_eq!(
            parse_date_bound("2026-06-01T02:00:00+02:00", false),
            Some(start)
        );
        assert_eq!(parse_date_bound("1780272000", false), Some(1_780_272_000));
        assert_eq!(parse_date_bound("@1780272000", false), Some(1_780_272_000));
        assert_eq!(parse_date_bound("2025-02-29", false), None);
        assert!(parse_date_bound("2024-02-29", false).is_some());
    }
}
