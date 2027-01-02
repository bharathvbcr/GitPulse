// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which pull requests, issues, releases and runs a list shows, and in what order.

use std::collections::HashSet;

use waylode_gpui_views::kit::format::parse_rfc3339;

use crate::wire::{
    GitHubContext, IssueInfo, PrState, PrTriageBatchEntry, PullRequestInfo, ReleaseInfo,
    ReviewRequest, WorkflowRunInfo,
};

pub const STATES: [PrState; 4] = [
    PrState::Open,
    PrState::Closed,
    PrState::Merged,
    PrState::All,
];

pub fn state_label(state: PrState) -> &'static str {
    match state {
        PrState::Open => "Open",
        PrState::Closed => "Closed",
        PrState::Merged => "Merged",
        PrState::All => "All",
    }
}

pub fn state_heading(state: PrState) -> &'static str {
    match state {
        PrState::Open => "Open pull requests",
        PrState::Closed => "Closed pull requests",
        PrState::Merged => "Merged pull requests",
        PrState::All => "All pull requests",
    }
}

/// Filters that are about the reader: what the button says, and the query it types.
pub const ME_PRESETS: [(&str, &str, &str); 3] = [
    ("authored", "Authored by me", "author:@me"),
    (
        "review_requested",
        "Review requested",
        "review-requested:@me",
    ),
    ("involves", "Involving me", "involves:@me"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Facet {
    #[default]
    All,
    AwaitingReview,
    Failing,
    Drafts,
}

impl Facet {
    pub const EVERY: [Self; 4] = [Self::All, Self::AwaitingReview, Self::Failing, Self::Drafts];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::AwaitingReview => "Awaiting review",
            Self::Failing => "Failing",
            Self::Drafts => "Drafts",
        }
    }

    pub fn holds(self, pr: &PullRequestInfo) -> bool {
        match self {
            Self::All => true,
            Self::AwaitingReview => is_awaiting_first_review(pr),
            Self::Failing => is_failing(pr),
            Self::Drafts => pr.is_draft,
        }
    }
}

pub fn facet_count(prs: &[PullRequestInfo], facet: Facet) -> usize {
    prs.iter().filter(|pr| facet.holds(pr)).count()
}

/// Red only. A run still going is not failing, and no status is not a verdict.
pub fn is_failing(pr: &PullRequestInfo) -> bool {
    matches!(
        pr.ci_status.trim().to_lowercase().as_str(),
        "failure" | "failing" | "error" | "timed_out"
    )
}

pub fn is_open(pr: &PullRequestInfo) -> bool {
    pr.state.trim().eq_ignore_ascii_case("open")
}

/// The branch, with the owner in front when it is in a fork.
pub fn head_label(head_ref: &str, cross_repository: bool, owner: &str) -> String {
    let owner = owner.trim();
    if cross_repository && !owner.is_empty() {
        format!("{owner}:{head_ref}")
    } else {
        head_ref.to_string()
    }
}

pub fn pr_head_label(pr: &PullRequestInfo) -> String {
    head_label(&pr.head_ref, pr.is_cross_repository, &pr.head_owner)
}

fn search_text(pr: &PullRequestInfo) -> String {
    let mut parts = vec![
        format!("#{}", pr.number),
        pr.title.clone(),
        pr_head_label(pr),
        pr.base_ref.clone(),
    ];
    if !pr.author.is_empty() {
        parts.push(pr.author.clone());
        parts.push(format!("@{}", pr.author));
    }
    parts.extend(pr.labels.iter().cloned());
    parts.extend(pr.assignees.iter().cloned());
    parts.join(" ").to_lowercase()
}

