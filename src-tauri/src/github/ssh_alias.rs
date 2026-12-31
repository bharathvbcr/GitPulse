// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What host an SSH remote really reaches.
//!
//! A person with two GitHub accounts names each one in `~/.ssh/config`
//! (`Host github-work` with `HostName github.com`) and clones
//! `git@github-work:owner/repo.git`. Git follows the alias; the remote parsers
//! see only the alias and would say there is no GitHub remote. This asks
//! `ssh -G`, which prints the resolved configuration and connects to nothing.
//!
//! The answer comes from the person's own ssh configuration, never from the
//! repository: the repository only chooses which name is looked up, and that
//! name must pass the runner's strict alias rule first.

use crate::runner::ssh::{self, SshEnv};
use crate::runner::transport;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// Remotes are read by the panel's live poll, so a stuck `Match exec` in the
/// person's config may not hold one for longer than this.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long an answer is kept. The main config file's modification time ends it
/// sooner; this bound is for the files it includes.
const ANSWER_TTL: Duration = Duration::from_secs(300);
/// How long a name `ssh` could not answer for is left alone, so a machine
/// without a working `ssh` does not pay for one on every read.
const FAILURE_TTL: Duration = Duration::from_secs(10);
const MAX_ENTRIES: usize = 256;

/// Whether git reaches `url` through ssh: `ssh://…`, or the scp form, which has
/// no scheme.
pub(crate) fn is_ssh_remote_url(url: &str) -> bool {
    let trimmed = url.trim();
    !trimmed.contains("://")
        || trimmed
            .get(..6)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("ssh://"))
}

/// The hosted services' own names. An alias is never looked up for these.
pub(crate) fn is_hosted_forge(host: &str) -> bool {
    ["github.com", "gitlab.com", "bitbucket.org"]
        .iter()
        .any(|known| host.eq_ignore_ascii_case(known))
}

/// The web/API host behind a resolved ssh host: the services' ssh-over-443
/// endpoints serve the same repositories but answer no API call.
pub(crate) fn canonical_ssh_host(host: &str) -> String {
    let lower = host.trim().to_ascii_lowercase();
    match lower.as_str() {
        "ssh.github.com" => "github.com".to_string(),
        "altssh.gitlab.com" => "gitlab.com".to_string(),
        "altssh.bitbucket.org" => "bitbucket.org".to_string(),
        _ => lower,
    }
}

/// The host `alias` names in the person's ssh configuration, or `None` when it
/// names itself, is not a plain alias, or `ssh` could not say.
pub(crate) fn resolve_ssh_host(alias: &str) -> Option<String> {
    static CACHE: OnceLock<AliasCache> = OnceLock::new();
    if transport::validate_host_alias(alias).is_err() {
        return None;
    }
    CACHE
        .get_or_init(AliasCache::default)
        .get_or_resolve(alias, config_modified(), Instant::now(), || {
            let env = SshEnv {
                ssh: transport::default_ssh_path(),
                config_file: None,
                known_hosts_file: None,
                control_dir: None,
            };
            ask_ssh(&env, alias)
        })
        .filter(|host| !host.eq_ignore_ascii_case(alias))
}

fn config_modified() -> Option<SystemTime> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    std::fs::metadata(std::path::Path::new(&home).join(".ssh").join("config"))
        .and_then(|meta| meta.modified())
        .ok()
}

/// One bounded `ssh -G`. `None` when it could not run, failed, or named a host
/// that is not a plain DNS name.
fn ask_ssh(env: &SshEnv, alias: &str) -> Option<String> {
    let argv = ssh::config_argv(env, alias).ok()?;
    let answer = ssh::run(env, &argv, None, RESOLVE_TIMEOUT, ssh::MAX_OUTPUT).ok()?;
    if answer.status != 0 {
        return None;
    }
    let host = ssh::config_values(&answer.stdout).remove("hostname")?;
    super::forge::is_valid_forge_host(&host).then(|| canonical_ssh_host(&host))
}

struct Entry {
    host: Option<String>,
    config: Option<SystemTime>,
    at: Instant,
}

#[derive(Default)]
struct AliasCache {
    entries: Mutex<HashMap<String, Entry>>,
}

