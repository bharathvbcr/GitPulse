//! The environment variables that say a process runs under an agent.
//!
//! One owner for the names, so the places that strip them from a child and the
//! places that ask "is this process an agent's?" read the same list. Only
//! markers whose source is cited beside the constant are here: Claude Code's
//! own recursion markers, the one Antigravity editor variable the hook reads,
//! the variables Codex, Cursor, Gemini CLI, OpenCode 2.x and GitHub Copilot
//! set in the commands their shell tools start, and the identity Waylode
//! itself sets on the sessions it launches. Not listed, with the reason:
//! OpenCode's `OPENCODE`, `AGENT` and `OPENCODE_PID` (1.x sets them in the whole
//! process at startup, `packages/opencode/src/index.ts` at tag v1.19.6, and its
//! PTY copies `process.env`, so the person's own terminal carries them; 1.18.31
//! installed here does the same); `AI_AGENT`, a cross-vendor name anyone may
//! export; Copilot's cloud coding agent, Windsurf (`WINDSURF_CASCADE_TERMINAL`
//! appears only in users' issue comments, not in any vendor source), Aider
//! (sets none; Aider-AI/aider#5521 is open) and Amp (no vendor source found). A
//! marker that is absent proves nothing (an agent can clear its environment),
//! so [`running_under`] is a speed bump for a person at a shell, not a
//! boundary.

use crate::hooks::{AGENT_KIND_ENV, LEGACY_AGENT_KIND_ENV};
#[cfg(feature = "pty")]
use crate::terminal::orchestrate::{LEGACY_SESSION_TOKEN_ENV, SESSION_TOKEN_ENV};
#[cfg(feature = "pty")]
use crate::terminal::{LEGACY_TERMINAL_SESSION_ENV, TERMINAL_SESSION_ENV};
#[cfg(not(feature = "pty"))]
const TERMINAL_SESSION_ENV: &str = "WAYLODE_TERMINAL_SESSION";
#[cfg(not(feature = "pty"))]
const LEGACY_TERMINAL_SESSION_ENV: &str = "GITPULSE_TERMINAL_SESSION";
#[cfg(not(feature = "pty"))]
const SESSION_TOKEN_ENV: &str = "WAYLODE_SESSION_TOKEN";
#[cfg(not(feature = "pty"))]
const LEGACY_SESSION_TOKEN_ENV: &str = "GITPULSE_SESSION_TOKEN";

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
/// Set by OpenCode 2.x to the session id, in the environment of its shell
/// tool's commands only. `invocation.env.OPENCODE_SESSION_ID =
/// context.sessionID` in `packages/core/src/tool/plugin/shell.ts` at
/// <https://github.com/anomalyco/opencode/blob/4e517ca4987fd57daffef1b47dd16c31c165b114/packages/core/src/tool/plugin/shell.ts>
/// (v2.4.3, line 496; the same line is in v2.3.2). The pull request that added
/// it (anomalyco/opencode#51975) says these values are set only for
/// shell-tool commands and not for human-driven PTY terminals, and
/// `packages/core/src/pty.ts` there adds only `OPENCODE_TERMINAL` to the
/// process environment. The installed `opencode-cli` 2.3.2 in OpenCode.app
/// carries the same assignment. OpenCode 1.x sets no such variable.
pub const OPENCODE_SESSION_ID: &str = "OPENCODE_SESSION_ID";
/// Set to `1` by VS Code for the hidden terminal its Copilot agent runs tool
/// commands in (`_createCopilotTerminal`, `hideFromUser: true`, line 159 of
/// `src/vs/workbench/contrib/terminalContrib/chatAgentTools/browser/toolTerminalCreator.ts`
/// at <https://github.com/microsoft/vscode/blob/661626d0e72f97806550790a98fb87116c9db825/src/vs/workbench/contrib/terminalContrib/chatAgentTools/browser/toolTerminalCreator.ts>,
/// the 1.148.0 release). The person's own terminals are created elsewhere and
/// do not carry it.
pub const COPILOT_AGENT: &str = "COPILOT_AGENT";
/// Given by GitHub Copilot CLI to "shell commands and MCP servers" it starts
/// (release 1.0.29, 2026-04-16) and `COPILOT_CLI=1` for its subprocesses so
/// Git hooks can tell (release 0.0.421, 2026-03-03): both lines of
/// <https://github.com/github/copilot-cli/blob/9e146c6ea96281685b20fb0f6fc2996d3e854882/changelog.md>.
/// The CLI is closed source, but the 1.0.67 bundle it unpacks into its own
/// cache (`app.js`) shows both: its child-environment builder adds
/// `COPILOT_CLI:"1"`, the shell session is created with
/// `COPILOT_AGENT_SESSION_ID` set from the session id, and the MCP-server
/// environment gets the same id; no assignment to either name on the CLI's own
/// `process.env` was found, so the person's terminal does not carry them. Both
/// also reach a command the person types into the CLI's own shell mode, which
/// is a command inside the agent CLI, so recognising it fails closed. The
/// GitHub Copilot desktop app drives that same CLI through its SDK and sets no
/// marker of its own that this module could cite.
pub const COPILOT_AGENT_SESSION_ID: &str = "COPILOT_AGENT_SESSION_ID";
/// See [`COPILOT_AGENT_SESSION_ID`].
pub const COPILOT_CLI: &str = "COPILOT_CLI";
/// Exported by the remote runner's launch script for the agent it starts, a
/// constant of Waylode's own so a launcher with no marker of its own is still
/// recognised. Not [`AGENT_KIND_ENV`]: hooks read that to choose behaviour and
/// the runner strips it on purpose.
pub const RUNNER_AGENT_ENV: &str = "WAYLODE_RUNNER_AGENT";

