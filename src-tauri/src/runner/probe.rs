// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reading what `probe.v1.sh` printed.
//!
//! The probe is one fixed script on stdin to `sh -s`. Its output is bounded
//! (64 KiB), framed by two marker lines and parsed as `key=value`; text outside
//! the markers and keys this build does not know are ignored. Output that is too
//! large, unframed or framed twice is refused, never guessed at.
//!
//! The honesty rule: a check is `pass` only when the probe reported what it
//! needs and it met the bar. A key the probe did not print makes its check
//! `not_run`, a required `not_run` check makes the runner not ready, and the
//! sign-in check is `not_run` always: nothing here can see whether the person
//! has signed in to an agent CLI on the runner.

use super::error::{Code, RunnerRefusal};
use super::registry::Tools;
use super::ssh::{is_remote_text, MAX_OUTPUT};
use super::types::{CheckStatus, ProbeCheck, RunnerProbe};
use super::wire::{
    PROBE_CLAUDE_AUTH_EXIT, PROBE_CLAUDE_PLUGINS, PROBE_CLAUDE_PLUGIN_EXIT,
    PROBE_LOGIN_PATH_HELPERS, PROBE_WAYLODE_HOOK_PATH, PROBE_WAYLODE_HOOK_VERSION,
    PROBE_WAYLODE_MCP_PATH, PROBE_WAYLODE_MCP_VERSION, PROBE_WAYLODE_PTYD_CONNECT,
    PROBE_WAYLODE_PTYD_PATH, PROBE_WAYLODE_PTYD_VERSION, RUNNER_DIR,
};
use std::collections::BTreeMap;

pub const SCRIPT: &str = include_str!("scripts/probe.v1.sh");
pub use super::wire::{PROBE_BEGIN as BEGIN, PROBE_END as END};

/// Git needs 2.30 for what the scripts use; tmux 3.0 for `new-session -A`.
const MIN_GIT: (u32, u32) = (2, 30);
const MIN_TMUX: (u32, u32) = (3, 0);

/// What the probe printed, by key.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Facts(BTreeMap<String, String>);

impl Facts {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        Self(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        )
    }
}

fn refused(why: &str) -> RunnerRefusal {
    RunnerRefusal::new(
        Code::RemoteFailed,
        format!("The runner's probe answer was refused: {why}."),
    )
}

/// Parses the probe's stdout into [`Facts`].
pub fn parse(stdout: &[u8]) -> Result<Facts, RunnerRefusal> {
    if stdout.len() > MAX_OUTPUT {
        return Err(refused("it is larger than 64 KiB"));
    }
    let text = String::from_utf8_lossy(stdout);
    let mut facts = BTreeMap::new();
    let mut inside = false;
    let mut began = 0;
    let mut ended = 0;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line == BEGIN {
            began += 1;
            inside = true;
            continue;
        }
        if line == END {
            if !inside {
                return Err(refused("its end marker came before its start marker"));
            }
            ended += 1;
            inside = false;
            continue;
        }
        if !inside {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let known_shape = !key.is_empty()
                && key.len() <= 40
                && key
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if known_shape && value.len() <= 4096 {
                // The first value of a key wins: a later line cannot override.
                facts
                    .entry(key.to_string())
                    .or_insert_with(|| value.to_string());
            }
        }
    }
    if began != 1 || ended != 1 || inside {
        return Err(refused(
            "it is not framed by exactly one start and one end marker",
        ));
    }
    Ok(Facts(facts))
}

/// The first `major.minor` in `text` (`git version 2.39.2`, `tmux 3.3a`,
/// `tmux next-3.4`).
fn version_of(text: &str) -> Option<(u32, u32)> {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_digit() {
            let rest = &text[at..];
            let major: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let after = &rest[major.len()..];
            if let Some(minor_text) = after.strip_prefix('.') {
                let minor: String = minor_text
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                if !minor.is_empty() {
                    return Some((major.parse().ok()?, minor.parse().ok()?));
                }
            }
            // A bare number (`tmux 3`): minor 0 is a real answer only for tmux's
            // own naming, so it is not taken here.
            at += major.len();
            continue;
        }
        at += 1;
    }
    None
}

fn check(id: &str, required: bool, status: CheckStatus, detail: impl Into<String>) -> ProbeCheck {
    ProbeCheck {
        id: id.into(),
        status,
        detail: detail.into(),
        required,
    }
}

fn not_reported(id: &str, required: bool, what: &str) -> ProbeCheck {
    check(
        id,
        required,
        CheckStatus::NotRun,
        format!("The probe did not report {what}, so this was not checked."),
    )
}

/// What a probe found: the result for the list, and the tool paths to record
/// when the runner is usable enough to have them.
pub struct Evaluated {
    pub probe: RunnerProbe,
    pub tools: Option<Tools>,
}

