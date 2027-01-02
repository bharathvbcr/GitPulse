// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Remotes, fetching and when to fetch by itself. Ports of `remotes.ts`,
//! `pullOptions.ts` and the settings of `autoFetch.ts` in `src/lib/repos`.

use std::collections::BTreeMap;

use super::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use waylode_gpui_views::kit::format::{grouped, plural};

use crate::wire::{PruneTagsPreview, RemoteChange, RemoteInfo};

pub const MAX_DEEPEN: u32 = 1_000_000;
/// What a pull ends with when Git could not put the changes back.
pub const AUTOSTASH_KEPT: &str = "Pulled, but your uncommitted changes conflict with what came in. They are kept in the Stash list.";
const NAMED_TAGS: usize = 10;

/// An empty field is no limit.
pub fn parse_deepen(text: &str) -> Result<Option<u32>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let digits = text.bytes().all(|byte| byte.is_ascii_digit());
    match text.parse::<u32>() {
        Ok(count @ 1..=MAX_DEEPEN) if digits => Ok(Some(count)),
        _ => Err(format!("1–{}", grouped(u64::from(MAX_DEEPEN)))),
    }
}

/// An answer that does not add up is not one of "nothing to delete".
pub fn check_prune_tags(preview: PruneTagsPreview) -> Result<PruneTagsPreview, String> {
    let named = preview.tags.len();
    if preview.token.is_empty() || named > preview.total || (preview.total > 0 && named == 0) {
        return Err("The list of tags to delete was not readable.".into());
    }
    Ok(preview)
}

pub fn prune_tags_consequence(preview: &PruneTagsPreview) -> String {
    let named = preview.tags.len().min(NAMED_TAGS);
    let mut names = preview.tags[..named].join(", ");
    if preview.total > named {
        names.push_str(&format!(
            " and {} more",
            grouped((preview.total - named) as u64)
        ));
    }
    let word = if preview.total == 1 { "tag" } else { "tags" };
    format!(
        "Deletes {} local {word} that '{}' does not have: {names}. A tag that was never pushed exists only here and cannot be brought back.",
        grouped(preview.total as u64),
        preview.remote
    )
}

pub fn has_split_urls(remote: &RemoteInfo) -> bool {
    remote
        .push_url
        .as_ref()
        .is_some_and(|push| !push.is_empty() && Some(push) != remote.fetch_url.as_ref())
}

/// The host of an address, `None` for a folder on this machine.
pub fn host(url: Option<&str>) -> Option<&str> {
    let url = url?;
    let (rest, after) = match url.split_once("://") {
        Some((scheme, rest))
            if scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) =>
        {
            (rest.split('/').next()?, None)
        }
        _ => {
            let (host, path) = url.split_once(':')?;
            if host.contains('/') || path.starts_with('/') {
                return None;
            }
            (host, Some(path))
        }
    };
    let named = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    let host = match after {
        Some(_) => named,
        None => named.split(':').next()?,
    };
    (!host.is_empty()).then_some(host)
}

pub fn name_problem(name: &str) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Some("Enter a name for the remote.");
    }
    if name.starts_with('-') {
        return Some("A remote name cannot start with '-'.");
    }
    if name.contains("..") {
        return Some("A remote name cannot contain '..'.");
    }
    if name.contains(|c: char| c.is_whitespace() || "~^:?*[\\\0".contains(c)) {
        return Some("A remote name cannot contain spaces or ~^:?*[\\.");
    }
    if name.starts_with('.') || name.ends_with(['.', '/']) {
        return Some("A remote name cannot start or end with '.' or end with '/'.");
    }
    name.ends_with(".lock")
        .then_some("A remote name cannot end with '.lock'.")
}

pub fn url_problem(url: &str) -> Option<&'static str> {
    let url = url.trim();
    if url.is_empty() {
        return Some("Enter a URL for the remote.");
    }
    if url.starts_with('-') {
        return Some("A remote URL cannot start with '-'.");
    }
    if url.chars().any(|c| c.is_ascii_control()) {
        return Some("A remote URL cannot contain control characters.");
    }
    // `ext::` and the like run a program.
    let helper = url.split_once("::").is_some_and(|(scheme, _)| {
        scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    });
    helper
        .then_some("That transport is not supported. Use http(s), ssh, git, file, or a local path.")
}

impl RemoteChange {
    pub fn name(&self) -> &str {
        match self {
            Self::Add { name, .. }
            | Self::Remove { name }
            | Self::Rename { name, .. }
            | Self::SetUrl { name, .. }
            | Self::Prune { name }
            | Self::ClearPushUrl { name } => name,
        }
    }

    /// Whether it is pressed twice: once to see what it does, once to do it.
    pub fn is_destructive(&self) -> bool {
        !matches!(self, Self::Add { .. } | Self::Rename { .. })
    }

