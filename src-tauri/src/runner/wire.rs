// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Every identifier this build writes on, or reads back from, a REMOTE runner
//! host: the runner's directory under `$HOME`, the refs and branch it keeps in
//! its mirror, the tmux socket and session names, the probe's marker lines and
//! the name of the temporary folder `collect` makes.
//!
//! # Frozen once shipped
//!
//! These are the contract between this build and whatever an earlier or later
//! build left on a runner. A name changed after a release strands what that
//! release made there: a session whose tmux name is no longer recognised is
//! never listed, stopped or cleaned up. So no value here changes in place. A
//! change is a new [`WIRE_VERSION`], a migration for what the old one left, and
//! an edit of `runner_wire_identifiers_are_frozen`, in one piece of work.
//!
//! Every use site derives from these constants. The five `scripts/*.v1.sh`
//! files are shell text that is sent as it stands, so the
//! constants cannot be templated into them without making each script a
//! different byte string per build; `scripts_spell_the_wire_identifiers` instead
//! asserts that each script contains exactly the spelling built from these
//! constants, and none of the pre-[`WIRE_VERSION`] 1 names.
//!
//! Not here: names that exist only on this machine (the `refs/gitpulse/runner`,
//! `quarantine` and `known` refs in the person's own repository, the sharing
//! socket directory, `Application Support` paths) and the `GITPULSE_*`
//! environment names, which change with the rename's alias phase.

/// The version of the names below. Written nowhere on the wire yet: it exists so
/// that a later change has a number to bump and a test that fails until it does.
pub const WIRE_VERSION: u32 = 1;

/// The runner's own folder under `$HOME` (mode 0700): `mirrors/`, `sessions/`
/// and `worktrees/` live in it.
pub const RUNNER_DIR: &str = ".waylode-runner";
/// Bare mirrors of the repositories a runner works on: `mirrors/<repo_key>.git`.
pub const MIRRORS_DIR: &str = "mirrors";
/// What one session needs: `sessions/<sid>/{lane.bundle,start.sh,prompt.txt}`.
pub const SESSIONS_DIR: &str = "sessions";
/// A session's checkout: `worktrees/<sid>`.
pub const WORKTREES_DIR: &str = "worktrees";
/// The named pipe in a session's folder through which the Mac's Claude sign-in
/// reaches `start.sh` (`mac_signin`). It is a pipe, not a file: it holds no data on disk.
pub const TOKEN_PIPE: &str = "token.pipe";
/// Empty marker `start.sh`'s watchdog creates when the wait for the Mac ran out.
pub const TOKEN_TIMEOUT_MARK: &str = "token.timeout";
/// Empty marker the Mac's abort command creates before it writes its empty
/// line, so `start.sh` can tell a failed delivery from a token without trusting
/// what was read.
pub const TOKEN_ABORT_MARK: &str = "token.abort";

/// Refs in a mirror that hold what a session was started from:
/// `refs/…/in/<sid>/fetched/*` and `refs/…/in/<sid>/tip`.
#[allow(dead_code)] // spelled by the scripts; pinned by `scripts_spell_the_wire_identifiers`
pub const REFS_IN: &str = "refs/waylode/in/";
/// The ref in a mirror that names what a session produced:
/// `refs/…/out/<sid>`.
pub const REFS_OUT: &str = "refs/waylode/out/";
/// The branch a session's checkout is on, `<prefix><sid>`, in the mirror.
#[allow(dead_code)] // spelled by the scripts; pinned by `scripts_spell_the_wire_identifiers`
pub const SESSION_BRANCH_PREFIX: &str = "waylode/";

/// tmux's `-L` socket name: every session of this feature lives on one server.
pub const TMUX_SOCKET: &str = "waylode";
/// A session's tmux name is `<prefix><sid>`.
pub const TMUX_SESSION_PREFIX: &str = "wl-";

/// One option set on the runner's own tmux server.
pub struct TmuxOption {
    /// `s` for a server option, `g` for a global window or pane option.
    pub scope: char,
    pub name: &'static str,
    pub value: &'static str,
    /// The first tmux release that knows the option, from tmux's `CHANGES`
    /// file: `extended-keys` 3.2, `allow-passthrough` 3.3, `set-clipboard` as
    /// a three-state option 2.6. `focus-events` is `None`: `CHANGES` never
    /// mentions it, but the OpenBSD 5.6 and 6.0 manuals document it, both far
    /// older than the probe's tmux 3.0 floor, so every runner that passes the
    /// probe has it.
    pub since: Option<(u32, u32)>,
}

