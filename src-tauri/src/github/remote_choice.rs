// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which GitHub repository a checkout with several remotes works with.
//!
//! In a fork checkout `origin` is the fork and the pull requests and issues
//! live in the parent. `gh` already records that answer, as the git setting
//! `remote.<name>.gh-resolved`: `gh repo fork --clone` and `gh repo clone` of a
//! fork write it, and so does `gh repo set-default`. Every GitHub feature asks
//! here, so all of them and `gh` itself agree. Without that setting `origin`
//! stays the default.

use super::{
    parse_github_remote_url, pick_named_github_remote_with, ssh_alias, trusted_github_remote,
    GitHubRepoRef, NamedGitHubRemote,
};
use crate::engine::git_cli::{git_captured, git_text};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The read of every remote's `gh-resolved` setting, words after `git`.
pub(crate) const CHOICE_ARGS: [&str; 4] =
    ["config", "--get-regexp", "-z", r"^remote\..*\.gh-resolved$"];

type Resolve<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The recorded answers, as (remote name, value). The value is `base` for the
/// remote itself, or the `owner/repo` that remote stands for.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RemoteChoice(Vec<(String, String)>);

impl RemoteChoice {
    /// Parses `git config --get-regexp -z` output: `key\nvalue` records, each
    /// ended by a NUL. A remote's name may hold dots, so only the fixed ends of
    /// the key are removed.
    pub(crate) fn parse(raw: &str) -> Self {
        Self(
            raw.split('\0')
                .filter_map(|record| {
                    let (key, value) = record.split_once('\n')?;
                    let name = key.strip_prefix("remote.")?.strip_suffix(".gh-resolved")?;
                    let value = value.trim();
                    (!name.is_empty() && !value.is_empty())
                        .then(|| (name.to_string(), value.to_string()))
                })
                .collect(),
        )
    }
}

/// The remotes of `git remote -v` that are fetched from, as (name, URL).
fn fetch_remotes(remote_v: &str) -> impl Iterator<Item = (&str, &str)> {
    remote_v.lines().filter_map(|line| {
        let mut parts = line.split_whitespace();
        let (name, url) = (parts.next()?, parts.next()?);
        (!matches!(parts.next(), Some("(push)"))).then_some((name, url))
    })
}

/// Whether there is anything to choose: more than one remote is fetched from.
/// The usual checkout has one, and costs no second git.
pub(crate) fn has_a_choice(remote_v: &str) -> bool {
    let mut names = fetch_remotes(remote_v).map(|(name, _)| name);
    let Some(first) = names.next() else {
        return false;
    };
    names.any(|name| name != first)
}

/// Runs [`CHOICE_ARGS`]. git exits 1 and says nothing when no key matches: an
/// honest "nothing recorded". Any other failure is an error, because guessing
/// here would aim a comment or a merge at another repository.
pub(crate) fn read_choice(repo: &Path, args: &[&str]) -> Result<String, CommandError> {
    let run = git_captured(repo, args)?;
    if run.incomplete.is_none() && run.success {
        return Ok(String::from_utf8_lossy(&run.stdout).into_owned());
    }
    if run.incomplete.is_none() && run.status_code == 1 && run.stderr.is_empty() {
        return Ok(String::new());
    }
    Err(format!(
        "Couldn't read which remote GitHub uses: {}",
        match &run.incomplete {
            Some(reason) => format!("git config {}", reason.describe()),
            None => String::from_utf8_lossy(&run.stderr).trim().to_string(),
        }
    )
    .into())
}

/// `git remote -v` and the recorded choice, for a repository already validated.
pub(crate) fn read(repo: &Path) -> Result<(String, RemoteChoice), CommandError> {
    let remote_v = git_text(repo, &["remote", "-v"])?;
    let choice = if has_a_choice(&remote_v) {
        RemoteChoice::parse(&read_choice(repo, &CHOICE_ARGS)?)
    } else {
        RemoteChoice::default()
    };
    Ok((remote_v, choice))
}