impl AliasCache {
    /// The kept answer while it is fresh, else what `ask` says. The lock is not
    /// held while `ask` runs, so one slow name does not hold up the others.
    ///
    /// When `ask` has no answer and the config has not changed, the last answer
    /// stands: on a busy machine a slow `ssh` must not turn `origin` into an
    /// unknown host, because the next GitHub remote would then be used instead.
    fn get_or_resolve(
        &self,
        alias: &str,
        config: Option<SystemTime>,
        now: Instant,
        ask: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        {
            let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = entries.get(alias) {
                let ttl = if entry.host.is_some() {
                    ANSWER_TTL
                } else {
                    FAILURE_TTL
                };
                if entry.config == config && now.saturating_duration_since(entry.at) < ttl {
                    return entry.host.clone();
                }
            }
        }
        let asked = ask();
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let host = asked.or_else(|| {
            entries
                .get(alias)
                .filter(|entry| entry.config == config)
                .and_then(|entry| entry.host.clone())
        });
        if entries.len() >= MAX_ENTRIES {
            entries.clear();
        }
        entries.insert(
            alias.to_string(),
            Entry {
                host: host.clone(),
                config,
                at: now,
            },
        );
        host
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ssh_urls_are_looked_up() {
        for url in [
            "git@github-work:o/r.git",
            "ssh://git@github-work/o/r",
            "SSH://git@github-work/o/r",
        ] {
            assert!(is_ssh_remote_url(url), "{url}");
        }
        for url in ["https://github-work/o/r", "git://github-work/o/r", "é://x"] {
            assert!(!is_ssh_remote_url(url), "{url}");
        }
    }

    #[test]
    fn a_name_that_is_not_a_plain_alias_is_never_handed_to_ssh() {
        for alias in ["", "-oProxyCommand=x", "a b", "a;b", "a..b", "a%h", "a@b"] {
            assert_eq!(resolve_ssh_host(alias), None, "{alias}");
        }
    }

    #[test]
    fn an_answer_is_kept_until_the_config_changes_or_it_expires() {
        let cache = AliasCache::default();
        let start = Instant::now();
        let github = || Some("github.com".to_string());
        assert_eq!(cache.get_or_resolve("work", None, start, github), github());
        let kept = cache.get_or_resolve("work", None, start, || panic!("asked twice"));
        assert_eq!(kept, github());

        let edited = Some(SystemTime::UNIX_EPOCH);
        let moved = || Some("gitlab.com".to_string());
        assert_eq!(cache.get_or_resolve("work", edited, start, moved), moved());
        let later = start + ANSWER_TTL;
        assert_eq!(
            cache.get_or_resolve("work", edited, later, github),
            github()
        );
    }

    #[test]
    fn a_failure_is_kept_only_briefly() {
        let cache = AliasCache::default();
        let start = Instant::now();
        assert_eq!(cache.get_or_resolve("work", None, start, || None), None);
        let soon = cache.get_or_resolve("work", None, start, || panic!("asked twice"));
        assert_eq!(soon, None);
        let host = || Some("github.com".to_string());
        let later = start + FAILURE_TTL;
        assert_eq!(cache.get_or_resolve("work", None, later, host), host());
    }

    #[test]
    fn a_failure_after_an_answer_keeps_it_until_the_config_changes() {
        let cache = AliasCache::default();
        let start = Instant::now();
        let host = || Some("github.com".to_string());
        assert_eq!(cache.get_or_resolve("work", None, start, host), host());
        let later = start + ANSWER_TTL;
        assert_eq!(cache.get_or_resolve("work", None, later, || None), host());
        let edited = Some(SystemTime::UNIX_EPOCH);
        assert_eq!(cache.get_or_resolve("work", edited, later, || None), None);
    }

    /// A stand-in `ssh` that answers `-G` for the last argument only.
    #[cfg(unix)]
    #[test]
    fn ssh_g_is_read_for_the_resolved_hostname() {
        let dir = tempfile::TempDir::new().unwrap();
        let program = dir.path().join("ssh");
        crate::test_support::write_git_script(
            &program,
            "#!/bin/sh\n\
             case \"$*\" in *' -G -- '*) ;; *) exit 9 ;; esac\n\
             for last; do :; done\n\
             case \"$last\" in\n\
             work) printf 'user git\\nhostname GitHub.com\\nport 22\\n' ;;\n\
             tunnel) printf 'hostname ssh.github.com\\nport 443\\n' ;;\n\
             odd) printf 'hostname fe80::1\\n' ;;\n\
             *) exit 255 ;;\n\
             esac\n",
            true,
        );
        let env = SshEnv {
            ssh: program,
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        };
        assert_eq!(ask_ssh(&env, "work").as_deref(), Some("github.com"));
        assert_eq!(ask_ssh(&env, "tunnel").as_deref(), Some("github.com"));
        assert_eq!(ask_ssh(&env, "odd"), None);
        assert_eq!(ask_ssh(&env, "unknown"), None);
    }
}