/// What a remote Claude Code or `agy` needs from tmux to behave as it does
/// locally: passthrough of its escape sequences, extended keys, focus events
/// and the clipboard. Set on the runner's socket only (the first tab's command
/// carries them), every time a session starts, so a server that already runs
/// gets them too. Each is set with `-q`, so a tmux that does not know one goes
/// on starting the session.
pub const TMUX_OPTIONS: [TmuxOption; 4] = [
    TmuxOption {
        scope: 's',
        name: "extended-keys",
        value: "on",
        since: Some((3, 2)),
    },
    TmuxOption {
        scope: 's',
        name: "focus-events",
        value: "on",
        since: None,
    },
    TmuxOption {
        scope: 's',
        name: "set-clipboard",
        value: "on",
        since: Some((2, 6)),
    },
    TmuxOption {
        scope: 'g',
        name: "allow-passthrough",
        value: "on",
        since: Some((3, 3)),
    },
];

/// The words, in order, that make the runner's tmux server exist with
/// [`TMUX_OPTIONS`] set, to be followed by the command that opens a session:
/// `start-server ; set-option -sq <name> <value> ; ...`. Each `;` is its own
/// word, so a caller quotes it for the remote shell.
pub fn tmux_server_prelude() -> Vec<String> {
    let mut words = vec!["start-server".to_string(), ";".to_string()];
    for option in &TMUX_OPTIONS {
        words.extend([
            "set-option".to_string(),
            format!("-{}q", option.scope),
            option.name.to_string(),
            option.value.to_string(),
            ";".to_string(),
        ]);
    }
    words
}

/// The names in [`TMUX_OPTIONS`] that a tmux of this `major.minor` does not know.
pub fn tmux_options_unknown_to(version: (u32, u32)) -> Vec<&'static str> {
    TMUX_OPTIONS
        .iter()
        .filter(|option| option.since.is_some_and(|since| version < since))
        .map(|option| option.name)
        .collect()
}

/// The first part of the temporary folder `collect` builds a snapshot in:
/// `<prefix>.XXXXXX`.
#[allow(dead_code)] // spelled by the scripts; pinned by `scripts_spell_the_wire_identifiers`
pub const COLLECT_TMP_PREFIX: &str = "wl-collect";

/// The lines that frame what `probe.v1.sh` prints.
pub const PROBE_BEGIN: &str = "WAYLODE-PROBE-BEGIN v1";
pub const PROBE_END: &str = "WAYLODE-PROBE-END";

/// Keys the probe prints after `claude`/`codex`, for the Claude sign-in state,
/// the Waylode tools and the Waylode plugin. Added to probe v1 without a bump:
/// an older laptop ignores a key it does not know, and a newer one treats a key
/// an older script never printed as "not reported".
///
/// `claude_auth_exit` is the exit code of `claude auth status` (0 signed in, 1
/// signed out, anything else, or a timeout, unknown): the probe never prints or
/// reads a credential.
pub const PROBE_CLAUDE_AUTH_EXIT: &str = "claude_auth_exit";
/// The exit code of `claude plugin list`, and the `name@marketplace` tokens it
/// printed, comma-separated.
pub const PROBE_CLAUDE_PLUGIN_EXIT: &str = "claude_plugin_list_exit";
pub const PROBE_CLAUDE_PLUGINS: &str = "claude_plugins";
pub const PROBE_WAYLODE_HOOK_PATH: &str = "waylode_hook_path";
pub const PROBE_WAYLODE_HOOK_VERSION: &str = "waylode_hook_version";
pub const PROBE_WAYLODE_MCP_PATH: &str = "waylode_mcp_path";
pub const PROBE_WAYLODE_MCP_VERSION: &str = "waylode_mcp_version";
pub const PROBE_WAYLODE_PTYD_PATH: &str = "waylode_ptyd_path";
pub const PROBE_WAYLODE_PTYD_VERSION: &str = "waylode_ptyd_version";
pub const PROBE_WAYLODE_PTYD_CONNECT: &str = "waylode_ptyd_connect";
pub const PROBE_WAYLODE_PTYD_SESSION: &str = "waylode_ptyd_session";
/// `ok`, or `missing:<names>`: whether PATH set to the login PATH alone finds
/// the helpers `start.sh` runs.
pub const PROBE_LOGIN_PATH_HELPERS: &str = "login_path_helpers";