    pub fn consequence(&self) -> String {
        match self {
            Self::Add { name, .. } => format!("Adds '{name}'. Nothing is fetched until you fetch it."),
            Self::Remove { name } => format!("Removes '{name}' and every remote-tracking branch under it. Your local branches and commits are untouched."),
            Self::Rename { name, new_name } => format!("Renames '{name}' to '{new_name}' and moves its remote-tracking branches with it."),
            Self::SetUrl { name, push: true, .. } => format!("Every future push to '{name}' will go to this URL instead."),
            Self::SetUrl { name, .. } => format!("Every future fetch from '{name}' will come from this URL instead. Pushes follow it too unless a separate push URL is set."),
            Self::Prune { name } => format!("Deletes remote-tracking branches under '{name}' whose upstream branch no longer exists. Local branches are untouched."),
            Self::ClearPushUrl { name } => format!("Removes the separate push URL for '{name}'. Every future push will follow the fetch URL instead."),
        }
    }
}

pub fn describe(remotes: &[RemoteInfo]) -> String {
    match remotes {
        [] => "No remotes configured — this repository exists only on this machine.".into(),
        [only] => match host(only.fetch_url.as_deref()) {
            Some(host) => format!("1 remote — {} at {host}", only.name),
            None => format!("1 remote — {}", only.name),
        },
        many => format!("{} configured", plural(many.len(), "remote", "remotes")),
    }
}

pub const AUTO_FETCH_KEY: &str = "gitpulse.autoFetch.v1";
pub const AUTO_FETCH_MINUTES: [u32; 7] = [5, 10, 15, 30, 60, 120, 240];
const DEFAULT_MINUTES: u32 = 10;
const MAX_AUTO_FETCH: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoFetch {
    pub enabled: bool,
    pub minutes: u32,
}

impl Default for AutoFetch {
    fn default() -> Self {
        Self {
            enabled: false,
            minutes: DEFAULT_MINUTES,
        }
    }
}

fn auto_fetch_all(prefs: &Store) -> BTreeMap<String, AutoFetch> {
    let Some(Value::Object(saved)) = prefs.read(AUTO_FETCH_KEY) else {
        return BTreeMap::new();
    };
    saved
        .into_iter()
        .filter(|(path, setting)| !path.is_empty() && setting["enabled"] == true)
        .take(MAX_AUTO_FETCH)
        .map(|(path, setting)| {
            let minutes = setting["minutes"]
                .as_f64()
                .map_or(f64::from(DEFAULT_MINUTES), f64::round)
                .clamp(5., 240.);
            (
                path,
                AutoFetch {
                    enabled: true,
                    minutes: minutes as u32,
                },
            )
        })
        .collect()
}

pub fn auto_fetch(prefs: &Store, repo: &str) -> AutoFetch {
    auto_fetch_all(prefs).get(repo).copied().unwrap_or_default()
}