/// What a child must not inherit from a Claude Code parent, or it believes it
/// is nested in that session.
pub const CLAUDE_CODE_ENV: [&str; 3] = [CLAUDE_CODE, CLAUDE_CODE_ENTRYPOINT, CLAUDE_CODE_SSE_PORT];

/// Every marker [`running_under`] looks for.
pub const AGENT_MARKERS: [&str; 21] = [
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
    OPENCODE_SESSION_ID,
    COPILOT_AGENT,
    COPILOT_AGENT_SESSION_ID,
    COPILOT_CLI,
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
            "OPENCODE_SESSION_ID",
            "COPILOT_AGENT",
            "COPILOT_AGENT_SESSION_ID",
            "COPILOT_CLI",
        ] {
            assert_eq!(
                running_under(|n| (n == name).then(|| "1".into())),
                Some(name),
                "{name}"
            );
        }
    }

    /// OpenCode's `OPENCODE`, `AGENT` and `OPENCODE_PID` are set in the whole
    /// 1.x process (see the module comment), so the person's own terminal
    /// carries them too; `AI_AGENT` is a cross-vendor name any tool or person
    /// may export. None of them is evidence of an agent on its own.
    #[test]
    fn the_names_an_ordinary_terminal_also_carries_are_not_agents() {
        assert_eq!(
            running_under(with(&[
                "OPENCODE",
                "AGENT",
                "OPENCODE_PID",
                "OPENCODE_TERMINAL",
                "AI_AGENT",
                "TERM_PROGRAM",
            ])),
            None
        );
    }

    /// Every entry is a distinct, well-formed name that [`running_under`]
    /// reports on its own, and every entry declared in this file has a doc
    /// comment (where the source is cited) on the line above its constant. A
    /// duplicate, an empty or lower-case name, a marker the lookup cannot find,
    /// or an uncited one fails it.
    #[test]
    fn every_listed_marker_is_distinct_recognised_and_documented() {
        let mut seen = std::collections::HashSet::new();
        for name in AGENT_MARKERS {
            assert!(seen.insert(name), "{name} is listed twice");
            assert!(
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "{name:?} is not an upper-case environment name"
            );
            assert_eq!(
                running_under(|n| (n == name).then(|| "1".into())),
                Some(name),
                "{name} is not recognised on its own"
            );
        }
        let source = include_str!("agent_env.rs");
        let lines: Vec<&str> = source.lines().collect();
        let mut declared_here = 0;
        for (i, line) in lines.iter().enumerate() {
            let line = line.trim();
            let Some(rest) = line.strip_prefix("pub const ") else {
                continue;
            };
            let Some((_, value)) = rest.split_once(": &str = \"") else {
                continue;
            };
            let Some(value) = value.strip_suffix("\";") else {
                continue;
            };
            if !AGENT_MARKERS.contains(&value) {
                continue;
            }
            declared_here += 1;
            assert!(
                i > 0 && lines[i - 1].trim_start().starts_with("///"),
                "{value} has no doc comment citing its source"
            );
        }
        assert!(declared_here > 0, "the scan found no marker declarations");
    }

    #[test]
    fn an_empty_environment_or_an_empty_value_is_not_an_agent() {
        assert_eq!(running_under(|_| None), None);
        assert_eq!(running_under(|_| Some(String::new())), None);
        assert_eq!(running_under(with(&["PATH", "HOME"])), None);
    }
}
