// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Releases and the commits that go out with them.

use waylode_gpui_views::kit::format::{date, parse_rfc3339};

use crate::wire::CommitReviewReport;

pub fn release_date(text: &str) -> String {
    parse_rfc3339(text).map_or_else(|| text.to_string(), date)
}

fn numbers(text: &str) -> Option<[u64; 3]> {
    let parts: Vec<u64> = text
        .split('.')
        .map(|part| {
            let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| part.parse().ok()).flatten()
        })
        .collect::<Option<_>>()?;
    parts.try_into().ok()
}

/// The tag after the newest release, or after the newest beta when there is
/// no release yet.
pub fn suggested_tag(tags: &[String]) -> String {
    let versions = tags.iter().filter_map(|tag| tag.strip_prefix('v'));
    if let Some([major, minor, patch]) = versions.clone().filter_map(numbers).max() {
        return format!("v{major}.{minor}.{}", patch + 1);
    }
    let beta = |text: &str| {
        let (version, beta) = text.split_once("-beta.")?;
        let digits = !beta.starts_with('0') && beta.bytes().all(|b| b.is_ascii_digit());
        Some((
            numbers(version)?,
            beta.parse::<u64>().ok().filter(|_| digits)?,
        ))
    };
    match versions.filter_map(beta).max() {
        Some(([major, minor, patch], beta)) => {
            format!("v{major}.{minor}.{patch}-beta.{}", beta + 1)
        }
        None => "v0.0.1".into(),
    }
}

pub fn summarize_review(report: &CommitReviewReport) -> String {
    if report.truncated {
        format!(
            "Reviewed {} of {} outgoing commits (capped).",
            report.reviewed_commits, report.total_commits
        )
    } else {
        format!("Reviewed all {} outgoing commits.", report.reviewed_commits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggest(tags: &[&str]) -> String {
        let tags: Vec<String> = tags.iter().map(|tag| tag.to_string()).collect();
        suggested_tag(&tags)
    }

    #[test]
    fn the_next_tag_follows_the_newest() {
        assert_eq!(
            suggest(&["v1.2.9", "v1.3.0-beta.1", "not-a-release"]),
            "v1.2.10"
        );
        assert_eq!(suggest(&["v1.2.9", "v1.2.10", "v1.1.99"]), "v1.2.11");
        assert_eq!(suggest(&[]), "v0.0.1");
        assert_eq!(
            suggest(&["v1.3.0-beta.1", "v1.3.0-beta.2", "v1.3.0-beta.09"]),
            "v1.3.0-beta.3"
        );
        assert_eq!(
            suggest(&["v1.3.0-beta.1", "v1.4.0-beta.1"]),
            "v1.4.0-beta.2"
        );
    }

    #[test]
    fn a_date_that_is_not_one_is_shown_as_it_came() {
        assert_eq!(release_date(""), "");
        assert!(release_date("2026-08-25T12:00:00Z").contains("2026"));
        assert_eq!(release_date("not-a-date"), "not-a-date");
    }

    #[test]
    fn a_capped_review_says_so() {
        let mut report = CommitReviewReport {
            total_commits: 620,
            reviewed_commits: 500,
            truncated: true,
            ..Default::default()
        };
        assert_eq!(
            summarize_review(&report),
            "Reviewed 500 of 620 outgoing commits (capped)."
        );
        report.truncated = false;
        report.reviewed_commits = 3;
        assert_eq!(
            summarize_review(&report),
            "Reviewed all 3 outgoing commits."
        );
    }
}