/// Words of a query, a quoted run being one word and a qualifier keeping its quotes.
fn tokens(query: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = query.trim_start();
    while !rest.is_empty() {
        let quoted_at = if rest.starts_with('"') {
            Some(0)
        } else {
            let word = rest
                .find(|c: char| !(c.is_ascii_alphabetic() || c == '-'))
                .unwrap_or(rest.len());
            (word > 0 && rest[word..].starts_with(":\"")).then_some(word + 1)
        };
        let end = quoted_at
            .and_then(|at| rest[at + 1..].find('"').map(|close| at + close + 2))
            .unwrap_or_else(|| rest.find(char::is_whitespace).unwrap_or(rest.len()));
        found.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    found
}

fn unquote(value: &str) -> &str {
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

/// Qualifiers a loaded row does not answer.
fn only_github_knows(token: &str) -> bool {
    let lower = token.to_lowercase();
    lower.starts_with("review-requested:") || lower.starts_with("involves:")
}

pub fn query_needs_github(query: &str) -> bool {
    tokens(query).into_iter().any(only_github_knows)
}

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b
}

fn matches_token(pr: &PullRequestInfo, token: &str, viewer: &str) -> bool {
    let lower = token.to_lowercase();
    let person = |wanted: &str| -> Option<String> {
        let wanted = unquote(wanted);
        let wanted = wanted.strip_prefix('@').unwrap_or(wanted);
        let who = if wanted == "me" { viewer } else { wanted };
        (!who.is_empty()).then(|| who.to_string())
    };
    if let Some(wanted) = lower.strip_prefix("author:") {
        return person(wanted).is_some_and(|who| same(&pr.author, &who));
    }
    if let Some(wanted) = lower.strip_prefix("label:") {
        let wanted = unquote(wanted);
        return wanted.is_empty()
            || pr
                .labels
                .iter()
                .any(|l| l.trim().to_lowercase().contains(wanted));
    }
    if let Some(wanted) = lower.strip_prefix("assignee:") {
        return person(wanted).is_some_and(|who| pr.assignees.iter().any(|a| same(a, &who)));
    }
    if lower == "@me" {
        return !viewer.is_empty()
            && (same(&pr.author, viewer) || pr.assignees.iter().any(|a| same(a, viewer)));
    }
    !only_github_knows(token) && search_text(pr).contains(unquote(&lower))
}

pub fn filter_pull_requests(
    prs: &[PullRequestInfo],
    facet: Facet,
    query: &str,
    viewer: Option<&str>,
) -> Vec<PullRequestInfo> {
    let words = tokens(query);
    let viewer = viewer.unwrap_or_default().trim().to_lowercase();
    prs.iter()
        .filter(|pr| facet.holds(pr) && words.iter().all(|word| matches_token(pr, word, &viewer)))
        .cloned()
        .collect()
}

fn risk_rank(risk: Option<&str>) -> u8 {
    match risk {
        Some("high") => 0,
        Some("medium") => 1,
        Some("low") => 2,
        _ => 3,
    }
}

/// High risk first; what has no answer goes last, and ties keep their order.
pub fn sort_by_risk(
    prs: &mut [PullRequestInfo],
    risk: impl Fn(&PullRequestInfo) -> Option<String>,
) {
    prs.sort_by_cached_key(|pr| risk_rank(risk(pr).as_deref()));
}

/// The chip of a list row's risk, and what its tip says.
pub fn triage_line(entry: &PrTriageBatchEntry) -> String {
    let mut parts = vec![format!("Deterministic risk: {}", entry.deterministic_risk)];
    parts.extend(entry.reasons.iter().cloned());
    if entry.budget_exhausted {
        parts.push("Not every signal was read before the time budget ran out.".into());
    }
    if !entry.impact_available {
        parts.push("Impact was not available.".into());
    }
    parts.join("\n")
}

/// `#74` or `74` opens that pull request directly.
pub fn direct_number(query: &str) -> Option<u64> {
    let text = query.trim();
    let digits = text.strip_prefix('#').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits
        .parse()
        .ok()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
}

/// What to ask GitHub: the query as typed, with `is:merged` taken as the state.
pub fn search_request(query: &str, picked: PrState) -> (PrState, String) {
    let mut state = picked;
    let parts: Vec<String> = query
        .split('"')
        .enumerate()
        .map(|(index, part)| {
            if index % 2 == 1 {
                return part.to_string();
            }
            let mut out = String::new();
            let mut rest = part;
            while !rest.is_empty() {
                let space = rest
                    .find(|c: char| !c.is_whitespace())
                    .unwrap_or(rest.len());
                let end = rest[space..]
                    .find(char::is_whitespace)
                    .map_or(rest.len(), |at| space + at);
                let word = rest[space..end].to_lowercase();
                let at_start = space > 0 || out.is_empty();
                match word
                    .strip_prefix("is:")
                    .or_else(|| word.strip_prefix("state:"))
                {
                    Some("open") if at_start => state = PrState::Open,
                    Some("closed") if at_start => state = PrState::Closed,
                    Some("merged") if at_start => state = PrState::Merged,
                    Some("all") if at_start => state = PrState::All,
                    _ => {
                        out.push_str(&rest[..end]);
                        rest = &rest[end..];
                        continue;
                    }
                }
                out.push_str(&rest[..space]);
                rest = &rest[end..];
            }
            out
        })
        .collect();
    (state, parts.join("\"").trim().to_string())
}

pub fn merge_pages(
    existing: &[PullRequestInfo],
    incoming: &[PullRequestInfo],
) -> Vec<PullRequestInfo> {
    let mut seen = HashSet::new();
    existing
        .iter()
        .chain(incoming)
        .filter(|pr| seen.insert(pr.number))
        .cloned()
        .collect()
}

/// A fresh first page over the pages already loaded. A row created after the
/// page's last one is not kept, because the fresh page would have held it.
pub fn refresh_first_page(
    loaded: &[PullRequestInfo],
    first: &[PullRequestInfo],
) -> Vec<PullRequestInfo> {
    let edge = first.last().and_then(|pr| parse_rfc3339(&pr.created_at));
    let older: Vec<PullRequestInfo> = loaded
        .iter()
        .filter(|pr| match (edge, parse_rfc3339(&pr.created_at)) {
            (Some(edge), Some(created)) => created <= edge,
            _ => true,
        })
        .cloned()
        .collect();
    merge_pages(first, &older)
}

/// A refresh whose pull-request listing failed keeps the list it had. Another
/// repository's list, or one from a failed read, is never carried over.
pub fn merge_context(previous: Option<&GitHubContext>, mut next: GitHubContext) -> GitHubContext {
    let Some(held) = previous else { return next };
    if next.prs_error.is_none()
        || held.error.is_some()
        || held.pull_requests.is_empty()
        || (&held.host, &held.owner, &held.repo) != (&next.host, &next.owner, &next.repo)
    {
        return next;
    }
    next.pull_requests = held.pull_requests.clone();
    next.prs_truncated = held.prs_truncated;
    next.prs_end_cursor = held.prs_end_cursor.clone();
    next.prs_total_count = held.prs_total_count;
    next
}

pub fn filter_issues(issues: &[IssueInfo], query: &str) -> Vec<IssueInfo> {
    let needle = query.trim().to_lowercase();
    issues
        .iter()
        .filter(|issue| {
            format!(
                "#{} {} {} {}",
                issue.number,
                issue.title,
                issue.author,
                issue.labels.join(" ")
            )
            .to_lowercase()
            .contains(&needle)
        })
        .cloned()
        .collect()
}

pub fn filter_releases(releases: &[ReleaseInfo], latest_only: bool) -> Vec<ReleaseInfo> {
    releases
        .iter()
        .filter(|r| !latest_only || r.is_latest)
        .cloned()
        .collect()
}

/// The runs of one branch; all of them on a detached HEAD, which has no name.
pub fn runs_on_branch(runs: &[WorkflowRunInfo], branch: &str) -> Vec<WorkflowRunInfo> {
    runs.iter()
        .filter(|run| branch.trim().is_empty() || run.head_branch == branch)
        .cloned()
        .collect()
}

pub fn filter_review_requests(rows: &[ReviewRequest], query: &str) -> Vec<ReviewRequest> {
    let needle = query.trim().to_lowercase();
    rows.iter()
        .filter(|row| {
            format!(
                "{} #{} {} @{}",
                row.repo_slug, row.number, row.title, row.author
            )
            .to_lowercase()
            .contains(&needle)
        })
        .cloned()
        .collect()
}

/// By repository, without reordering, so two repositories' #7 stay apart.
pub fn group_review_requests(rows: &[ReviewRequest]) -> Vec<(String, Vec<ReviewRequest>)> {
    let mut groups: Vec<(String, Vec<ReviewRequest>)> = Vec::new();
    for row in rows {
        match groups.iter_mut().find(|(slug, _)| *slug == row.repo_slug) {
            Some((_, held)) => held.push(row.clone()),
            None => groups.push((row.repo_slug.clone(), vec![row.clone()])),
        }
    }
    groups
}

/// "3d ago"; empty when there is no usable time, which is not the epoch.
pub fn relative_age(at: &str, now: i64) -> String {
    let Some(at) = parse_rfc3339(at) else {
        return String::new();
    };
    let seconds = (now - at).max(0);
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86400);
    if seconds < 60 {
        "just now".into()
    } else if minutes < 60 {
        format!("{minutes}m ago")
    } else if hours < 24 {
        format!("{hours}h ago")
    } else if days < 30 {
        format!("{days}d ago")
    } else if days < 360 {
        format!("{}mo ago", days / 30)
    } else {
        format!("{}y ago", (days / 365).max(1))
    }
}