/// The recorded remote when it is a GitHub remote of this checkout, else the
/// default rule of [`super::pick_named_github_remote`].
pub(crate) fn pick(remote_v: &str, choice: &RemoteChoice) -> Option<NamedGitHubRemote> {
    pick_with(remote_v, choice, &ssh_alias::resolve_ssh_host)
}

pub(crate) fn pick_with(
    remote_v: &str,
    choice: &RemoteChoice,
    resolve: Resolve<'_>,
) -> Option<NamedGitHubRemote> {
    choice
        .0
        .iter()
        .find_map(|(chosen, value)| {
            fetch_remotes(remote_v).find_map(|(name, url)| {
                // A repository named by `owner/repo` counts only when a remote
                // points at it: git has nothing to fetch its refs from otherwise.
                let named = if value == "base" {
                    name == chosen
                } else {
                    parse_github_remote_url(url)
                        .is_some_and(|parsed| parsed.slug().eq_ignore_ascii_case(value))
                };
                let github = named
                    .then(|| trusted_github_remote(url, resolve))
                    .flatten()?;
                Some(NamedGitHubRemote {
                    name: name.to_string(),
                    github,
                })
            })
        })
        .or_else(|| pick_named_github_remote_with(remote_v, resolve))
}

/// Every GitHub remote that is fetched from.
fn github_remotes(remote_v: &str, resolve: Resolve<'_>) -> Vec<NamedGitHubRemote> {
    fetch_remotes(remote_v)
        .filter_map(|(name, url)| {
            Some(NamedGitHubRemote {
                name: name.to_string(),
                github: trusted_github_remote(url, resolve)?,
            })
        })
        .collect()
}

fn same_repository(a: &GitHubRepoRef, b: &GitHubRepoRef) -> bool {
    a.host.eq_ignore_ascii_case(&b.host) && a.slug().eq_ignore_ascii_case(&b.slug())
}

/// One GitHub remote the person can work with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRemoteOption {
    pub name: String,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub selected: bool,
}

/// The remotes to offer; empty when they name fewer than two repositories.
pub(crate) fn options(
    remote_v: &str,
    choice: &RemoteChoice,
    resolve: Resolve<'_>,
) -> Vec<GitHubRemoteOption> {
    let found = github_remotes(remote_v, resolve);
    let several = found
        .iter()
        .any(|remote| !same_repository(&remote.github, &found[0].github));
    let Some(selected) = pick_with(remote_v, choice, resolve).filter(|_| several) else {
        return Vec::new();
    };
    found
        .into_iter()
        .map(|remote| GitHubRemoteOption {
            selected: remote.name == selected.name,
            name: remote.name,
            host: remote.github.host,
            owner: remote.github.owner,
            repo: remote.github.name,
        })
        .collect()
}

/// How `origin` differs from the default repository `default`, in words; `None`
/// when `origin` points there, or when there is no `origin` and no remote names
/// another repository.
pub(crate) fn origin_apart(
    remote_v: &str,
    default: &GitHubRepoRef,
    resolve: Resolve<'_>,
) -> Option<String> {
    let name = super::gh_repo_flag_value;
    match fetch_remotes(remote_v).find(|(remote, _)| *remote == "origin") {
        Some((_, url)) => match trusted_github_remote(url, resolve) {
            Some(origin) if same_repository(&origin, default) => None,
            Some(origin) => Some(format!("its `origin` is {}", name(&origin))),
            None => Some("its `origin` is not a GitHub repository".to_string()),
        },
        None => github_remotes(remote_v, resolve)
            .into_iter()
            .find(|remote| !same_repository(&remote.github, default))
            .map(|remote| {
                format!(
                    "it has no `origin`, and its remote `{}` is {}",
                    remote.name,
                    name(&remote.github)
                )
            }),
    }
}