/// Turns facts into checks. `at` is the RFC 3339 time of the probe.
pub fn evaluate(facts: &Facts, at: String) -> Evaluated {
    let mut checks = vec![check(
        "connect",
        true,
        CheckStatus::Pass,
        "SSH connected, the host key matched known_hosts and authentication needed no prompt.",
    )];

    let os = facts
        .get("os")
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let arch = facts
        .get("arch")
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    checks.push(match (&os, &arch) {
        (Some(os), Some(arch)) => check("os", false, CheckStatus::Pass, format!("{os} {arch}")),
        _ => not_reported("os", false, "the system or architecture"),
    });

    // git: a version at the floor and both pack helpers.
    let git_check = match (facts.get("git_path"), facts.get("git_version")) {
        (None, _) => not_reported("git", true, "git"),
        (Some(""), _) => check(
            "git",
            true,
            CheckStatus::Fail,
            "git was not found on the runner's login PATH.",
        ),
        (Some(_), None) => not_reported("git", true, "git's version"),
        (Some(_), Some(version)) => match version_of(version) {
            None => check(
                "git",
                true,
                CheckStatus::NotRun,
                format!("git's version could not be read from '{}'.", clip(version)),
            ),
            Some(found) if found < MIN_GIT => check(
                "git",
                true,
                CheckStatus::Fail,
                format!(
                    "git {}.{} is older than {}.{}.",
                    found.0, found.1, MIN_GIT.0, MIN_GIT.1
                ),
            ),
            Some(_) => {
                let receive = facts.get("git_receive_pack").unwrap_or("");
                let upload = facts.get("git_upload_pack").unwrap_or("");
                if receive.is_empty() || upload.is_empty() {
                    check(
                        "git",
                        true,
                        CheckStatus::Fail,
                        "git-receive-pack or git-upload-pack was not found.",
                    )
                } else {
                    check("git", true, CheckStatus::Pass, clip(version))
                }
            }
        },
    };
    checks.push(git_check);

    // waylode-ptyd connect: when present and supporting `connect`, it serves as
    // the remote terminal transport so tmux becomes optional.
    let ptyd_path = facts.get(PROBE_WAYLODE_PTYD_PATH);
    let ptyd_connect = facts.get(PROBE_WAYLODE_PTYD_CONNECT);
    let has_ptyd_connect = ptyd_path.is_some_and(|p| !p.is_empty()) && ptyd_connect == Some("yes");
    checks.push(match (ptyd_path, ptyd_connect) {
        (None, _) => not_reported("waylode_ptyd", false, "waylode-ptyd"),
        (Some(""), _) => check(
            "waylode_ptyd",
            false,
            CheckStatus::NotRun,
            "waylode-ptyd was not found on the runner's login PATH; tmux is required.",
        ),
        (Some(_), Some("yes")) => {
            let detail = match facts
                .get(PROBE_WAYLODE_PTYD_VERSION)
                .filter(|v| !v.is_empty())
            {
                Some(version) => format!("waylode-ptyd ({}) supports `connect`.", clip(version)),
                None => "waylode-ptyd supports `connect`.".to_string(),
            };
            check("waylode_ptyd", false, CheckStatus::Pass, detail)
        }
        (Some(_), Some("no")) => check(
            "waylode_ptyd",
            false,
            CheckStatus::Fail,
            "waylode-ptyd was found but does not support `waylode-ptyd connect`.",
        ),
        (Some(_), _) => not_reported(
            "waylode_ptyd",
            false,
            "whether waylode-ptyd supports `connect`",
        ),
    });

    let tmux_required = !has_ptyd_connect;
    checks.push(match (facts.get("tmux_path"), facts.get("tmux_version")) {
        (None, _) => not_reported("tmux", tmux_required, "tmux"),
        (Some(""), _) => check(
            "tmux",
            tmux_required,
            if tmux_required {
                CheckStatus::Fail
            } else {
                CheckStatus::NotRun
            },
            if tmux_required {
                "tmux was not found on the runner's login PATH."
            } else {
                "tmux was not found, but waylode-ptyd connect is available."
            },
        ),
        (Some(_), None) => not_reported("tmux", tmux_required, "tmux's version"),
        (Some(_), Some(version)) => match version_of(version) {
            None => check(
                "tmux",
                tmux_required,
                CheckStatus::NotRun,
                format!("tmux's version could not be read from '{}'.", clip(version)),
            ),
            Some(found) if found < MIN_TMUX => check(
                "tmux",
                tmux_required,
                CheckStatus::Fail,
                format!(
                    "tmux {}.{} is older than {}.{}.",
                    found.0, found.1, MIN_TMUX.0, MIN_TMUX.1
                ),
            ),
            Some(_) => check("tmux", tmux_required, CheckStatus::Pass, clip(version)),
        },
    });

    // The options the launch sets on the runner's tmux. Not required: a tmux
    // that does not know one still starts the session.
    checks.push(match facts.get("tmux_version").and_then(version_of) {
        None => not_reported(
            "tmux_options",
            false,
            "a tmux version to check the options against",
        ),
        Some(found) => {
            let unknown = super::wire::tmux_options_unknown_to(found);
            if unknown.is_empty() {
                check(
                    "tmux_options",
                    false,
                    CheckStatus::Pass,
                    "This tmux knows every option Waylode sets on the runner's own server.",
                )
            } else {
                let notes: Vec<String> = unknown
                    .iter()
                    .map(|name| format!("could not set {name}"))
                    .collect();
                check(
                    "tmux_options",
                    false,
                    CheckStatus::Fail,
                    format!(
                        "tmux {}.{} is too old: {}. The session still starts, but the agent's \
                         keyboard or clipboard may differ from a local one.",
                        found.0,
                        found.1,
                        notes.join(", ")
                    ),
                )
            }
        }
    });

    // At least one agent CLI.
    let claude = facts.get("claude_path");
    let codex = facts.get("codex_path");
    checks.push(match (claude, codex) {
        (None, None) => not_reported("agent_cli", true, "the agent CLIs"),
        _ => {
            let found: Vec<String> = [
                ("claude", claude, "claude_version"),
                ("codex", codex, "codex_version"),
            ]
            .into_iter()
            .filter(|(_, path, _)| path.is_some_and(|p| !p.is_empty()))
            .map(
                |(name, _, version_key)| match facts.get(version_key).filter(|v| !v.is_empty()) {
                    Some(version) => format!("{name} ({})", clip(version)),
                    None => name.to_string(),
                },
            )
            .collect();
            if found.is_empty() {
                check(
                    "agent_cli",
                    true,
                    CheckStatus::Fail,
                    "Neither claude nor codex was found on the runner's login PATH.",
                )
            } else {
                check("agent_cli", true, CheckStatus::Pass, found.join(", "))
            }
        }
    });

    let free_bytes = facts
        .get("free_kib")
        .and_then(|v| v.parse::<u64>().ok())
        .map(|kib| kib.saturating_mul(1024));
    checks.push(match free_bytes {
        None => not_reported("disk", true, "free disk space"),
        Some(free) if free < crate::sysload::LOW_DISK_FLOOR => check(
            "disk",
            true,
            CheckStatus::Fail,
            format!(
                "{} GiB free under the home folder, below the {} GiB floor.",
                free >> 30,
                crate::sysload::LOW_DISK_FLOOR >> 30
            ),
        ),
        Some(free) => check(
            "disk",
            true,
            CheckStatus::Pass,
            format!("{} GiB free under the home folder.", free >> 30),
        ),
    });

    checks.push(match facts.get("runner_dir") {
        None => not_reported("runner_dir", true, &format!("~/{RUNNER_DIR}")),
        Some("ok") => check(
            "runner_dir",
            true,
            CheckStatus::Pass,
            format!("~/{RUNNER_DIR} exists, private and writable."),
        ),
        Some(_) => check(
            "runner_dir",
            true,
            CheckStatus::Fail,
            format!("~/{RUNNER_DIR} could not be made private and writable."),
        ),
    });

    // The PATH `start.sh` runs with is exactly the recorded login PATH, so it
    // must be a real one (at least one absolute folder) and, alone, must find
    // the helpers `start.sh` runs. A banner taken for a PATH, or a PATH that
    // lacks `cat`, fails here by name instead of at the first session.
    checks.push(match (facts.get("login_path"), facts.get(PROBE_LOGIN_PATH_HELPERS)) {
        (None, _) => not_reported("login_path", true, "the login PATH"),
        (_, None) => not_reported("login_path", true, "whether the login PATH finds cat, sleep and rm"),
        (Some(path), Some(helpers)) => {
            if !path.split(':').any(|part| part.starts_with('/')) {
                check(
                    "login_path",
                    true,
                    CheckStatus::Fail,
                    format!(
                        "The login shell's PATH has no absolute folder ('{}'). Its startup files \
                         probably print text; sessions would start with a broken PATH.",
                        clip(path)
                    ),
                )
            } else if helpers == "ok" {
                check(
                    "login_path",
                    true,
                    CheckStatus::Pass,
                    "The login PATH finds cat, sleep and rm.",
                )
            } else {
                let missing = helpers.strip_prefix("missing:").unwrap_or(helpers);
                check(
                    "login_path",
                    true,
                    CheckStatus::Fail,
                    format!(
                        "The login PATH alone does not find {}, which a session's start script runs.",
                        clip(missing)
                    ),
                )
            }
        }
    });

    checks.push(match facts.get("load1").filter(|v| !v.is_empty()) {
        None => not_reported("load", false, "the load average"),
        Some(load) => check(
            "load",
            false,
            CheckStatus::Pass,
            format!("one-minute load average {}", clip(load)),
        ),
    });

    // A session outlives the ssh login that started it unless logind ends the
    // login's processes. No line at all where there is no logind to ask. Not
    // required: logind can exempt a user, which the probe cannot tell.
    if let Some(setting) = facts
        .get("kill_user_processes")
        .filter(|_| os.as_deref() == Some("Linux"))
    {
        checks.push(match setting {
            "b true" => check(
                "session_survival",
                false,
                CheckStatus::Fail,
                "This host's logind sets KillUserProcesses=yes, so a session may be ended when \
                 the ssh connection that started it closes. The host's administrator can set \
                 KillUserProcesses=no, or list your user in KillExcludeUsers, in \
                 /etc/systemd/logind.conf. Waylode changes nothing there.",
            ),
            "b false" => check(
                "session_survival",
                false,
                CheckStatus::Pass,
                "logind leaves a login's processes running after it ends.",
            ),
            _ => not_reported(
                "session_survival",
                false,
                "whether logind ends a login's processes",
            ),
        });
    }

    // Claude Code's sign-in, from an exit code only. Not required: a runner
    // that is signed out still works, and the first session signs in in its tab.
    checks.push(match facts.get("claude_path") {
        None => not_reported("claude_signin", false, "Claude Code's sign-in"),
        Some("") => check(
            "claude_signin",
            false,
            CheckStatus::NotRun,
            "claude is not on the runner, so its sign-in was not checked.",
        ),
        Some(_) => match claude_sign_in(facts) {
            SignIn::SignedIn => check(
                "claude_signin",
                false,
                CheckStatus::Pass,
                "Claude Code is signed in on this runner.",
            ),
            SignIn::SignedOut => check(
                "claude_signin",
                false,
                CheckStatus::Fail,
                "Claude Code is not signed in on this runner. The first session runs \
                 `claude auth login` in its tab, once, before the agent.",
            ),
            SignIn::Unknown => check(
                "claude_signin",
                false,
                CheckStatus::NotRun,
                "Claude Code's sign-in could not be read, so it was not checked. The agent \
                 asks by itself if it needs to.",
            ),
        },
    });

    // What the Waylode plugin's hooks and MCP server run: `waylode-hook` and
    // `waylode-mcp` on the runner's login PATH.
    let waylode_tool = |name: &str, path_key: &str, version_key: &str| match facts.get(path_key) {
        None => Err(format!("{name} was not reported")),
        Some("") => Ok(None),
        Some(_) => Ok(Some(
            match facts.get(version_key).filter(|v| !v.is_empty()) {
                Some(version) => format!("{name} ({})", clip(version)),
                None => name.to_string(),
            },
        )),
    };
    let hook = waylode_tool(
        "waylode-hook",
        PROBE_WAYLODE_HOOK_PATH,
        PROBE_WAYLODE_HOOK_VERSION,
    );
    let mcp = waylode_tool(
        "waylode-mcp",
        PROBE_WAYLODE_MCP_PATH,
        PROBE_WAYLODE_MCP_VERSION,
    );
    checks.push(match (hook, mcp) {
        (Err(_), _) | (_, Err(_)) => {
            not_reported("waylode_tools", false, "waylode-hook and waylode-mcp")
        }
        (Ok(Some(hook)), Ok(Some(mcp))) => check(
            "waylode_tools",
            false,
            CheckStatus::Pass,
            format!("{hook}, {mcp}"),
        ),
        (hook, mcp) => {
            let missing: Vec<&str> = [
                (hook.as_ref().ok(), "waylode-hook"),
                (mcp.as_ref().ok(), "waylode-mcp"),
            ]
            .into_iter()
            .filter(|(found, _)| matches!(found, Some(None)))
            .map(|(_, name)| name)
            .collect();
            check(
                "waylode_tools",
                false,
                CheckStatus::Fail,
                format!(
                    "{} not on the runner's login PATH, so the Waylode plugin's hooks and MCP \
                     server cannot run there.",
                    missing.join(" and ")
                ),
            )
        }
    });
    checks.push(match (facts.get("claude_path"), waylode_plugin_installed(facts)) {
        (Some(""), _) | (None, _) => {
            not_reported("waylode_plugin", false, "whether the Waylode plugin is installed")
        }
        (_, Some(true)) => check(
            "waylode_plugin",
            false,
            CheckStatus::Pass,
            "The Waylode plugin is installed for Claude Code.",
        ),
        (_, Some(false)) => check(
            "waylode_plugin",
            false,
            CheckStatus::Fail,
            "The Waylode plugin is not installed for Claude Code on this runner.",
        ),
        (_, None) => check(
            "waylode_plugin",
            false,
            CheckStatus::NotRun,
            "`claude plugin list` did not answer, so whether the Waylode plugin is installed is unknown.",
        ),
    });

    // Nothing here can see a sign-in on the runner. Never a pass.
    checks.push(check(
        "signin",
        false,
        CheckStatus::NotRun,
        "Not checked: sign in to Claude Code or Codex yourself, inside the runner's tmux session. \
         Waylode never sees the credential.",
    ));

    let mut ready = checks
        .iter()
        .all(|c| !c.required || c.status == CheckStatus::Pass);
    let mut tools = None;
    if ready {
        // Every path is recorded and later put on a command line, so one with
        // characters GitPulse will not quote makes the runner not ready.
        match tools_from(facts) {
            Ok(found) => tools = Some(found),
            Err(which) => {
                ready = false;
                checks.push(check(
                    "paths",
                    true,
                    CheckStatus::Fail,
                    format!("A path on the runner is not usable as a path on one command line ({which})."),
                ));
            }
        }
    }
    Evaluated {
        probe: RunnerProbe {
            at,
            ready,
            checks,
            os,
            arch,
            free_bytes,
        },
        tools,
    }
}