pub fn is_awaiting_first_review(pr: &PullRequestInfo) -> bool {
    !pr.is_draft && parse_rfc3339(&pr.first_review_at).is_none()
}

/// How long open pull requests wait, drafts left out. `None` is "nothing to
/// measure", which a zero would hide.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Velocity {
    pub considered: usize,
    pub median_open_hours: Option<f64>,
    pub median_first_review_hours: Option<f64>,
    pub awaiting_review: usize,
    pub oldest_open_hours: Option<f64>,
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    match values.len() {
        0 => None,
        n if n % 2 == 1 => Some(values[middle]),
        _ => Some((values[middle - 1] + values[middle]) / 2.0),
    }
}

pub fn summarize_velocity(prs: &[PullRequestInfo], now: i64) -> Velocity {
    let hours = |from: i64, to: i64| (to - from).max(0) as f64 / 3600.0;
    let active: Vec<&PullRequestInfo> = prs.iter().filter(|pr| !pr.is_draft).collect();
    let ages: Vec<f64> = active
        .iter()
        .filter_map(|pr| parse_rfc3339(&pr.created_at).map(|at| hours(at, now)))
        .collect();
    let waits = active
        .iter()
        .filter_map(|pr| {
            Some(hours(
                parse_rfc3339(&pr.created_at)?,
                parse_rfc3339(&pr.first_review_at)?,
            ))
        })
        .collect();
    Velocity {
        considered: active.len(),
        oldest_open_hours: ages.iter().copied().reduce(f64::max),
        median_open_hours: median(ages),
        median_first_review_hours: median(waits),
        awaiting_review: active
            .iter()
            .filter(|pr| is_awaiting_first_review(pr))
            .count(),
    }
}