/// The repository an unattended write goes to, and whether it is the default
/// one. It is the default or `origin`'s, never another configured remote's.
/// `named` is what the caller asked for, and must be given when `origin` is not
/// the default.
pub(crate) fn write_target(
    remote_v: &str,
    choice: &RemoteChoice,
    named: Option<&str>,
    resolve: Resolve<'_>,
) -> Result<(GitHubRepoRef, bool), String> {
    let default = pick_with(remote_v, choice, resolve)
        .ok_or_else(|| "No GitHub remote configured".to_string())?
        .github;
    let name = super::gh_repo_flag_value;
    let Some(named) = named.map(str::trim).filter(|named| !named.is_empty()) else {
        return match origin_apart(remote_v, &default, resolve) {
            None => Ok((default, true)),
            Some(apart) => Err(format!(
                "Nothing was sent: this checkout's default GitHub repository is {}, but {apart}. Name the one to write to as `repository`.",
                name(&default)
            )),
        };
    };
    let origin = fetch_remotes(remote_v)
        .find(|(remote, _)| *remote == "origin")
        .and_then(|(_, url)| trusted_github_remote(url, resolve));
    let is_named = |repo: &GitHubRepoRef| {
        name(repo).eq_ignore_ascii_case(named) || repo.slug().eq_ignore_ascii_case(named)
    };
    if is_named(&default) {
        return Ok((default, true));
    }
    match origin {
        // Not the default, which `is_named` has just ruled out.
        Some(origin) if is_named(&origin) => Ok((origin, false)),
        origin => {
            let other = origin
                .filter(|origin| !same_repository(origin, &default))
                .map(|origin| format!(", or the one `origin` points at, {}", name(&origin)))
                .unwrap_or_default();
            Err(format!(
                "Nothing was sent: an agent may write only to this checkout's default GitHub repository, {}{other}. A person can write to {named} with gh.",
                name(&default)
            ))
        }
    }
}

/// The GitHub remote called `name`.
pub(crate) fn by_name(remote_v: &str, name: &str, resolve: Resolve<'_>) -> Option<GitHubRepoRef> {
    fetch_remotes(remote_v)
        .find(|(remote, _)| *remote == name)
        .and_then(|(_, url)| trusted_github_remote(url, resolve))
}

/// The remote whose repository is `slug` (`owner/repo`).
#[cfg(any(test, feature = "github-sync"))]
pub(crate) fn by_slug(remote_v: &str, slug: &str, resolve: Resolve<'_>) -> Option<GitHubRepoRef> {
    github_remotes(remote_v, resolve)
        .into_iter()
        .map(|remote| remote.github)
        .find(|github| github.slug().eq_ignore_ascii_case(slug))
}

/// The name of the first remote that is fetched from: the only one, unless
/// [`has_a_choice`]. Empty without any.
pub(crate) fn first_name(remote_v: &str) -> &str {
    fetch_remotes(remote_v).next().map_or("", |(name, _)| name)
}

/// The GitHub repositories on `host` that `remote` pushes to. A remote can push
/// to more than one URL, and to another repository than it fetches from.
fn push_repositories(
    remote_v: &str,
    host: &str,
    remote: &str,
    resolve: Resolve<'_>,
) -> Vec<GitHubRepoRef> {
    remote_v
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let (name, url) = (parts.next()?, parts.next()?);
            (name == remote && parts.next() == Some("(push)")).then_some(url)
        })
        .filter_map(|url| trusted_github_remote(url, resolve))
        .filter(|repo| repo.host.eq_ignore_ascii_case(host))
        .collect()
}

/// How a pull request into `base` names its head branch. A branch pushed to
/// another owner's repository is `owner:branch`; without the owner, GitHub
/// looks for it in `base` and finds nothing. `push_remote` is the remote git
/// pushes the branch to, empty when none is configured. When it pushes to
/// another repository than it fetches from, that one is named
/// ([`published_head`]), or the head refused.
pub(crate) fn pull_request_head(
    remote_v: &str,
    base: &GitHubRepoRef,
    branch: &str,
    push_remote: &str,
    resolve: Resolve<'_>,
) -> Result<String, String> {
    let push_remote = if push_remote.is_empty() {
        "origin"
    } else {
        push_remote
    };
    let fetched = by_name(remote_v, push_remote, resolve);
    let pushed_to = push_repositories(remote_v, &base.host, push_remote, resolve);
    let is_fetched = |to: &GitHubRepoRef| {
        fetched
            .as_ref()
            .is_some_and(|from| same_repository(from, to))
    };
    if !pushed_to.is_empty() && !pushed_to.iter().any(is_fetched) {
        return published_head(remote_v, base, branch, push_remote, resolve);
    }
    Ok(head_in(fetched, base, branch))
}