/// Claude Code's sign-in on the runner, from the exit code of `claude auth
/// status` the probe recorded: exactly `0` is signed in, exactly `1` signed out,
/// and everything else (a timeout, a signal, an empty or garbled value, a probe
/// that did not report one) is unknown. Never "signed in" by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    SignedIn,
    SignedOut,
    Unknown,
}

pub fn claude_sign_in(facts: &Facts) -> SignIn {
    match facts.get(PROBE_CLAUDE_AUTH_EXIT) {
        Some("0") => SignIn::SignedIn,
        Some("1") => SignIn::SignedOut,
        _ => SignIn::Unknown,
    }
}

/// Whether the Waylode plugin is installed for Claude Code, from `claude plugin
/// list`: `None` when that is not known (the command failed or timed out, or
/// the probe did not report it). The tokens are `name@marketplace`; the plugin
/// is the one whose name is exactly `waylode`.
pub fn waylode_plugin_installed(facts: &Facts) -> Option<bool> {
    if facts.get(PROBE_CLAUDE_PLUGIN_EXIT) != Some("0") {
        return None;
    }
    let plugins = facts.get(PROBE_CLAUDE_PLUGINS)?;
    Some(
        plugins
            .split(',')
            .filter_map(|token| token.split_once('@'))
            .any(|(name, _)| name == "waylode"),
    )
}

