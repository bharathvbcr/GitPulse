// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which pull request belongs to a branch, and what it says about itself.
//! Ports of `pullRequestMatch.ts` and the facts of `prPresentation.ts`.

use std::collections::{HashMap, HashSet};

use waylode_gpui_views::kit::widgets::Tone;

use crate::wire::{BranchInfo, PullRequestInfo};

/// Open pull requests of this repository by the branch they come from.
#[derive(Clone, Debug, Default)]
pub struct ByHead(HashMap<String, PullRequestInfo>);

/// Where the pull requests were read from, and what else has a name.
#[derive(Clone, Debug, Default)]
pub struct Scope {
    pub default_branch: Option<String>,
    pub remote: Option<String>,
    pub names: HashSet<String>,
}

impl ByHead {
    pub fn new(prs: &[PullRequestInfo]) -> Self {
        let mut by_head = HashMap::new();
        for pr in prs {
            let state = pr.state.to_uppercase();
            let open = state != "CLOSED" && state != "MERGED";
            if pr.head_ref.is_empty() || pr.is_cross_repository || !open {
                continue;
            }
            by_head
                .entry(pr.head_ref.clone())
                .or_insert_with(|| pr.clone());
        }
        Self(by_head)
    }

    pub fn find(&self, branch: &BranchInfo, scope: &Scope) -> Option<&PullRequestInfo> {
        if branch.name.is_empty() {
            return None;
        }
        let remote = scope.remote.as_deref().filter(|remote| !remote.is_empty());
        if branch.is_remote {
            return self.0.get(on_remote(&branch.name, remote)?);
        }
        let upstream = branch.upstream.as_deref();
        let pushed = upstream.and_then(|upstream| on_remote(upstream, remote));
        let own_name = upstream
            .and_then(|upstream| upstream.strip_suffix(&*branch.name))
            .is_some_and(|rest| rest.ends_with('/'));
        if remote.is_some() && own_name && pushed.is_none() {
            return None;
        }
        if let Some(own) = self.0.get(&branch.name) {
            return Some(own);
        }
        let (upstream, pushed) = (upstream?, pushed?);
        if Some(pushed) == scope.default_branch.as_deref() || branch.ahead_count > 0 {
            return None;
        }
        // A branch cut from another one's remote branch is not that one.
        let prefix = &upstream[..upstream.len() - pushed.len()];
        if scope.names.contains(pushed) || scope.names.contains(&format!("{prefix}{}", branch.name))
        {
            return None;
        }
        self.0.get(pushed)
    }
}

/// The name on the remote the pull requests are from, `None` on another one.
fn on_remote<'a>(name: &'a str, remote: Option<&str>) -> Option<&'a str> {
    match remote {
        Some(remote) => name.strip_prefix(remote)?.strip_prefix('/'),
        None => name.split_once('/').map(|(_, rest)| rest),
    }
    .filter(|rest| !rest.is_empty())
}

pub fn checks(pr: &PullRequestInfo) -> (&'static str, Tone) {
    match pr.ci_status.trim().to_lowercase().as_str() {
        "success" => ("Checks passed", Tone::Ok),
        "failure" => ("Checks failing", Tone::Danger),
        "pending" => ("Checks running", Tone::Warn),
        "none" => ("No checks", Tone::Neutral),
        _ => ("Checks unknown", Tone::Muted),
    }
}

fn review(pr: &PullRequestInfo) -> Option<&'static str> {
    Some(match pr.review_decision.trim().to_uppercase().as_str() {
        "APPROVED" => "approved",
        "CHANGES_REQUESTED" => "changes requested",
        "REVIEW_REQUIRED" => "review required",
        "" if pr.first_review_at.is_empty() => return None,
        "" => "reviewed",
        _ => "review state unknown",
    })
}