pub fn format_hours(hours: Option<f64>) -> String {
    match hours {
        None => "—".into(),
        Some(h) if h < 1.0 => "<1h".into(),
        Some(h) if h < 24.0 => format!("{}h", h as u64),
        Some(h) if h < 24.0 * 14.0 => format!("{}d", (h / 24.0) as u64),
        Some(h) => format!("{}w", (h / 168.0) as u64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_gpui_views::kit::format::{date_time, parse_rfc3339};

    fn now() -> i64 {
        parse_rfc3339("2026-09-04T12:00:00Z").unwrap()
    }

    fn pr(number: u64) -> PullRequestInfo {
        PullRequestInfo {
            number,
            title: format!("pull {number}"),
            state: "OPEN".into(),
            head_ref: format!("feat-{number}"),
            base_ref: "main".into(),
            ci_status: "success".into(),
            created_at: "2026-09-01T12:00:00Z".into(),
            first_review_at: "2026-09-02T12:00:00Z".into(),
            ..Default::default()
        }
    }

    fn numbers(rows: &[PullRequestInfo]) -> Vec<u64> {
        rows.iter().map(|pr| pr.number).collect()
    }

    #[test]
    fn only_a_red_verdict_is_failing() {
        let with = |status: &str| PullRequestInfo {
            ci_status: status.into(),
            ..pr(1)
        };
        assert!(is_failing(&with("failure")) && is_failing(&with("TIMED_OUT")));
        for status in [
            "pending",
            "in_progress",
            "queued",
            "waiting",
            "success",
            "",
            "   ",
        ] {
            assert!(!is_failing(&with(status)), "{status}");
        }
    }

    #[test]
    fn a_facet_holds_what_its_label_says() {
        let draft = PullRequestInfo {
            is_draft: true,
            first_review_at: String::new(),
            ..pr(1)
        };
        let waiting = PullRequestInfo {
            first_review_at: String::new(),
            ..pr(2)
        };
        let red = PullRequestInfo {
            ci_status: "failure".into(),
            ..pr(3)
        };
        let all = [draft, waiting, red, pr(4)];
        let of = |facet| numbers(&filter_pull_requests(&all, facet, "", None));
        assert_eq!(of(Facet::All), [1, 2, 3, 4]);
        assert_eq!(of(Facet::Drafts), [1]);
        assert_eq!(of(Facet::Failing), [3]);
        assert_eq!(of(Facet::AwaitingReview), [2]);
        for facet in Facet::EVERY {
            assert_eq!(facet_count(&all, facet), of(facet).len());
        }
    }

    #[test]
    fn a_query_matches_number_title_and_refs() {
        let fork = PullRequestInfo {
            head_ref: "main".into(),
            is_cross_repository: true,
            head_owner: "octocat".into(),
            ..pr(3)
        };
        let rows = [
            PullRequestInfo {
                title: "add caching".into(),
                ..pr(1)
            },
            PullRequestInfo {
                head_ref: "fix-login".into(),
                ..pr(2)
            },
            fork,
        ];
        let of = |query| numbers(&filter_pull_requests(&rows, Facet::All, query, None));
        assert_eq!(of("#1"), [1]);
        assert_eq!(of("caching"), [1]);
        assert_eq!(of("fix-login"), [2]);
        assert_eq!(of("main"), [1, 2, 3]);
        assert_eq!(of("octocat:main"), [3]);
        assert_eq!(of("  "), [1, 2, 3]);
    }

    #[test]
    fn qualifiers_match_and_what_a_row_does_not_say_is_left_to_github() {
        let rows = [
            PullRequestInfo {
                title: "Add cross-repo inbox".into(),
                author: "bharath".into(),
                labels: vec!["feature".into(), "ux".into()],
                assignees: vec!["bharath".into()],
                ..pr(10)
            },
            PullRequestInfo {
                title: "Fix race condition".into(),
                author: "alice".into(),
                labels: vec!["bug".into()],
                review_decision: "REVIEW_REQUIRED".into(),
                ..pr(11)
            },
        ];
        let of = |query| {
            numbers(&filter_pull_requests(
                &rows,
                Facet::All,
                query,
                Some("bharath"),
            ))
        };
        assert_eq!(of("author:alice"), [11]);
        assert_eq!(of("author:@me"), [10]);
        assert_eq!(of("label:ux"), [10]);
        assert_eq!(of("@me"), [10]);
        for query in [
            "review-requested:@me",
            "involves:@me",
            "review-requested:alice",
        ] {
            assert!(of(query).is_empty());
            assert!(query_needs_github(&format!("fix {query}")));
        }
        assert!(!query_needs_github("author:@me label:ux inbox"));
        assert!(!query_needs_github("\"involves: everyone\""));
        assert!(filter_pull_requests(&rows, Facet::All, "@me", None).is_empty());
    }

    #[test]
    fn risk_orders_high_first_and_keeps_ties() {
        let mut rows = [pr(1), pr(2), pr(3), pr(4), pr(5)];
        sort_by_risk(&mut rows, |pr| {
            [
                None,
                Some("low"),
                None,
                Some("high"),
                Some("medium"),
                Some("high"),
            ][pr.number as usize]
                .map(String::from)
        });
        assert_eq!(numbers(&rows), [3, 5, 4, 1, 2]);
    }

    #[test]
    fn a_search_takes_its_state_out_of_the_query() {
        let of = |q: &str, s| search_request(q, s);
        assert_eq!(
            of(
                "  author:@me label:\"good first issue\" crash ",
                PrState::Open
            ),
            (
                PrState::Open,
                "author:@me label:\"good first issue\" crash".into()
            )
        );
        assert_eq!(
            of("old fix", PrState::Merged),
            (PrState::Merged, "old fix".into())
        );
        assert_eq!(
            of("is:merged author:alice", PrState::Open),
            (PrState::Merged, "author:alice".into())
        );
        assert_eq!(
            of("author:alice STATE:Closed", PrState::Open),
            (PrState::Closed, "author:alice".into())
        );
        assert_eq!(
            of("is:merged is:open x", PrState::Closed),
            (PrState::Open, "x".into())
        );
        assert_eq!(
            of("is:merged", PrState::Open),
            (PrState::Merged, String::new())
        );
        for query in [
            "is:draft",
            "-is:merged x",
            "is:mergedish",
            "\"why is:closed wins\"",
            "this:open",
        ] {
            assert_eq!(of(query, PrState::Open), (PrState::Open, query.into()));
        }
    }

    #[test]
    fn a_number_is_read_with_or_without_its_hash() {
        assert_eq!(direct_number("74"), Some(74));
        assert_eq!(direct_number("  #123  "), Some(123));
        for raw in [
            "",
            "   ",
            "0",
            "#0",
            "-5",
            "#-5",
            "74a",
            "1.5",
            "##74",
            "99999999999999999999",
        ] {
            assert_eq!(direct_number(raw), None, "{raw}");
        }
    }

    #[test]
    fn pages_join_without_doubles_and_a_refresh_drops_what_left() {
        let duplicate = PullRequestInfo {
            title: "duplicate".into(),
            ..pr(79)
        };
        let merged = merge_pages(&[pr(81), pr(80), pr(79)], &[duplicate, pr(78)]);
        assert_eq!(numbers(&merged), [81, 80, 79, 78]);
        assert_eq!(merged[2].title, "pull 79");

        let at = |n: u64| PullRequestInfo {
            created_at: format!("2026-01-{n:02}T00:00:00Z"),
            ..pr(n)
        };
        let loaded = [at(9), at(8), at(7), at(6), at(5)];
        assert_eq!(
            numbers(&refresh_first_page(&loaded, &[at(9), at(7), at(6)])),
            [9, 7, 6, 5]
        );
        assert_eq!(
            numbers(&refresh_first_page(&loaded, &[at(10), at(9), at(8)])),
            [10, 9, 8, 7, 6, 5]
        );
        let renamed = PullRequestInfo {
            title: "renamed".into(),
            ..at(9)
        };
        assert_eq!(refresh_first_page(&loaded, &[renamed])[0].title, "renamed");
        let unknown = PullRequestInfo {
            created_at: String::new(),
            ..pr(3)
        };
        assert_eq!(numbers(&refresh_first_page(&[unknown], &[at(9)])), [9, 3]);
    }

    #[test]
    fn a_failed_listing_keeps_the_list_of_the_same_repository_only() {
        let held = GitHubContext {
            owner: "acme".into(),
            pull_requests: vec![pr(1), pr(2)],
            prs_truncated: true,
            prs_end_cursor: Some("c1".into()),
            prs_total_count: Some(80),
            ..Default::default()
        };
        let failed = GitHubContext {
            owner: "acme".into(),
            prs_error: Some("HTTP 502".into()),
            warnings: vec!["w".into()],
            ..Default::default()
        };
        let merged = merge_context(Some(&held), failed.clone());
        assert_eq!(merged.pull_requests.len(), 2);
        assert!(merged.prs_truncated);
        assert_eq!(merged.prs_end_cursor.as_deref(), Some("c1"));
        assert_eq!(merged.prs_total_count, Some(80));
        assert_eq!(merged.prs_error.as_deref(), Some("HTTP 502"));
        assert_eq!(merged.warnings, ["w"]);
        assert_eq!(
            merge_context(Some(&merged), failed.clone())
                .pull_requests
                .len(),
            2
        );

        let good = GitHubContext {
            owner: "acme".into(),
            ..Default::default()
        };
        assert!(merge_context(Some(&held), good).pull_requests.is_empty());
        let other = GitHubContext {
            owner: "other".into(),
            ..failed.clone()
        };
        assert!(merge_context(Some(&held), other).pull_requests.is_empty());
        let broken = GitHubContext {
            error: Some("down".into()),
            ..held
        };
        assert!(merge_context(Some(&broken), failed.clone())
            .pull_requests
            .is_empty());
        assert!(merge_context(None, failed).pull_requests.is_empty());
    }

    #[test]
    fn issues_releases_runs_and_review_requests_filter() {
        let issue = |number, title: &str, author: &str, labels: &[&str]| IssueInfo {
            number,
            title: title.into(),
            author: author.into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            ..Default::default()
        };
        let issues = [
            issue(1, "crash on save", "ada", &["bug"]),
            issue(2, "docs typo", "grace", &[]),
        ];
        for (query, count) in [("bug", 1), ("grace", 1), ("#2", 1), ("", 2)] {
            assert_eq!(filter_issues(&issues, query).len(), count);
        }
        let releases = [
            ReleaseInfo::default(),
            ReleaseInfo {
                is_latest: true,
                ..Default::default()
            },
        ];
        assert_eq!(filter_releases(&releases, true).len(), 1);
        assert_eq!(filter_releases(&releases, false).len(), 2);
        assert!(filter_releases(&releases[..1], true).is_empty());
        let run = |id, branch: &str| WorkflowRunInfo {
            id,
            head_branch: branch.into(),
            ..Default::default()
        };
        let runs = [run(1, "main"), run(2, "feat")];
        assert_eq!(runs_on_branch(&runs, "feat")[0].id, 2);
        assert_eq!(runs_on_branch(&runs, "  ").len(), 2);

        let ask = |slug: &str, number, title: &str, author: &str| ReviewRequest {
            repo_slug: slug.into(),
            number,
            title: title.into(),
            author: author.into(),
            ..Default::default()
        };
        let rows = [
            ask("acme/app", 7, "PR 7", "ada"),
            ask("acme/site", 7, "Fix Login", "grace"),
            ask("acme/app", 12, "PR 12", "ada"),
        ];
        let groups = group_review_requests(&rows);
        assert_eq!(
            groups[0].1.iter().map(|r| r.number).collect::<Vec<_>>(),
            [7, 12]
        );
        assert_eq!(groups[1].0, "acme/site");
        for (query, count) in [
            (" ", 3),
            ("ACME/SITE", 1),
            ("#12", 1),
            ("login", 1),
            ("@grace", 1),
            ("nothing", 0),
        ] {
            assert_eq!(filter_review_requests(&rows, query).len(), count, "{query}");
        }
    }

    #[test]
    fn an_age_is_said_only_when_it_is_known() {
        for (at, says) in [
            ("2026-09-04T11:59:30Z", "just now"),
            ("2026-09-04T11:30:00Z", "30m ago"),
            ("2026-09-04T06:00:00Z", "6h ago"),
            ("2026-09-01T12:00:00Z", "3d ago"),
            ("2026-06-04T12:00:00Z", "3mo ago"),
            ("2024-09-04T12:00:00Z", "2y ago"),
            ("2027-01-01T00:00:00Z", "just now"),
            ("", ""),
            ("not a date", ""),
        ] {
            assert_eq!(relative_age(at, now()), says);
        }
        assert!(!date_time(now()).is_empty());
    }

    #[test]
    fn velocity_measures_what_is_known_and_leaves_drafts_out() {
        let ago = |hours: i64| {
            let at = now() - hours * 3600;
            let (y, m, d) = waylode_gpui_views::kit::format::civil_from_days(at.div_euclid(86400));
            let s = at.rem_euclid(86400);
            format!(
                "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
                s / 3600,
                s / 60 % 60,
                s % 60
            )
        };
        let timed = |open: i64, review: Option<i64>, is_draft| PullRequestInfo {
            created_at: ago(open),
            first_review_at: review.map(ago).unwrap_or_default(),
            is_draft,
            ..pr(1)
        };
        let of = |prs: &[PullRequestInfo]| summarize_velocity(prs, now());
        assert_eq!(of(&[]), Velocity::default());
        let drafts = of(&[timed(100, None, true), timed(10, None, false)]);
        assert_eq!(
            (drafts.considered, drafts.median_open_hours),
            (1, Some(10.0))
        );
        let old = of(&[
            timed(1, None, false),
            timed(2, None, false),
            timed(8760, None, false),
        ]);
        assert_eq!(
            (old.median_open_hours, old.oldest_open_hours),
            (Some(2.0), Some(8760.0))
        );
        let even = of(&[2, 4, 6, 8].map(|h| timed(h, None, false)));
        assert_eq!(even.median_open_hours, Some(5.0));
        let waits = of(&[
            timed(48, Some(46), false),
            timed(48, None, false),
            timed(10, None, false),
        ]);
        assert_eq!(
            (waits.awaiting_review, waits.median_first_review_hours),
            (2, Some(2.0))
        );
        let skewed = of(&[timed(10, Some(20), false), timed(-10, None, false)]);
        assert_eq!(skewed.median_first_review_hours, Some(0.0));
        let unknown = of(&[
            PullRequestInfo {
                created_at: String::new(),
                ..pr(1)
            },
            timed(6, None, false),
        ]);
        assert_eq!(
            (unknown.considered, unknown.median_open_hours),
            (2, Some(6.0))
        );
        for (hours, says) in [
            (Some(0.4), "<1h"),
            (Some(5.0), "5h"),
            (Some(30.0), "1d"),
            (Some(480.0), "2w"),
            (None, "—"),
        ] {
            assert_eq!(format_hours(hours), says);
        }
    }
}