fn clip(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(80).collect()
}

/// The recorded paths, or `None` when any is missing or has characters GitPulse
/// will not put on a command line (such a runner is not ready).
fn tools_from(facts: &Facts) -> Result<Tools, String> {
    // A value the probe printed that is not plain enough to quote is named, so
    // the person can see which path to fix.
    let path = |key: &str| -> Result<String, String> {
        let value = facts.get(key).unwrap_or("");
        if value.starts_with('/') && is_remote_text(value) {
            Ok(value.to_string())
        } else {
            Err(format!("{key} is '{}'", clip(value)))
        }
    };
    // An agent CLI the runner does not have is simply absent, but one it has at
    // a path GitPulse cannot quote is named.
    let optional = |key: &str| -> Result<Option<String>, String> {
        match facts.get(key) {
            None | Some("") => Ok(None),
            Some(_) => path(key).map(Some),
        }
    };
    let login_path = match facts.get("login_path") {
        Some(value) if is_remote_text(value) => value.to_string(),
        other => return Err(format!("login_path is '{}'", clip(other.unwrap_or("")))),
    };
    let has_ptyd_connect = facts
        .get(PROBE_WAYLODE_PTYD_PATH)
        .is_some_and(|p| !p.is_empty())
        && facts.get(PROBE_WAYLODE_PTYD_CONNECT) == Some("yes");
    let waylode_ptyd = if has_ptyd_connect {
        optional(PROBE_WAYLODE_PTYD_PATH)?
    } else {
        None
    };
    let tmux = match facts.get("tmux_path") {
        None | Some("") if waylode_ptyd.is_some() => String::new(),
        _ => path("tmux_path")?,
    };
    let tools = Tools {
        git: path("git_path")?,
        git_receive_pack: path("git_receive_pack")?,
        git_upload_pack: path("git_upload_pack")?,
        tmux,
        waylode_ptyd,
        claude: optional("claude_path")?,
        codex: optional("codex_path")?,
        login_path,
        claude_version: facts
            .get("claude_version")
            .map(clip)
            .filter(|v| !v.is_empty()),
        claude_signed_in: match claude_sign_in(facts) {
            SignIn::SignedIn => Some(true),
            SignIn::SignedOut => Some(false),
            SignIn::Unknown => None,
        },
    };
    if tools.claude.is_none() && tools.codex.is_none() {
        return Err("neither claude_path nor codex_path is a path".to_string());
    }
    Ok(tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Vec<(&'static str, &'static str)> {
        vec![
            ("os", "Linux"),
            ("arch", "x86_64"),
            ("login_path", "/usr/local/bin:/usr/bin:/bin"),
            ("login_path_helpers", "ok"),
            ("git_path", "/usr/bin/git"),
            ("git_version", "git version 2.43.0"),
            ("git_receive_pack", "/usr/lib/git-core/git-receive-pack"),
            ("git_upload_pack", "/usr/lib/git-core/git-upload-pack"),
            ("tmux_path", "/usr/bin/tmux"),
            ("tmux_version", "tmux 3.4"),
            ("claude_path", "/home/a/.local/bin/claude"),
            ("claude_version", "2.1.0 (Claude Code)"),
            ("codex_path", ""),
            ("free_kib", "52428800"),
            ("runner_dir", "ok"),
            ("load1", "0.42"),
        ]
    }

    fn eval(pairs: &[(&str, &str)]) -> Evaluated {
        evaluate(&Facts::from_pairs(pairs), "2026-11-15T00:00:00Z".into())
    }

    fn status(e: &Evaluated, id: &str) -> CheckStatus {
        e.probe.checks.iter().find(|c| c.id == id).unwrap().status
    }

    fn without(
        pairs: &[(&'static str, &'static str)],
        key: &str,
    ) -> Vec<(&'static str, &'static str)> {
        pairs.iter().copied().filter(|(k, _)| *k != key).collect()
    }

    #[test]
    fn a_complete_probe_is_ready_and_records_the_tools() {
        let e = eval(&good());
        assert!(e.probe.ready, "{:?}", e.probe.checks);
        let tools = e.tools.expect("a ready runner has tools");
        assert_eq!(tools.tmux, "/usr/bin/tmux");
        assert_eq!(tools.claude.as_deref(), Some("/home/a/.local/bin/claude"));
        assert_eq!(tools.codex, None, "an empty path is not a tool");
        assert_eq!(e.probe.free_bytes, Some(50 << 30));
    }

    #[test]
    fn a_required_check_not_run_is_never_ready() {
        for key in ["git_path", "tmux_path", "free_kib", "runner_dir"] {
            let e = eval(&without(&good(), key));
            assert!(!e.probe.ready, "{key} missing must not be ready");
            assert!(e.tools.is_none());
            let not_run = e
                .probe
                .checks
                .iter()
                .filter(|c| c.required && c.status == CheckStatus::NotRun)
                .count();
            assert!(not_run >= 1, "{key}: {:?}", e.probe.checks);
        }
        let no_agent = eval(&without(&without(&good(), "claude_path"), "codex_path"));
        assert!(!no_agent.probe.ready);
        assert_eq!(status(&no_agent, "agent_cli"), CheckStatus::NotRun);
        // An advisory check not run does not block.
        let no_load = eval(&without(&good(), "load1"));
        assert!(no_load.probe.ready);
        assert_eq!(status(&no_load, "load"), CheckStatus::NotRun);
    }

    #[test]
    fn a_logind_that_ends_login_processes_is_an_advisory_failure() {
        let with = |value: &'static str| {
            let mut pairs = good();
            pairs.push(("kill_user_processes", value));
            eval(&pairs)
        };
        let killed = with("b true");
        assert!(killed.probe.ready, "advisory: the runner is still usable");
        assert_eq!(status(&killed, "session_survival"), CheckStatus::Fail);
        let detail = &named(&killed, "session_survival").detail;
        assert!(
            detail.contains("may be ended") && detail.contains("KillExcludeUsers"),
            "{detail}"
        );
        assert_eq!(
            status(&with("b false"), "session_survival"),
            CheckStatus::Pass
        );
        for unreadable in ["", "true", "b maybe"] {
            assert_eq!(
                status(&with(unreadable), "session_survival"),
                CheckStatus::NotRun,
                "{unreadable:?}"
            );
        }
        // No logind to ask (no key), and no such thing on macOS: no line.
        let mut mac: Vec<_> = without(&good(), "os");
        mac.extend([("os", "Darwin"), ("kill_user_processes", "b true")]);
        for quiet in [eval(&good()), eval(&mac)] {
            assert!(!quiet
                .probe
                .checks
                .iter()
                .any(|c| c.id == "session_survival"));
        }
    }

    #[test]
    fn signin_is_always_not_run() {
        for pairs in [good(), without(&good(), "claude_path"), vec![]] {
            let e = eval(&pairs);
            assert_eq!(status(&e, "signin"), CheckStatus::NotRun);
            let signin = e.probe.checks.iter().find(|c| c.id == "signin").unwrap();
            assert!(!signin.required);
            assert!(signin.detail.starts_with("Not checked"));
        }
    }

    /// T-39: a tmux too old to know an option is reported, by option, and never
    /// fails the probe: the launch sets each option with `-q` and goes on.
    #[test]
    fn a_tmux_too_old_for_an_option_is_reported_and_not_required() {
        let with_tmux = |version: &'static str| -> Vec<(&'static str, &'static str)> {
            good()
                .into_iter()
                .map(|(k, v)| {
                    if k == "tmux_version" {
                        (k, version)
                    } else {
                        (k, v)
                    }
                })
                .collect()
        };
        let current = eval(&with_tmux("tmux 3.4"));
        let check = |e: &Evaluated| {
            e.probe
                .checks
                .iter()
                .find(|c| c.id == "tmux_options")
                .expect("the probe reports the tmux options")
                .clone()
        };
        assert_eq!(check(&current).status, CheckStatus::Pass);
        let old = eval(&with_tmux("tmux 3.0a"));
        let found = check(&old);
        assert!(!found.required);
        assert_eq!(found.status, CheckStatus::Fail);
        assert!(
            found.detail.contains("could not set extended-keys"),
            "{}",
            found.detail
        );
        assert!(
            found.detail.contains("could not set allow-passthrough"),
            "{}",
            found.detail
        );
        assert!(
            !found.detail.contains("could not set set-clipboard"),
            "{}",
            found.detail
        );
        assert!(
            old.probe.ready,
            "an option is not a reason to refuse a runner"
        );
        let middle = check(&eval(&with_tmux("tmux 3.2a")));
        assert!(middle.detail.contains("could not set allow-passthrough"));
        assert!(
            !middle.detail.contains("extended-keys"),
            "{}",
            middle.detail
        );
        // An unreadable version is not a pass.
        assert_eq!(
            check(&eval(&with_tmux("tmux next"))).status,
            CheckStatus::NotRun
        );
    }

    fn with_facts(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        let mut pairs: Vec<_> = good()
            .into_iter()
            .filter(|(k, _)| !extra.iter().any(|(e, _)| e == k))
            .collect();
        pairs.extend_from_slice(extra);
        pairs
    }

    fn named<'a>(e: &'a Evaluated, id: &str) -> &'a ProbeCheck {
        e.probe.checks.iter().find(|c| c.id == id).unwrap()
    }

    /// Claude's sign-in is the exit code and nothing else: 0 and 1 are read, and
    /// a timeout, a signal, a blank or any text is "unknown", never signed in.
    #[test]
    fn claude_sign_in_is_read_from_the_exit_code_and_unknown_never_means_signed_in() {
        for (code, expected, status, tools_state) in [
            ("0", SignIn::SignedIn, CheckStatus::Pass, Some(true)),
            ("1", SignIn::SignedOut, CheckStatus::Fail, Some(false)),
            ("124", SignIn::Unknown, CheckStatus::NotRun, None),
            ("143", SignIn::Unknown, CheckStatus::NotRun, None),
            ("2", SignIn::Unknown, CheckStatus::NotRun, None),
            ("", SignIn::Unknown, CheckStatus::NotRun, None),
            ("not-a-number", SignIn::Unknown, CheckStatus::NotRun, None),
            ("00", SignIn::Unknown, CheckStatus::NotRun, None),
            ("0 ", SignIn::Unknown, CheckStatus::NotRun, None),
            ("-1", SignIn::Unknown, CheckStatus::NotRun, None),
        ] {
            let pairs = with_facts(&[("claude_auth_exit", code)]);
            assert_eq!(
                claude_sign_in(&Facts::from_pairs(&pairs)),
                expected,
                "{code:?}"
            );
            let e = eval(&pairs);
            let found = named(&e, "claude_signin");
            assert_eq!((found.status, found.required), (status, false), "{code:?}");
            assert_eq!(
                e.tools.as_ref().unwrap().claude_signed_in,
                tools_state,
                "{code:?}"
            );
            assert!(
                e.probe.ready,
                "sign-in never decides whether a runner is ready"
            );
        }
        // The probe did not report it at all: unknown, not signed in.
        let e = eval(&good());
        assert_eq!(named(&e, "claude_signin").status, CheckStatus::NotRun);
        assert_eq!(e.tools.unwrap().claude_signed_in, None);
        // No claude on the runner: nothing to check.
        let none = with_facts(&[("claude_path", ""), ("codex_path", "/usr/bin/codex")]);
        let e = eval(&none);
        assert_eq!(named(&e, "claude_signin").status, CheckStatus::NotRun);
        assert!(named(&e, "claude_signin")
            .detail
            .contains("not on the runner"));
    }

    #[test]
    fn the_claude_version_is_recorded_for_the_hook_registration_to_read() {
        let e = eval(&with_facts(&[("claude_version", "2.1.332 (Claude Code)")]));
        let tools = e.tools.unwrap();
        assert_eq!(
            tools.claude_version.as_deref(),
            Some("2.1.332 (Claude Code)")
        );
        assert_eq!(tools.claude_semver(), Some((2, 1, 332)));
        assert_eq!(tools.claude_at_least((2, 1, 295)), Some(true));
        assert_eq!(tools.claude_at_least((2, 1, 333)), Some(false));
        let old = eval(&with_facts(&[("claude_version", "2.1.294 (Claude Code)")]));
        assert_eq!(old.tools.unwrap().claude_at_least((2, 1, 295)), Some(false));
        // Unreadable: unknown, never "new enough".
        for text in ["", "Claude Code", "next", "2.1"] {
            let e = eval(&with_facts(&[("claude_version", text)]));
            assert_eq!(
                e.tools.unwrap().claude_at_least((2, 1, 295)),
                None,
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_waylode_tools_and_plugin_are_reported_and_unknown_is_not_a_pass() {
        let found = with_facts(&[
            ("waylode_hook_path", "/home/a/.local/bin/waylode-hook"),
            ("waylode_hook_version", "waylode-hook 0.2.0"),
            ("waylode_mcp_path", "/home/a/.local/bin/waylode-mcp"),
            ("waylode_mcp_version", "waylode-mcp 0.2.0"),
            ("claude_plugin_list_exit", "0"),
            (
                "claude_plugins",
                "waylode@waylode,cc-plugin-agents-md@builtin",
            ),
        ]);
        let e = eval(&found);
        assert_eq!(named(&e, "waylode_tools").status, CheckStatus::Pass);
        assert!(named(&e, "waylode_tools")
            .detail
            .contains("waylode-hook 0.2.0"));
        assert_eq!(named(&e, "waylode_plugin").status, CheckStatus::Pass);
        assert!(e.probe.ready);

        // One tool missing is named.
        let one = with_facts(&[
            ("waylode_hook_path", ""),
            ("waylode_mcp_path", "/home/a/.local/bin/waylode-mcp"),
            ("waylode_mcp_version", "waylode-mcp 0.2.0"),
        ]);
        let e = eval(&one);
        assert_eq!(named(&e, "waylode_tools").status, CheckStatus::Fail);
        assert!(named(&e, "waylode_tools").detail.contains("waylode-hook"));
        assert!(!named(&e, "waylode_tools").detail.contains("waylode-mcp"));
        assert!(!named(&e, "waylode_tools").required);

        // The plugin: installed, absent, a name that only contains it, a failed
        // command, a timeout and garbage.
        for (exit, plugins, expected) in [
            ("0", "waylode@waylode", Some(true)),
            ("0", "other@waylode,cc@builtin", Some(false)),
            ("0", "waylode-extra@m,notwaylode@m", Some(false)),
            ("0", "", Some(false)),
            ("1", "waylode@waylode", None),
            ("124", "", None),
            ("", "waylode@waylode", None),
            ("zero", "waylode@waylode", None),
        ] {
            let pairs = with_facts(&[
                ("claude_plugin_list_exit", exit),
                ("claude_plugins", plugins),
            ]);
            assert_eq!(
                waylode_plugin_installed(&Facts::from_pairs(&pairs)),
                expected,
                "{exit:?} {plugins:?}"
            );
            let e = eval(&pairs);
            let status = match expected {
                Some(true) => CheckStatus::Pass,
                Some(false) => CheckStatus::Fail,
                None => CheckStatus::NotRun,
            };
            assert_eq!(
                named(&e, "waylode_plugin").status,
                status,
                "{exit:?} {plugins:?}"
            );
        }
        // Nothing reported: not run.
        let e = eval(&good());
        assert_eq!(named(&e, "waylode_tools").status, CheckStatus::NotRun);
        assert_eq!(named(&e, "waylode_plugin").status, CheckStatus::NotRun);
    }

    /// The probe script prints the new keys, framed by the same markers, and a
    /// stdout carrying them parses.
    #[test]
    fn a_probe_answer_with_the_new_keys_parses() {
        let text = "WAYLODE-PROBE-BEGIN v1\nclaude_auth_exit=1\nclaude_plugin_list_exit=0\n\
                    claude_plugins=waylode@waylode\nwaylode_hook_path=/a/waylode-hook\nWAYLODE-PROBE-END\n";
        let facts = parse(text.as_bytes()).unwrap();
        assert_eq!(claude_sign_in(&facts), SignIn::SignedOut);
        assert_eq!(waylode_plugin_installed(&facts), Some(true));
    }

    #[test]
    fn thresholds_fail_rather_than_pass() {
        let old_git: Vec<_> = good()
            .into_iter()
            .map(|(k, v)| {
                if k == "git_version" {
                    (k, "git version 2.29.9")
                } else {
                    (k, v)
                }
            })
            .collect();
        assert_eq!(status(&eval(&old_git), "git"), CheckStatus::Fail);
        let old_tmux: Vec<_> = good()
            .into_iter()
            .map(|(k, v)| {
                if k == "tmux_version" {
                    (k, "tmux 2.9a")
                } else {
                    (k, v)
                }
            })
            .collect();
        assert_eq!(status(&eval(&old_tmux), "tmux"), CheckStatus::Fail);
        let tight: Vec<_> = good()
            .into_iter()
            .map(|(k, v)| {
                if k == "free_kib" {
                    (k, "10485759")
                } else {
                    (k, v)
                }
            })
            .collect();
        assert_eq!(
            status(&eval(&tight), "disk"),
            CheckStatus::Fail,
            "one KiB under 10 GiB"
        );
        let exact: Vec<_> = good()
            .into_iter()
            .map(|(k, v)| {
                if k == "free_kib" {
                    (k, "10485760")
                } else {
                    (k, v)
                }
            })
            .collect();
        assert_eq!(status(&eval(&exact), "disk"), CheckStatus::Pass);
        let unreadable: Vec<_> = good()
            .into_iter()
            .map(|(k, v)| {
                if k == "git_version" {
                    (k, "git version unknown")
                } else {
                    (k, v)
                }
            })
            .collect();
        assert_eq!(
            status(&eval(&unreadable), "git"),
            CheckStatus::NotRun,
            "an unreadable version is not a pass"
        );
        let no_helper: Vec<_> = good()
            .into_iter()
            .map(|(k, v)| {
                if k == "git_upload_pack" {
                    (k, "")
                } else {
                    (k, v)
                }
            })
            .collect();
        assert_eq!(status(&eval(&no_helper), "git"), CheckStatus::Fail);
    }

    #[test]
    fn versions_parse_the_way_the_tools_print_them() {
        assert_eq!(
            version_of("git version 2.39.3 (Apple Git-146)"),
            Some((2, 39))
        );
        assert_eq!(version_of("tmux 3.3a"), Some((3, 3)));
        assert_eq!(version_of("tmux next-3.4"), Some((3, 4)));
        assert_eq!(version_of("tmux 3.5-rc"), Some((3, 5)));
        assert_eq!(version_of("tmux master"), None);
        assert_eq!(version_of(""), None);
    }

    #[test]
    fn a_path_that_cannot_be_one_remote_word_makes_the_runner_not_ready() {
        let with = |key: &'static str, value: &'static str| -> Vec<(&'static str, &'static str)> {
            good()
                .into_iter()
                .map(|(k, v)| if k == key { (k, value) } else { (k, v) })
                .collect()
        };
        // A tool path must be absolute, and a login PATH must be there.
        let e = eval(&with("tmux_path", "opt/tmux"));
        assert!(!e.probe.ready, "a relative tool path is never ready");
        assert!(e.tools.is_none(), "an unusable path is never recorded");
        let paths = e
            .probe
            .checks
            .iter()
            .find(|c| c.id == "paths")
            .expect("the offending path is named");
        assert_eq!(paths.status, CheckStatus::Fail);
        assert!(paths.detail.contains("tmux_path"), "{}", paths.detail);
        let e = eval(&with("login_path", ""));
        assert!(!e.probe.ready && e.tools.is_none());
    }

    /// Real homes have spaces, quotes, `$` and non-ASCII in them; the quoting
    /// owner carries them, so they are recorded, not refused.
    #[test]
    fn a_path_with_odd_characters_is_recorded() {
        let odd_tmux = "/opt/tm ux;x/it's/zoë/tmux";
        let odd_login = "/home/zoë/bin:/a:$(b):/usr/bin";
        let facts: Vec<_> = good()
            .into_iter()
            .map(|(k, v)| match k {
                "tmux_path" => (k, odd_tmux),
                "login_path" => (k, odd_login),
                _ => (k, v),
            })
            .collect();
        let e = eval(&facts);
        assert!(e.probe.ready, "{:?}", e.probe.checks);
        let tools = e.tools.expect("recorded");
        assert_eq!(tools.tmux, odd_tmux);
        assert_eq!(tools.login_path, odd_login);
    }

    #[test]
    fn oversized_or_unframed_output_is_refused() {
        let framed = format!("{BEGIN}\nos=Linux\n{END}\n");
        assert!(parse(framed.as_bytes()).is_ok());
        let big = format!("{BEGIN}\nos={}\n{END}\n", "x".repeat(70_000));
        assert!(parse(big.as_bytes()).is_err(), "over 64 KiB");
        for bad in [
            String::new(),
            "os=Linux\n".to_string(),
            format!("{BEGIN}\nos=Linux\n"),
            format!("{END}\n{BEGIN}\n"),
            format!("{BEGIN}\n{END}\n{BEGIN}\n{END}\n"),
            format!("{BEGIN}\n{BEGIN}\n{END}\n"),
        ] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn text_outside_the_frame_and_unknown_keys_are_ignored_and_the_first_value_wins() {
        let text = format!(
            "Welcome to the box\nos=Hijack\n{BEGIN}\nos=Linux\nfuture_key=whatever\nBAD KEY=1\nos=Second\n{END}\ntrailing=1\n"
        );
        let facts = parse(text.as_bytes()).unwrap();
        assert_eq!(facts.get("os"), Some("Linux"));
        assert_eq!(facts.get("future_key"), Some("whatever"));
        assert_eq!(facts.get("trailing"), None);
        assert_eq!(facts.get("BAD KEY"), None);
    }

    /// A login PATH that is banner text, or that cannot find what `start.sh`
    /// runs, makes the runner not ready and names the check.
    #[test]
    fn a_login_path_that_start_sh_cannot_use_is_not_ready() {
        for (path, helpers) in [
            ("Welcome to the box", "ok"),
            ("", "ok"),
            ("/opt/bin:/usr/bin", "missing:cat,rm"),
        ] {
            let e = eval(&with_facts(&[
                ("login_path", path),
                ("login_path_helpers", helpers),
            ]));
            assert!(!e.probe.ready, "{path:?} {helpers:?}");
            let found = named(&e, "login_path");
            assert!(
                found.required && found.status == CheckStatus::Fail,
                "{found:?}"
            );
        }
        let e = eval(&with_facts(&[("login_path_helpers", "missing:cat,rm")]));
        assert!(named(&e, "login_path").detail.contains("cat,rm"));
        // A probe that never said is not a pass.
        let e = eval(&without(&good(), "login_path_helpers"));
        assert!(!e.probe.ready);
        assert_eq!(status(&e, "login_path"), CheckStatus::NotRun);
        assert_eq!(status(&eval(&good()), "login_path"), CheckStatus::Pass);
    }

    /// Runs the real probe under `sh -s` with a login shell that prints a banner
    /// (no trailing newline) before the command's output and a line after it.
    #[cfg(unix)]
    fn probe_with_login_shell(login_path: &str) -> Facts {
        use crate::procguard::LockedSpawn as _;
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        let shell = home.path().join("login-shell");
        std::fs::write(
            &shell,
            format!(
                "#!/bin/sh\nprintf 'Welcome, last login today'\nPATH='{login_path}'\nexport PATH\n/bin/sh -c \"$2\"\necho 'logout noise'\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut child = std::process::Command::new("/bin/sh")
            .arg("-s")
            .env("HOME", home.path())
            .env("SHELL", &shell)
            // Hermetic: no `claude`, `git` or `tmux` of the developer's own is
            // found, so the probe does not run them.
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn_locked()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(SCRIPT.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        parse(&out.stdout).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn the_probe_script_reads_the_login_path_past_profile_output() {
        let facts = probe_with_login_shell("/opt/x:/usr/bin:/bin");
        assert_eq!(facts.get("login_path"), Some("/opt/x:/usr/bin:/bin"));
        assert_eq!(facts.get("login_path_helpers"), Some("ok"));
    }

    #[cfg(unix)]
    #[test]
    fn the_probe_script_asks_logind_whether_it_ends_login_processes() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let busctl = dir.path().join("busctl");
        std::fs::write(
            &busctl,
            "#!/bin/sh\n[ \"$1 $5\" = 'get-property KillUserProcesses' ] && echo 'b true'\n",
        )
        .unwrap();
        std::fs::set_permissions(&busctl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let facts = probe_with_login_shell(&format!("{}:/usr/bin:/bin", dir.path().display()));
        assert_eq!(facts.get("kill_user_processes"), Some("b true"));
    }

    #[cfg(unix)]
    #[test]
    fn the_probe_script_checks_the_login_path_alone_for_the_helpers() {
        let facts = probe_with_login_shell("/nonexistent-dir");
        assert_eq!(facts.get("login_path"), Some("/nonexistent-dir"));
        assert_eq!(
            facts.get("login_path_helpers"),
            Some("missing:cat,sleep,rm")
        );
    }

    #[test]
    fn the_script_is_framed_and_carries_no_unquoted_input() {
        assert!(SCRIPT.contains(BEGIN) && SCRIPT.contains(END));
        assert!(
            SCRIPT.trim_end().ends_with("main \"$@\""),
            "the whole script is read before it runs"
        );
        assert!(SCRIPT.contains("exec </dev/null"));
    }

    #[test]
    fn waylode_ptyd_connect_makes_tmux_optional() {
        let mut pairs = without(&without(&good(), "tmux_path"), "tmux_version");
        pairs.push(("tmux_path", ""));
        pairs.push((PROBE_WAYLODE_PTYD_PATH, "/usr/local/bin/waylode-ptyd"));
        pairs.push((PROBE_WAYLODE_PTYD_VERSION, "waylode-ptyd 0.1.0"));
        pairs.push((PROBE_WAYLODE_PTYD_CONNECT, "yes"));

        let e = eval(&pairs);
        assert!(e.probe.ready, "{:?}", e.probe.checks);
        assert_eq!(status(&e, "waylode_ptyd"), CheckStatus::Pass);
        let tmux = e.probe.checks.iter().find(|c| c.id == "tmux").unwrap();
        assert!(
            !tmux.required,
            "tmux must be optional when waylode-ptyd connect is present"
        );
        let tools = e
            .tools
            .expect("ready runner without tmux still records tools");
        assert_eq!(tools.tmux, "");
        assert_eq!(
            tools.waylode_ptyd.as_deref(),
            Some("/usr/local/bin/waylode-ptyd")
        );
    }

    #[test]
    fn waylode_ptyd_without_connect_keeps_tmux_required() {
        let mut pairs = without(&without(&good(), "tmux_path"), "tmux_version");
        pairs.push(("tmux_path", ""));
        pairs.push((PROBE_WAYLODE_PTYD_PATH, "/usr/local/bin/waylode-ptyd"));
        pairs.push((PROBE_WAYLODE_PTYD_VERSION, "waylode-ptyd 0.1.0"));
        pairs.push((PROBE_WAYLODE_PTYD_CONNECT, "no"));

        let e = eval(&pairs);
        assert!(
            !e.probe.ready,
            "without connect support, tmux must stay required"
        );
        assert_eq!(status(&e, "waylode_ptyd"), CheckStatus::Fail);
        assert!(e.tools.is_none());
    }
}