/// Only repositories where it is on are kept.
pub fn set_auto_fetch(prefs: &Store, repo: &str, setting: AutoFetch) -> Result<(), String> {
    let mut all = auto_fetch_all(prefs);
    all.remove(repo);
    if setting.enabled {
        if all.len() >= MAX_AUTO_FETCH {
            return Err(format!(
                "Auto-fetch can be enabled for at most {MAX_AUTO_FETCH} repositories."
            ));
        }
        all.insert(
            repo.to_string(),
            AutoFetch {
                enabled: true,
                minutes: setting.minutes.clamp(5, 240),
            },
        );
    }
    prefs.set(AUTO_FETCH_KEY, &all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use waylode_gpui_views::kit::MemoryPrefs;

    fn remote() -> RemoteInfo {
        RemoteInfo {
            name: "origin".into(),
            fetch_url: Some("https://github.com/owner/repo.git".into()),
            tracking_branches: 3,
            is_default: true,
            ..Default::default()
        }
    }

    #[test]
    fn a_push_url_is_split_only_when_it_differs() {
        let with = |push: &str| RemoteInfo {
            push_url: Some(push.into()),
            ..remote()
        };
        assert!(!has_split_urls(&remote()));
        assert!(has_split_urls(&with("ssh://git@github.com/me/fork.git")));
        assert!(!has_split_urls(&with("https://github.com/owner/repo.git")));
    }

    #[test]
    fn a_host_is_read_from_every_kind_of_address() {
        for (url, expected) in [
            ("https://github.com/o/r.git", Some("github.com")),
            ("https://alice:tok@gitlab.com/o/r.git", Some("gitlab.com")),
            (
                "https://git.example.com:8443/o/r.git",
                Some("git.example.com"),
            ),
            (
                "ssh://git@ssh.dev.azure.com/v3/o/p/r",
                Some("ssh.dev.azure.com"),
            ),
            ("git@github.com:o/r.git", Some("github.com")),
            ("/Volumes/Disk/repo.git", None),
            ("../sibling", None),
            ("file:///srv/repo.git", None),
        ] {
            assert_eq!(host(Some(url)), expected, "{url}");
        }
        assert_eq!(host(None), None);
    }

    #[test]
    fn names_that_git_would_misread_are_refused() {
        for name in [
            "", "  ", "-x", "a..b", "a b", "ends/", ".hidden", "x.lock", "a~1", "a^",
        ] {
            assert!(name_problem(name).is_some(), "{name:?}");
        }
        for name in ["origin", "upstream", "my.fork", "team-a"] {
            assert_eq!(name_problem(name), None);
        }
    }

    #[test]
    fn addresses_that_run_a_program_or_read_as_a_flag_are_refused() {
        for url in [
            "ext::sh -c 'id'",
            "transport::whatever",
            "--upload-pack=touch /tmp/pwn",
            "   ",
            "https://example.test/\0evil",
            "https://example.test/a\u{1b}b",
            "https://example.test/a\u{7f}b",
        ] {
            assert!(url_problem(url).is_some(), "{url:?}");
        }
        for url in [
            "https://github.com/o/r.git",
            "ssh://git@github.com/o/r.git",
            "git://github.com/o/r.git",
            "file:///srv/repo.git",
            "git@github.com:o/r.git",
            "/Volumes/My Disk/repo.git",
            "../sibling-repo",
            "https://[::1]/r.git",
        ] {
            assert_eq!(url_problem(url), None, "{url}");
        }
    }

    #[test]
    fn a_change_that_loses_something_is_pressed_twice() {
        let name = || "origin".to_string();
        let url = |push| RemoteChange::SetUrl {
            name: name(),
            url: "u".into(),
            push,
            drop_credentials: false,
        };
        let add = RemoteChange::Add {
            name: name(),
            url: "u".into(),
        };
        let rename = RemoteChange::Rename {
            name: name(),
            new_name: "up".into(),
        };
        for change in [&add, &rename] {
            assert!(!change.is_destructive());
        }
        for change in [
            url(true),
            url(false),
            RemoteChange::Remove { name: name() },
            RemoteChange::Prune { name: name() },
            RemoteChange::ClearPushUrl { name: name() },
        ] {
            assert!(change.is_destructive());
            assert!(change.consequence().contains("'origin'"));
        }
        assert_ne!(url(true).consequence(), url(false).consequence());
        assert!(RemoteChange::Remove { name: name() }
            .consequence()
            .contains("local branches and commits are untouched"));
    }

    #[test]
    fn the_heading_names_a_single_remote() {
        assert!(describe(&[]).contains("only on this machine"));
        assert_eq!(describe(&[remote()]), "1 remote — origin at github.com");
        let local = RemoteInfo {
            fetch_url: Some("../sibling".into()),
            ..remote()
        };
        assert_eq!(describe(&[local]), "1 remote — origin");
        assert_eq!(describe(&[remote(), remote()]), "2 remotes configured");
    }

    fn preview(tags: usize, total: usize) -> PruneTagsPreview {
        PruneTagsPreview {
            remote: "origin".into(),
            tags: (0..tags).map(|n| format!("t{n}")).collect(),
            total,
            token: "token".into(),
        }
    }

    #[test]
    fn pruned_tags_are_named_and_the_rest_counted() {
        let one = prune_tags_consequence(&preview(1, 1));
        assert!(one.contains("Deletes 1 local tag that 'origin' does not have: t0."));
        let many = prune_tags_consequence(&preview(200, 230));
        assert!(many.contains("Deletes 230 local tags"));
        assert!(many.contains("t9 and 220 more") && !many.contains("t10,"));
    }

    #[test]
    fn a_broken_list_of_tags_is_not_an_empty_one() {
        assert!(check_prune_tags(preview(1, 1)).is_ok());
        assert!(check_prune_tags(preview(0, 0)).is_ok());
        for bad in [
            PruneTagsPreview {
                token: String::new(),
                ..preview(1, 1)
            },
            preview(1, 0),
            preview(0, 1),
        ] {
            assert!(check_prune_tags(bad).unwrap_err().contains("not readable"));
        }
    }

    #[test]
    fn deepen_takes_whole_numbers_in_range() {
        assert_eq!(parse_deepen(" "), Ok(None));
        assert_eq!(parse_deepen("50"), Ok(Some(50)));
        for bad in ["0", "-1", "+5", "1.5", "1000001", "x"] {
            assert!(parse_deepen(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn auto_fetch_is_kept_for_the_repositories_that_have_it() {
        let prefs = MemoryPrefs::shared();
        assert!(!auto_fetch(&*prefs, "/a").enabled);
        set_auto_fetch(
            &*prefs,
            "/a",
            AutoFetch {
                enabled: true,
                minutes: 1,
            },
        )
        .unwrap();
        assert_eq!(
            auto_fetch(&*prefs, "/a"),
            AutoFetch {
                enabled: true,
                minutes: 5
            }
        );
        set_auto_fetch(
            &*prefs,
            "/a",
            AutoFetch {
                enabled: false,
                minutes: 30,
            },
        )
        .unwrap();
        assert_eq!(prefs.read(AUTO_FETCH_KEY), Some(json!({})));
        prefs
            .write(
                AUTO_FETCH_KEY,
                Some(json!({"/b": {"enabled": true, "minutes": "x"}, "/c": 3})),
            )
            .unwrap();
        assert_eq!(auto_fetch(&*prefs, "/b").minutes, 10);
        assert!(!auto_fetch(&*prefs, "/c").enabled);
    }
}
