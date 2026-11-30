//! The environment variables that say a process runs under an agent.
//!
//! One owner for the names, so the places that strip them from a child and the
//! places that ask "is this process an agent's?" read the same list. Only
//! markers whose source is cited beside the constant are here: Claude Code's
//! own recursion markers, the one Antigravity editor variable the hook reads,
//! the variables Codex, Cursor and Gemini CLI set in the commands their shell
//! tools start, and the identity Waylode itself sets on the sessions it
//! launches. OpenCode is not listed: its installed binary sets `OPENCODE=1`
//! but no source file stating it was found, so there is no source to cite. A
//! marker that is absent proves nothing (an agent can clear its environment),
//! so [`running_under`] is a speed bump for a person at a shell, not a
//! boundary.

use crate::hooks::{AGENT_KIND_ENV, LEGACY_AGENT_KIND_ENV};
use crate::terminal::orchestrate::{LEGACY_SESSION_TOKEN_ENV, SESSION_TOKEN_ENV};
use crate::terminal::{LEGACY_TERMINAL_SESSION_ENV, TERMINAL_SESSION_ENV};

/// Set by Claude Code in every process it starts.
pub const CLAUDE_CODE: &str = "CLAUDECODE";
/// Set by Claude Code to say which surface started the process.
pub const CLAUDE_CODE_ENTRYPOINT: &str = "CLAUDE_CODE_ENTRYPOINT";
/// Set by Claude Code when an IDE integration is attached.
pub const CLAUDE_CODE_SSE_PORT: &str = "CLAUDE_CODE_SSE_PORT";
/// Set by the Antigravity editor in the processes it starts.
pub const ANTIGRAVITY_EDITOR_APP_ROOT: &str = "ANTIGRAVITY_EDITOR_APP_ROOT";

/// Set by Codex in sandboxed commands to the sandbox in use (`seatbelt` on macOS).
pub const CODEX_SANDBOX: &str = "CODEX_SANDBOX";
/// Set to `1` by Codex in the commands it starts when its sandbox has the
/// network switched off.
pub const CODEX_SANDBOX_NETWORK_DISABLED: &str = "CODEX_SANDBOX_NETWORK_DISABLED";
/// Set by Codex in every shell-tool command, sandboxed or not, to the thread
/// id: `inject_session_env`/`create_env` in `codex-rs/core/src/exec_env.rs` and
/// the name in `codex-rs/protocol/src/shell_environment.rs`, at
/// <https://github.com/openai/codex/tree/069804e02122112567dd9d3050aa0b2f39924302/codex-rs>.
/// Injected only when a thread id is provided, so [`CODEX_SESSION_ID`] is the
/// stronger of the two.
pub const CODEX_THREAD_ID: &str = "CODEX_THREAD_ID";
/// Set by Codex in every shell-tool command, sandboxed or not; same source as
/// [`CODEX_THREAD_ID`] (inserted unconditionally).
pub const CODEX_SESSION_ID: &str = "CODEX_SESSION_ID";
/// Set to `1` by Gemini CLI in the child environment of its shell tool
/// (`GEMINI_CLI_IDENTIFICATION_ENV_VAR`, lines 79-84 and 605-607 of
/// `packages/core/src/services/shellExecutionService.ts` at
/// <https://github.com/google-gemini/gemini-cli/blob/60f8082b14ffa7f10b608270232f3f57b5abbec8/packages/core/src/services/shellExecutionService.ts>).
pub const GEMINI_CLI: &str = "GEMINI_CLI";
/// Set to `1` by Cursor's agent shell, in the `cursor-agent-exec` extension of
/// the app and in the `cursor-agent` CLI (read from both shipped builds). The
/// only public statement is a staff reply, which also says it was removed by
/// accident once and re-added:
/// <https://forum.cursor.com/t/cursor-cli-is-not-setting-cursor-agent-1-environment-variable-while-executing-bash-commands/132427>.
pub const CURSOR_AGENT: &str = "CURSOR_AGENT";
/// Exported by the remote runner's launch script for the agent it starts, a
/// constant of Waylode's own so a launcher with no marker of its own is still
/// recognised. Not [`AGENT_KIND_ENV`]: hooks read that to choose behaviour and
/// the runner strips it on purpose.
pub const RUNNER_AGENT_ENV: &str = "WAYLODE_RUNNER_AGENT";