/// [`pull_request_head`] of a branch pushed to `remote`: the repository is the
/// one that remote's push URL names, which need not be the one it fetches from.
/// Refused when `--head` has no name for the branch there: the bare name would
/// mean a branch of `base`.
pub(crate) fn published_head(
    remote_v: &str,
    base: &GitHubRepoRef,
    branch: &str,
    remote: &str,
    resolve: Resolve<'_>,
) -> Result<String, String> {
    // Of several, one that GitHub can use is enough.
    let pushed_to = push_repositories(remote_v, &base.host, remote, resolve);
    let can_name = |head: &&GitHubRepoRef| {
        same_repository(head, base) || !head.owner.eq_ignore_ascii_case(&base.owner)
    };
    if let Some(head) = pushed_to.iter().find(can_name) {
        return Ok(head_in(Some(head.clone()), base, branch));
    }
    let name = super::gh_repo_flag_value;
    let why = match pushed_to.first() {
        Some(other) => format!(
            "it pushes to {}, another repository of the same owner",
            name(other)
        ),
        None => format!("it does not push to a repository on {}", base.host),
    };
    Err(format!(
        "A pull request into {} cannot be opened from `{branch}` on the remote `{remote}`: {why}. \
         Push `{branch}` to {0} or to a fork of it first, then try again.",
        name(base)
    ))
}

/// Refuses a pull request into `base` of `repository` when `base` is on `remote`,
/// and none of the URLs that remote pushes to is `repository`.
pub(crate) fn pushed_base(
    remote_v: &str,
    repository: &GitHubRepoRef,
    base: &str,
    remote: &str,
    resolve: Resolve<'_>,
) -> Result<(), String> {
    let there = push_repositories(remote_v, &repository.host, remote, resolve);
    if there.iter().any(|repo| same_repository(repo, repository)) {
        return Ok(());
    }
    let name = super::gh_repo_flag_value;
    let goes_to = there
        .first()
        .map(|other| format!(", which pushes to {}", name(other)))
        .unwrap_or_default();
    Err(format!(
        "The base branch `{base}` is on the remote `{remote}`{goes_to}, and GitHub needs it in \
         {0}, where the pull request goes. Push `{base}` to {0} first, or make the repository it \
         is in the default GitHub repository.",
        name(repository)
    ))
}

/// The remotes that are fetched from, and whether each has anything to do with
/// `repository`: it fetches from there or pushes to it.
pub(crate) fn remotes_at<'a>(
    remote_v: &'a str,
    repository: &GitHubRepoRef,
    resolve: Resolve<'_>,
) -> Vec<(&'a str, bool)> {
    fetch_remotes(remote_v)
        .map(|(name, url)| {
            let at = |repo: &GitHubRepoRef| same_repository(repo, repository);
            let fetches = trusted_github_remote(url, resolve).is_some_and(|repo| at(&repo));
            let pushes = || push_repositories(remote_v, &repository.host, name, resolve);
            (name, fetches || pushes().iter().any(at))
        })
        .collect()
}