/// `Draft pull request #4, checks passed, approved`.
pub fn line(pr: &PullRequestInfo) -> String {
    let what = if pr.is_draft {
        "Draft pull request"
    } else {
        "Pull request"
    };
    let mut line = format!("{what} #{}, {}", pr.number, checks(pr).0.to_lowercase());
    if let Some(review) = review(pr) {
        line.push_str(", ");
        line.push_str(review);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::super::branch;
    use super::*;

    fn pr(number: u64, head: &str) -> PullRequestInfo {
        PullRequestInfo {
            number,
            state: "OPEN".into(),
            head_ref: head.into(),
            base_ref: "main".into(),
            ci_status: "success".into(),
            ..Default::default()
        }
    }

    fn local(name: &str, upstream: Option<&str>) -> BranchInfo {
        BranchInfo {
            upstream: upstream.map(Into::into),
            ..branch(name)
        }
    }

    fn remote(name: &str) -> BranchInfo {
        BranchInfo {
            is_remote: true,
            ..local(name, None)
        }
    }

    fn found(heads: &ByHead, branch: &BranchInfo, scope: Scope) -> Option<u64> {
        heads.find(branch, &scope).map(|pr| pr.number)
    }

    fn from(remote: &str) -> Scope {
        Scope {
            remote: Some(remote.into()),
            ..Default::default()
        }
    }

    #[test]
    fn only_open_pull_requests_of_this_repository_match() {
        let feat = local("feat", None);
        let of = |pr| found(&ByHead::new(&[pr]), &feat, Scope::default());
        assert_eq!(of(pr(1, "feat")), Some(1));
        let fork = PullRequestInfo {
            is_cross_repository: true,
            ..pr(1, "feat")
        };
        assert_eq!(of(fork), None);
        for state in ["MERGED", "closed"] {
            let done = PullRequestInfo {
                state: state.into(),
                ..pr(1, "feat")
            };
            assert_eq!(of(done), None);
        }
    }

    #[test]
    fn an_upstream_of_another_name_and_a_remote_row_match() {
        let heads = ByHead::new(&[pr(1, "feature/fix")]);
        let any = Scope::default;
        assert_eq!(
            found(&heads, &local("fix", Some("origin/feature/fix")), any()),
            Some(1)
        );
        assert_eq!(found(&heads, &remote("origin/feature/fix"), any()), Some(1));
        assert_eq!(found(&heads, &local("fix", None), any()), None);
    }

    #[test]
    fn a_branch_does_not_take_the_pull_request_of_the_one_it_was_cut_from() {
        let scope = || Scope {
            default_branch: Some("main".into()),
            ..Default::default()
        };
        let heads = ByHead::new(&[pr(1, "main")]);
        assert_eq!(
            found(&heads, &local("fix", Some("origin/main")), scope()),
            None
        );
        assert_eq!(
            found(&heads, &local("main", Some("origin/main")), scope()),
            Some(1)
        );

        let part = local("part-2", Some("origin/part-1"));
        let both = ByHead::new(&[pr(10, "part-1"), pr(11, "part-2")]);
        assert_eq!(found(&both, &part, Scope::default()), Some(11));
        let first = ByHead::new(&[pr(10, "part-1")]);
        for names in [["part-1", "part-2"], ["part-2", "origin/part-2"]] {
            let names = names.iter().map(|name| name.to_string()).collect();
            let scope = Scope {
                names,
                ..Default::default()
            };
            assert_eq!(found(&first, &part, scope), None);
        }
        let ahead = BranchInfo {
            ahead_count: 2,
            ..part
        };
        assert_eq!(found(&first, &ahead, Scope::default()), None);
    }

    #[test]
    fn a_branch_of_another_remote_does_not_match() {
        let heads = ByHead::new(&[pr(1, "develop")]);
        assert_eq!(
            found(&heads, &remote("alice/develop"), from("origin")),
            None
        );
        assert_eq!(
            found(
                &heads,
                &local("develop", Some("alice/develop")),
                from("origin")
            ),
            None
        );
        assert_eq!(
            found(&heads, &remote("origin/develop"), from("origin")),
            Some(1)
        );
        assert_eq!(
            found(&heads, &remote("team/up/develop"), from("team/up")),
            Some(1)
        );
    }

    #[test]
    fn a_line_says_checks_and_review() {
        assert_eq!(line(&pr(4, "x")), "Pull request #4, checks passed");
        let draft = PullRequestInfo {
            is_draft: true,
            ci_status: "odd".into(),
            review_decision: "APPROVED".into(),
            ..pr(4, "x")
        };
        assert_eq!(
            line(&draft),
            "Draft pull request #4, checks unknown, approved"
        );
    }
}