/// What a child must not inherit from a Claude Code parent, or it believes it
/// is nested in that session.
pub const CLAUDE_CODE_ENV: [&str; 3] = [CLAUDE_CODE, CLAUDE_CODE_ENTRYPOINT, CLAUDE_CODE_SSE_PORT];

/// Every marker [`running_under`] looks for.
pub const AGENT_MARKERS: [&str; 17] = [
    CLAUDE_CODE,
    CLAUDE_CODE_ENTRYPOINT,
    CLAUDE_CODE_SSE_PORT,
    ANTIGRAVITY_EDITOR_APP_ROOT,
    CODEX_SANDBOX,
    CODEX_SANDBOX_NETWORK_DISABLED,
    CODEX_THREAD_ID,
    CODEX_SESSION_ID,
    GEMINI_CLI,
    CURSOR_AGENT,
    RUNNER_AGENT_ENV,
    AGENT_KIND_ENV,
    LEGACY_AGENT_KIND_ENV,
    TERMINAL_SESSION_ENV,
    LEGACY_TERMINAL_SESSION_ENV,
    SESSION_TOKEN_ENV,
    LEGACY_SESSION_TOKEN_ENV,
];

/// The first agent marker `lookup` reports as set to a non-empty value, or
/// `None`. `lookup` is the environment, injected so a test does not depend on
/// the agent session that is running it.
pub fn running_under(lookup: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    AGENT_MARKERS
        .into_iter()
        .find(|name| lookup(name).is_some_and(|value| !value.is_empty()))
}

/// [`running_under`] over this process's own environment.
pub fn running_under_current() -> Option<&'static str> {
    running_under(|name| std::env::var(name).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(set: &'static [&'static str]) -> impl Fn(&str) -> Option<String> {
        move |name| set.contains(&name).then(|| "1".to_string())
    }

    #[test]
    fn every_claude_code_marker_is_an_agent() {
        for name in CLAUDE_CODE_ENV {
            assert_eq!(
                running_under(|n| (n == name).then(|| "1".into())),
                Some(name)
            );
        }
    }

    #[test]
    fn waylode_launched_sessions_and_antigravity_are_agents() {
        for name in [
            ANTIGRAVITY_EDITOR_APP_ROOT,
            CODEX_SANDBOX,
            CODEX_SANDBOX_NETWORK_DISABLED,
            CODEX_THREAD_ID,
            CODEX_SESSION_ID,
            GEMINI_CLI,
            CURSOR_AGENT,
            RUNNER_AGENT_ENV,
            AGENT_KIND_ENV,
            TERMINAL_SESSION_ENV,
            SESSION_TOKEN_ENV,
        ] {
            assert_eq!(
                running_under(|n| (n == name).then(|| "x".into())),
                Some(name)
            );
        }
    }

    #[test]
    fn each_further_marker_is_recognised_on_its_own() {
        for name in [
            "CURSOR_AGENT",
            "GEMINI_CLI",
            "CODEX_THREAD_ID",
            "CODEX_SESSION_ID",
        ] {
            assert_eq!(
                running_under(|n| (n == name).then(|| "1".into())),
                Some(name),
                "{name}"
            );
        }
    }

    #[test]
    fn opencode_is_not_listed_without_a_citable_source() {
        assert_eq!(running_under(with(&["OPENCODE", "AGENT"])), None);
    }

    #[test]
    fn an_empty_environment_or_an_empty_value_is_not_an_agent() {
        assert_eq!(running_under(|_| None), None);
        assert_eq!(running_under(|_| Some(String::new())), None);
        assert_eq!(running_under(with(&["PATH", "HOME"])), None);
    }
}