/// Whether `text` is a session id: 16 lowercase hex characters. Every name
/// above that carries one is built only from text that passed this.
pub fn is_session_id(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The tmux session name of `sid`.
pub fn tmux_session(sid: &str) -> String {
    format!("{TMUX_SESSION_PREFIX}{sid}")
}

/// The sid of a tmux session name, when it is one of ours.
pub fn sid_of_tmux_session(name: &str) -> Option<&str> {
    name.strip_prefix(TMUX_SESSION_PREFIX)
}

/// `.waylode-runner/sessions/<sid>`, relative to the runner's `$HOME`.
pub fn session_dir(sid: &str) -> String {
    format!("{RUNNER_DIR}/{SESSIONS_DIR}/{sid}")
}

/// `$HOME/.waylode-runner/worktrees/<sid>` as shell text for a script that runs
/// on the runner (the `$HOME` is the runner's, expanded there).
pub fn worktree_dir_shell(sid: &str) -> String {
    format!("$HOME/{RUNNER_DIR}/{WORKTREES_DIR}/{sid}")
}

/// `$HOME/.waylode-runner/sessions/<sid>/<file>` as shell text for a script that
/// runs on the runner.
pub fn session_file_shell(sid: &str, file: &str) -> String {
    format!("$HOME/{}/{file}", session_dir(sid))
}

/// The scp-style location of a repository's mirror, `<alias>:<path>`, which git
/// resolves against the runner's `$HOME`.
pub fn mirror_url(alias: &str, repo_key: &str) -> String {
    format!("{alias}:{RUNNER_DIR}/{MIRRORS_DIR}/{repo_key}.git")
}

/// The ref in the mirror that names what `sid` produced.
pub fn out_ref(sid: &str) -> String {
    format!("{REFS_OUT}{sid}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runner_wire_identifiers_are_frozen() {
        assert_eq!(WIRE_VERSION, 1);
        assert_eq!(RUNNER_DIR, ".waylode-runner");
        assert_eq!(MIRRORS_DIR, "mirrors");
        assert_eq!(SESSIONS_DIR, "sessions");
        assert_eq!(WORKTREES_DIR, "worktrees");
        assert_eq!(TOKEN_PIPE, "token.pipe");
        assert_eq!(TOKEN_TIMEOUT_MARK, "token.timeout");
        assert_eq!(TOKEN_ABORT_MARK, "token.abort");
        assert_eq!(REFS_IN, "refs/waylode/in/");
        assert_eq!(REFS_OUT, "refs/waylode/out/");
        assert_eq!(SESSION_BRANCH_PREFIX, "waylode/");
        assert_eq!(TMUX_SOCKET, "waylode");
        assert_eq!(TMUX_SESSION_PREFIX, "wl-");
        assert_eq!(COLLECT_TMP_PREFIX, "wl-collect");
        let options: Vec<(char, &str, &str)> = TMUX_OPTIONS
            .iter()
            .map(|o| (o.scope, o.name, o.value))
            .collect();
        assert_eq!(
            options,
            [
                ('s', "extended-keys", "on"),
                ('s', "focus-events", "on"),
                ('s', "set-clipboard", "on"),
                ('g', "allow-passthrough", "on"),
            ]
        );
        assert_eq!(
            tmux_options_unknown_to((3, 1)),
            ["extended-keys", "allow-passthrough"]
        );
        assert_eq!(tmux_options_unknown_to((3, 2)), ["allow-passthrough"]);
        assert!(tmux_options_unknown_to((3, 3)).is_empty());
        assert_eq!(PROBE_BEGIN, "WAYLODE-PROBE-BEGIN v1");
        assert_eq!(PROBE_END, "WAYLODE-PROBE-END");
        assert_eq!(PROBE_CLAUDE_AUTH_EXIT, "claude_auth_exit");
        assert_eq!(PROBE_CLAUDE_PLUGIN_EXIT, "claude_plugin_list_exit");
        assert_eq!(PROBE_CLAUDE_PLUGINS, "claude_plugins");
        assert_eq!(PROBE_WAYLODE_HOOK_PATH, "waylode_hook_path");
        assert_eq!(PROBE_WAYLODE_HOOK_VERSION, "waylode_hook_version");
        assert_eq!(PROBE_WAYLODE_MCP_PATH, "waylode_mcp_path");
        assert_eq!(PROBE_WAYLODE_MCP_VERSION, "waylode_mcp_version");
        assert_eq!(PROBE_WAYLODE_PTYD_PATH, "waylode_ptyd_path");
        assert_eq!(PROBE_WAYLODE_PTYD_VERSION, "waylode_ptyd_version");
        assert_eq!(PROBE_WAYLODE_PTYD_CONNECT, "waylode_ptyd_connect");
        assert_eq!(PROBE_WAYLODE_PTYD_SESSION, "waylode_ptyd_session");

        let sid = "0123456789abcdef";
        assert!(is_session_id(sid) && !is_session_id("0123456789ABCDEF") && !is_session_id("x'y"));
        assert_eq!(tmux_session(sid), "wl-0123456789abcdef");
        assert_eq!(sid_of_tmux_session("wl-0123456789abcdef"), Some(sid));
        assert_eq!(sid_of_tmux_session("gp-0123456789abcdef"), None);
        assert_eq!(
            session_dir(sid),
            ".waylode-runner/sessions/0123456789abcdef"
        );
        assert_eq!(
            worktree_dir_shell(sid),
            "$HOME/.waylode-runner/worktrees/0123456789abcdef"
        );
        assert_eq!(
            session_file_shell(sid, "prompt.txt"),
            "$HOME/.waylode-runner/sessions/0123456789abcdef/prompt.txt"
        );
        assert_eq!(
            mirror_url("mini", "abc"),
            "mini:.waylode-runner/mirrors/abc.git"
        );
        assert_eq!(out_ref(sid), "refs/waylode/out/0123456789abcdef");
    }

    /// The scripts are sent as they are written, so they spell the names
    /// themselves. Each must hold the spelling these constants build, and none
    /// may still hold an earlier one.
    #[test]
    fn scripts_spell_the_wire_identifiers() {
        let root = format!("root=\"$HOME/{RUNNER_DIR}\"");
        let branch = format!("\"{SESSION_BRANCH_PREFIX}$sid\"");
        let scripts: [(&str, &str, Vec<String>); 5] = [
            (
                "ensure_mirror",
                include_str!("scripts/ensure_mirror.v1.sh"),
                vec![root.clone()],
            ),
            (
                "prepare",
                include_str!("scripts/prepare.v1.sh"),
                vec![
                    root.clone(),
                    format!("\"+refs/heads/*:{REFS_IN}$sid/fetched/*\""),
                    format!("\"{REFS_IN}$sid/fetched/\""),
                    format!("\"{REFS_IN}$sid/tip\""),
                    format!("-b {branch}"),
                ],
            ),
            (
                "collect",
                include_str!("scripts/collect.v1.sh"),
                vec![
                    root.clone(),
                    format!("/{COLLECT_TMP_PREFIX}.XXXXXX\""),
                    format!("update-ref \"{REFS_OUT}$sid\""),
                ],
            ),
            (
                "cleanup",
                include_str!("scripts/cleanup.v1.sh"),
                vec![
                    root.clone(),
                    format!("refs/heads/{SESSION_BRANCH_PREFIX}$sid"),
                    format!("branch -D -q {branch}"),
                    format!("\"{REFS_IN}$sid/\" \"{REFS_OUT}$sid\""),
                ],
            ),
            (
                "probe",
                include_str!("scripts/probe.v1.sh"),
                vec![
                    PROBE_CLAUDE_AUTH_EXIT.to_string(),
                    PROBE_CLAUDE_PLUGIN_EXIT.to_string(),
                    PROBE_CLAUDE_PLUGINS.to_string(),
                    PROBE_WAYLODE_HOOK_PATH.to_string(),
                    PROBE_WAYLODE_HOOK_VERSION.to_string(),
                    PROBE_WAYLODE_MCP_PATH.to_string(),
                    PROBE_WAYLODE_MCP_VERSION.to_string(),
                    PROBE_WAYLODE_PTYD_PATH.to_string(),
                    PROBE_WAYLODE_PTYD_VERSION.to_string(),
                    PROBE_WAYLODE_PTYD_CONNECT.to_string(),
                    PROBE_WAYLODE_PTYD_SESSION.to_string(),
                    PROBE_LOGIN_PATH_HELPERS.to_string(),
                    format!("runner_dir=\"$HOME/{RUNNER_DIR}\""),
                    format!("printf '{PROBE_BEGIN}\\n'"),
                    format!("printf '{PROBE_END}\\n'"),
                ],
            ),
        ];
        let retired = [
            ".gitpulse-runner",
            "refs/gitpulse",
            "gitpulse/$sid",
            "gp-collect",
            "GITPULSE-PROBE",
        ];
        for (name, text, wanted) in &scripts {
            for literal in wanted {
                assert!(
                    text.contains(literal.as_str()),
                    "{name}.v1.sh lacks {literal}"
                );
            }
            for old in retired {
                assert!(!text.contains(old), "{name}.v1.sh still says {old}");
            }
        }
    }
}
