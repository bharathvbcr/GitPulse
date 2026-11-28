//! The environment variables that say a process runs under an agent.
//!
//! One owner for the names, so the places that strip them from a child and the
//! places that ask "is this process an agent's?" read the same list. Only
//! markers this repository already depends on are here: Claude Code's own
//! recursion markers, the one Antigravity editor variable the hook reads, and
//! the identity Waylode itself sets on the sessions it launches. A marker
//! that is absent proves nothing (an agent can clear its environment), so
//! [`running_under`] is a speed bump for a person at a shell, not a boundary.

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

/// What a child must not inherit from a Claude Code parent, or it believes it
/// is nested in that session.
pub const CLAUDE_CODE_ENV: [&str; 3] = [CLAUDE_CODE, CLAUDE_CODE_ENTRYPOINT, CLAUDE_CODE_SSE_PORT];

/// Every marker [`running_under`] looks for.
const AGENT_MARKERS: [&str; 10] = [
    CLAUDE_CODE,
    CLAUDE_CODE_ENTRYPOINT,
    CLAUDE_CODE_SSE_PORT,
    ANTIGRAVITY_EDITOR_APP_ROOT,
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
    fn an_empty_environment_or_an_empty_value_is_not_an_agent() {
        assert_eq!(running_under(|_| None), None);
        assert_eq!(running_under(|_| Some(String::new())), None);
        assert_eq!(running_under(with(&["PATH", "HOME"])), None);
    }
}
