// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The pull request a commit belongs to. Ported from
//! `src/lib/github/commitPullRequest.ts`.

use waylode_gpui_views::kit::widgets::Tone;

use crate::wire::PullRequestInfo;

/// The last read of open pull requests, handed over by the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullRequestRead {
    pub prs: Vec<PullRequestInfo>,
    pub host: String,
    pub owner: String,
    pub repo: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitPullRequest {
    pub number: u64,
    pub pr: Option<PullRequestInfo>,
    /// The commit is the pull request's head.
    pub is_head: bool,
    /// Known without guessing the repository.
    pub url: Option<String>,
}

fn number(digits: &str) -> Option<u64> {
    let plain = (1..=9).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    if plain && !digits.starts_with('0') {
        digits.parse().ok()
    } else {
        None
    }
}

/// The number GitHub wrote into a merge or squash subject.
pub fn number_in_subject(subject: &str) -> Option<u64> {
    let line = subject.split('\n').next().unwrap_or_default();
    let merged = line
        .strip_prefix("Merge pull request #")
        .and_then(|rest| rest.split_once(" from "))
        .filter(|(_, from)| from.starts_with(|c: char| !c.is_whitespace()))
        .and_then(|(digits, _)| number(digits));
    merged.or_else(|| {
        let (_, digits) = line.trim_end().strip_suffix(')')?.rsplit_once("(#")?;
        number(digits)
    })
}

pub fn find(
    read: Option<&PullRequestRead>,
    commit: &str,
    subject: &str,
) -> Option<CommitPullRequest> {
    let prs = read.map_or(&[][..], |read| &read.prs);
    if let Some(pr) = prs
        .iter()
        .find(|pr| !commit.is_empty() && pr.head_oid == commit)
    {
        return Some(CommitPullRequest {
            number: pr.number,
            url: Some(pr.url.clone()),
            pr: Some(pr.clone()),
            is_head: true,
        });
    }
    let number = number_in_subject(subject)?;
    let pr = prs.iter().find(|pr| pr.number == number).cloned();
    let url = match &pr {
        Some(pr) => Some(pr.url.clone()),
        None => read
            .filter(|read| !read.owner.is_empty() && !read.repo.is_empty())
            .map(|read| {
                let host = if read.host.is_empty() {
                    "github.com"
                } else {
                    &read.host
                };
                format!("https://{host}/{}/{}/pull/{number}", read.owner, read.repo)
            }),
    };
    Some(CommitPullRequest {
        number,
        pr,
        is_head: false,
        url,
    })
}

impl CommitPullRequest {
    pub fn unlisted_title(&self, read: bool) -> String {
        let why = if read {
            "the last read of open pull requests doesn't list it"
        } else {
            "this repository's pull requests haven't been read yet"
        };
        format!("Open #{}. Its details aren't loaded: {why}.", self.number)
    }

    pub fn line(&self) -> String {
        let Some(pr) = &self.pr else {
            return format!("Subject names #{}. Its details aren't loaded.", self.number);
        };
        let lead = if self.is_head { "Head of" } else { "Names" };
        format!(
            "{lead} pull request #{}: {} ({})",
            self.number,
            pr.title,
            checks(&pr.ci_status).0.to_lowercase()
        )
    }
}

/// What a pull request's checks say. A status not known is not a pass.
pub fn checks(status: &str) -> (&'static str, Tone) {
    match status {
        "success" => ("Checks passed", Tone::Ok),
        "failure" => ("Checks failing", Tone::Danger),
        "pending" => ("Checks running", Tone::Warn),
        "none" => ("No checks", Tone::Neutral),
        _ => ("Checks unknown", Tone::Muted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read() -> PullRequestRead {
        PullRequestRead {
            prs: vec![PullRequestInfo {
                number: 12,
                title: "Add search".into(),
                url: "https://github.com/o/r/pull/12".into(),
                ci_status: "success".into(),
                head_oid: "a".repeat(40),
                ..Default::default()
            }],
            host: String::new(),
            owner: "o".into(),
            repo: "r".into(),
        }
    }

    #[test]
    fn reads_the_two_subjects_github_writes() {
        for (subject, number) in [
            ("Merge pull request #41 from ada/feature", 41),
            ("Add search (#42)", 42),
            ("Revert \"Add search (#42)\" (#43)", 43),
            ("Add search (#42)\n\nCloses it (#7)", 42),
        ] {
            assert_eq!(number_in_subject(subject), Some(number));
        }
        for subject in [
            "",
            "Fix #12 for real",
            "Revert \"Add search (#42)\"",
            "Merge pull request #41",
            "Add search (#0)",
            "Add search (#1234567890)",
            "Subject\n\nBody (#7)",
            "Merge branch 'x' (#7) into y",
        ] {
            assert_eq!(number_in_subject(subject), None, "{subject}");
        }
    }

    #[test]
    fn the_head_wins_over_a_number_in_the_subject() {
        let found = find(Some(&read()), &"a".repeat(40), "Stack on search (#99)").unwrap();
        assert!(found.is_head && found.number == 12);
        assert_eq!(
            found.line(),
            "Head of pull request #12: Add search (checks passed)"
        );
        let named = find(Some(&read()), "b", "Merge pull request #12 from o/feature").unwrap();
        assert!(!named.is_head && named.pr.is_some());
    }

    #[test]
    fn claims_nothing_about_a_number_it_has_not_read() {
        let found = find(Some(&read()), "b", "Old work (#3)").unwrap();
        assert_eq!(found.url.as_deref(), Some("https://github.com/o/r/pull/3"));
        assert_eq!(found.line(), "Subject names #3. Its details aren't loaded.");
        assert!(found.unlisted_title(true).contains("doesn't list it"));
        let unread = find(None, "b", "Old work (#3)").unwrap();
        assert_eq!(unread.url, None);
        assert!(unread.unlisted_title(false).contains("haven't been read"));
        assert_eq!(find(Some(&read()), "", "Plain subject"), None);
        assert_eq!(checks("success?").0, "Checks unknown");
    }
}