fn head_in(head: Option<GitHubRepoRef>, base: &GitHubRepoRef, branch: &str) -> String {
    match head {
        Some(head)
            if head.host.eq_ignore_ascii_case(&base.host)
                && !head.owner.eq_ignore_ascii_case(&base.owner) =>
        {
            format!("{}:{branch}", head.owner)
        }
        _ => branch.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORK: &str = "origin\thttps://github.com/me/app.git (fetch)\n\
                        origin\thttps://github.com/me/app.git (push)\n\
                        upstream\thttps://github.com/acme/app.git (fetch)\n\
                        upstream\thttps://github.com/acme/app.git (push)\n";

    fn no_alias(_: &str) -> Option<String> {
        None
    }

    fn picked(remote_v: &str, config: &str) -> Option<(String, String)> {
        pick_with(remote_v, &RemoteChoice::parse(config), &no_alias)
            .map(|remote| (remote.name, remote.github.slug()))
    }

    fn pair(name: &str, slug: &str) -> Option<(String, String)> {
        Some((name.to_string(), slug.to_string()))
    }

    fn target(config: &str, named: Option<&str>) -> Result<(String, bool), String> {
        write_target(FORK, &RemoteChoice::parse(config), named, &no_alias)
            .map(|(repo, is_default)| (repo.slug(), is_default))
    }

    #[test]
    fn a_write_apart_from_origin_must_name_its_repository() {
        let upstream = "remote.upstream.gh-resolved\nbase\0";
        // `origin` is the default: nothing needs naming, and naming still works.
        assert_eq!(target("", None), Ok(("me/app".into(), true)));
        // With `origin` the default, no other repository is the agent's.
        assert_eq!(
            target("", Some("acme/app")).unwrap_err(),
            "Nothing was sent: an agent may write only to this checkout's default GitHub repository, me/app. A person can write to acme/app with gh."
        );
        assert_eq!(
            target(upstream, None).unwrap_err(),
            "Nothing was sent: this checkout's default GitHub repository is acme/app, but its `origin` is me/app. Name the one to write to as `repository`."
        );
        assert_eq!(
            target(upstream, Some("ACME/app")),
            Ok(("acme/app".into(), true))
        );
        assert_eq!(
            target(upstream, Some("me/app")),
            Ok(("me/app".into(), false))
        );
        assert_eq!(
            target(upstream, Some("other/app")).unwrap_err(),
            "Nothing was sent: an agent may write only to this checkout's default GitHub repository, acme/app, or the one `origin` points at, me/app. A person can write to other/app with gh."
        );
        // A third remote is configured, and still not the agent's to write to.
        let three = format!("{FORK}friend\thttps://github.com/friend/app.git (fetch)\n");
        let refused = write_target(
            &three,
            &RemoteChoice::parse(upstream),
            Some("friend/app"),
            &no_alias,
        )
        .unwrap_err();
        assert!(refused.contains("an agent may write only to"), "{refused}");
    }

    #[test]
    fn a_checkout_without_an_origin_names_the_target_only_between_repositories() {
        let one = "work\thttps://github.com/me/app.git (fetch)\n";
        assert!(write_target(one, &RemoteChoice::default(), None, &no_alias).is_ok());
        let two = "work\thttps://github.com/me/app.git (fetch)\n\
                   other\thttps://github.com/acme/app.git (fetch)\n";
        let refused = write_target(two, &RemoteChoice::default(), None, &no_alias).unwrap_err();
        assert!(refused.contains("it has no `origin`"), "{refused}");
        let elsewhere = "origin\thttps://gitlab.com/me/app.git (fetch)\n\
                         upstream\thttps://github.com/acme/app.git (fetch)\n";
        let refused =
            write_target(elsewhere, &RemoteChoice::default(), None, &no_alias).unwrap_err();
        assert!(refused.contains("not a GitHub repository"), "{refused}");
    }

    #[test]
    fn origin_stays_the_default_until_a_remote_is_chosen() {
        assert_eq!(picked(FORK, ""), pair("origin", "me/app"));
        assert_eq!(
            picked(FORK, "remote.upstream.gh-resolved\nbase\0"),
            pair("upstream", "acme/app")
        );
        assert_eq!(
            picked(FORK, "remote.origin.gh-resolved\nbase\0"),
            pair("origin", "me/app")
        );
    }

    #[test]
    fn a_choice_named_by_repository_needs_a_remote_that_points_at_it() {
        assert_eq!(
            picked(FORK, "remote.origin.gh-resolved\nAcme/App\0"),
            pair("upstream", "acme/app")
        );
        assert_eq!(
            picked(FORK, "remote.origin.gh-resolved\nother/app\0"),
            pair("origin", "me/app")
        );
    }

    /// A chosen remote is held to the same host rule as any other, and a push
    /// URL can no more be chosen than it can be the default.
    #[test]
    fn a_choice_cannot_select_an_untrusted_or_push_only_url() {
        let lookalike = "origin\thttps://github.com/me/app.git (fetch)\n\
                         evil\thttps://github.com.evil.example/acme/app.git (fetch)\n\
                         evil\thttps://github.com/acme/app.git (push)\n";
        assert_eq!(
            picked(lookalike, "remote.evil.gh-resolved\nbase\0"),
            pair("origin", "me/app")
        );
        assert_eq!(
            picked(FORK, "remote.gone.gh-resolved\nbase\0"),
            pair("origin", "me/app")
        );
    }

    #[test]
    fn a_dotted_remote_name_is_read_whole() {
        assert_eq!(
            RemoteChoice::parse("remote.my.fork.gh-resolved\nbase\0remote.x.url\nu\0broken\0"),
            RemoteChoice(vec![("my.fork".to_string(), "base".to_string())])
        );
    }

    #[test]
    fn one_remote_is_no_choice() {
        assert!(!has_a_choice(""));
        assert!(!has_a_choice(
            "origin\thttps://github.com/me/app.git (fetch)\n\
             origin\thttps://github.com/me/app.git (push)\n"
        ));
        assert!(has_a_choice(FORK));
    }

    #[test]
    fn the_options_mark_the_remote_in_use() {
        let choice = RemoteChoice::parse("remote.upstream.gh-resolved\nbase\0");
        let options = options(FORK, &choice, &no_alias);
        let seen: Vec<(&str, &str, bool)> = options
            .iter()
            .map(|option| (option.name.as_str(), option.owner.as_str(), option.selected))
            .collect();
        assert_eq!(seen, [("origin", "me", false), ("upstream", "acme", true)]);
    }

    #[test]
    fn two_remotes_of_one_repository_offer_nothing() {
        let same = "origin\thttps://github.com/me/app.git (fetch)\n\
                    ssh\tgit@github.com:Me/App.git (fetch)\n";
        assert!(options(same, &RemoteChoice::default(), &no_alias).is_empty());
        assert!(options("", &RemoteChoice::default(), &no_alias).is_empty());
    }

    #[test]
    fn a_branch_on_the_fork_is_named_with_its_owner() {
        let base = by_slug(FORK, "acme/app", &no_alias).expect("the parent is a remote");
        let head = |push_remote: &str, base: &GitHubRepoRef| {
            pull_request_head(FORK, base, "feat/x", push_remote, &no_alias).unwrap()
        };
        assert_eq!(head("", &base), "me:feat/x");
        assert_eq!(head("origin", &base), "me:feat/x");
        assert_eq!(head("upstream", &base), "feat/x");
        assert_eq!(head("gone", &base), "feat/x");
        let fork = by_name(FORK, "origin", &no_alias).expect("the fork is a remote");
        assert_eq!(head("origin", &fork), "feat/x");
    }

    #[test]
    fn a_branch_pushed_where_github_cannot_name_it_is_refused() {
        let remotes = "origin\thttps://gitlab.com/me/app.git (fetch)\n\
                       origin\thttps://gitlab.com/me/app.git (push)\n\
                       other\thttps://github.com/acme/app-private.git (fetch)\n\
                       other\thttps://github.com/acme/app-private.git (push)\n\
                       corp\thttps://acme.ghe.com/me/app.git (fetch)\n\
                       corp\thttps://acme.ghe.com/me/app.git (push)\n\
                       both\thttps://github.com/me/app.git (fetch)\n\
                       both\thttps://gitlab.com/me/app.git (push)\n\
                       both\thttps://github.com/me/app.git (push)\n";
        let base = by_slug(FORK, "acme/app", &no_alias).expect("the parent is a remote");
        let head = |remote: &str| published_head(remotes, &base, "feat/x", remote, &no_alias);
        for (remote, why) in [
            ("origin", "does not push to a repository on github.com"),
            ("corp", "does not push to a repository on github.com"),
            ("other", "pushes to acme/app-private, another repository"),
        ] {
            let refused = head(remote).unwrap_err();
            assert!(refused.contains(why), "{refused}");
            assert!(refused.contains(&format!("`{remote}`")), "{refused}");
        }
        assert_eq!(head("both").as_deref(), Ok("me:feat/x"));

        // A fork and the repository itself are named as before.
        let usual = |remote: &str| published_head(FORK, &base, "feat/x", remote, &no_alias);
        assert_eq!(usual("origin").as_deref(), Ok("me:feat/x"));
        assert_eq!(usual("upstream").as_deref(), Ok("feat/x"));
    }

    #[test]
    fn a_base_on_a_remote_of_another_repository_is_refused() {
        let parent = by_slug(FORK, "acme/app", &no_alias).expect("the parent is a remote");
        let base =
            |remotes: &str, remote| pushed_base(remotes, &parent, "feat/a", remote, &no_alias);
        assert_eq!(base(FORK, "upstream"), Ok(()));
        let refused = base(FORK, "origin").unwrap_err();
        for told in ["`feat/a`", "`origin`", "pushes to me/app", "in acme/app"] {
            assert!(refused.contains(told), "{refused}");
        }
        // What the remote pushes to counts, in whatever form it is written.
        let apart = "origin\thttps://github.com/me/app.git (fetch)\n\
                     origin\tgit@github.com:Acme/App.git (push)\n\
                     back\thttps://github.com/acme/app.git (fetch)\n\
                     back\thttps://gitlab.com/me/app.git (push)\n";
        assert_eq!(base(apart, "origin"), Ok(()));
        let refused = base(apart, "back").unwrap_err();
        assert!(refused.contains("the remote `back`, and"), "{refused}");
        assert_eq!(
            remotes_at(FORK, &parent, &no_alias),
            [("origin", false), ("upstream", true)]
        );
        assert_eq!(
            remotes_at(apart, &parent, &no_alias),
            [("origin", true), ("back", true)]
        );
    }

    /// `git switch -c topic upstream/main`, then `git push origin topic`: the
    /// parent is the branch's configured remote, and the branch is on the fork.
    #[test]
    fn a_branch_started_from_the_parent_is_found_on_the_fork() {
        let dir = crate::test_support::git_repo();
        let root = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(root, args);
        git(&["remote", "add", "origin", "https://github.com/me/app.git"]);
        git(&[
            "remote",
            "add",
            "upstream",
            "https://github.com/acme/app.git",
        ]);
        git(&["commit", "--allow-empty", "-m", "base"]);
        git(&["branch", "topic"]);
        git(&["config", "branch.topic.remote", "upstream"]);
        git(&["config", "branch.topic.merge", "refs/heads/main"]);
        let path = root.to_str().unwrap();
        let base = by_slug(FORK, "acme/app", &no_alias).expect("the parent is a remote");
        let head = || crate::github::pull_request_head(path, &base, "topic").unwrap();
        assert_eq!(head(), "topic");
        git(&["update-ref", "refs/remotes/origin/topic", "HEAD"]);
        assert_eq!(head(), "me:topic");
        git(&["update-ref", "refs/remotes/upstream/topic", "HEAD"]);
        assert_eq!(head(), "topic");
    }

    /// End to end through git: the setting `gh repo set-default` writes is what
    /// every discovery reads.
    #[test]
    fn every_discovery_follows_the_recorded_remote() {
        let dir = crate::test_support::git_repo();
        let root = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(root, args);
        git(&["remote", "add", "origin", "https://github.com/me/app.git"]);
        git(&[
            "remote",
            "add",
            "upstream",
            "https://github.com/acme/app.git",
        ]);
        let path = root.to_str().unwrap();
        let slug = || {
            crate::github::discover_github_remote(path)
                .unwrap()
                .map(|remote| remote.slug())
        };
        assert_eq!(slug().as_deref(), Some("me/app"));
        git(&["config", "remote.upstream.gh-resolved", "base"]);
        assert_eq!(slug().as_deref(), Some("acme/app"));
        let forge = crate::github::forge::discover_named_forge_remote(path)
            .unwrap()
            .expect("a forge remote");
        assert_eq!(forge.remote_name, "upstream");
        assert_eq!(
            (forge.repo.owner, forge.repo.name),
            ("acme".into(), "app".into())
        );
    }
}
