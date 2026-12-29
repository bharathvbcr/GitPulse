// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether an agent may start another one in the permission mode it asks for:
//! by a kickoff (`waylode_kickoff_agent`) or in a child terminal
//! (`waylode_terminal_spawn`).
//!
//! By default a start that gives the new agent more than its caller has is
//! refused. Where the person set `agent_starts.hold_to_caller` to `false` in
//! `tools.json` ([`crate::tool_config::AgentStartSettings`]) nothing is refused,
//! and such a start is only told to them. A caller whose mode Waylode does not
//! know counts as `ask` for both.
//!
//! The caller's mode is the one Waylode started it with; a change made later
//! inside the agent's own program is not seen.

use crate::delegation::{allows_more, DelegateBackend, MODES};
use serde::Serialize;

/// Starts every refusal, so a caller can tell one from a failure.
pub const DENIED: &str = "kickoff_permission_denied";

/// Tells the page that an agent started one that may do more than it can. The
/// payload is [`Beyond`]; `installAgentKickoffRequests` listens.
pub const BEYOND_CALLER_EVENT: &str = "agent-start-beyond-caller";

/// What an agent that Waylode cannot identify, or whose mode it never recorded,
/// counts as. In `ask` the new agent has to ask the person before it acts, so it
/// gains nothing the person did not allow.
const UNKNOWN_CALLER_MODE: &str = "ask";

/// The most a Mavi thread counts as. A thread is named by an id its agent
/// passes on, which is no credential, so it never vouches for more than this.
const THREAD_CALLER_LIMIT: &str = "edit";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Kind {
    #[default]
    Unidentified,
    Session,
    Thread,
}

/// Who asks for a start, as far as Waylode can tell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caller {
    kind: Kind,
    agent: Option<String>,
    mode: Option<String>,
}

impl Caller {
    /// A terminal session whose token was checked. `mode` is the one it was
    /// started with, if Waylode chose one.
    pub fn session(agent: impl Into<String>, mode: Option<String>) -> Self {
        Self {
            kind: Kind::Session,
            agent: Some(agent.into()),
            mode,
        }
    }

    /// A live Mavi thread, by the id its agent gave.
    pub fn thread(agent: impl Into<String>, mode: &str) -> Self {
        let mode = if rank(mode) > rank(THREAD_CALLER_LIMIT) {
            THREAD_CALLER_LIMIT
        } else {
            mode
        };
        Self {
            kind: Kind::Thread,
            agent: Some(agent.into()),
            mode: Some(mode.to_owned()),
        }
    }

    pub fn is_thread(&self) -> bool {
        self.kind == Kind::Thread
    }

    fn limit(&self) -> &str {
        self.mode.as_deref().unwrap_or(UNKNOWN_CALLER_MODE)
    }

    fn named(&self) -> String {
        match (self.kind, self.mode.as_deref()) {
            (Kind::Unidentified, _) => {
                format!("an agent Waylode cannot identify, which counts as '{UNKNOWN_CALLER_MODE}',")
            }
            (Kind::Session, None) => format!(
                "a session with no recorded permission mode, which counts as '{UNKNOWN_CALLER_MODE}',"
            ),
            (Kind::Session, Some(mode)) => format!("a session in '{mode}'"),
            (Kind::Thread, _) => format!("this thread, which counts as '{}',", self.limit()),
        }
    }
}

/// A start that gives the new agent more than its caller has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Beyond {
    /// What the caller has, or counts as when `caller_known` is false.
    pub caller_mode: String,
    /// Whether Waylode knows which mode the caller has.
    pub caller_known: bool,
    pub agent: String,
    pub mode: String,
}

impl Beyond {
    /// What the agent that asked is told.
    pub fn warning(&self) -> String {
        if !self.caller_known {
            return format!(
                "{} was started in '{}'. Waylode does not know its caller's permission mode, which counts as '{}', and the person was told.",
                self.agent, self.mode, self.caller_mode
            );
        }
        format!(
            "{} was started in '{}', which can do more than the '{}' its caller has.",
            self.agent, self.mode, self.caller_mode
        )
    }
}

/// The mode a start goes ahead in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub mode: String,
    /// Set when the new agent may do more than its caller has or counts as.
    pub beyond: Option<Beyond>,
}

/// Least authority first. What a mode allows differs between programs, so
/// across two of them this order is approximate.
fn rank(mode: &str) -> Option<usize> {
    MODES.iter().position(|known| *known == mode)
}

fn backend(agent: &str) -> Option<DelegateBackend> {
    match agent {
        "claude" => Some(DelegateBackend::Claude),
        "codex" => Some(DelegateBackend::Codex),
        _ => None,
    }
}

/// Whether `child_agent` in `child_mode` may do more than `caller_agent` in
/// `caller_mode`: by the order of the modes, or, for the same program, by what
/// each mode allows it. A mode nobody knows is taken for more.
pub fn beyond(
    caller_agent: Option<&str>,
    caller_mode: &str,
    child_agent: &str,
    child_mode: &str,
) -> bool {
    let (Some(child), Some(caller)) = (rank(child_mode), rank(caller_mode)) else {
        return true;
    };
    child > caller
        || (caller_agent == Some(child_agent)
            && backend(child_agent)
                .is_some_and(|backend| allows_more(backend, child_mode, caller_mode)))
}

/// The most `child_agent` may have without doing more than any of `limits`,
/// each an agent in a mode. Never bypass, which no agent may start another in.
pub fn largest_within(child_agent: &str, limits: &[(Option<&str>, &str)]) -> &'static str {
    MODES
        .into_iter()
        .rev()
        .filter(|mode| *mode != "bypass")
        .find(|mode| {
            limits
                .iter()
                .all(|(agent, limit)| !beyond(*agent, limit, child_agent, mode))
        })
        .unwrap_or("inspect")
}

/// What `caller` starting `agent` in `mode` amounts to, when what the caller has,
/// or counts as, allows less.
pub fn compare(caller: &Caller, agent: &str, mode: &str) -> Option<Beyond> {
    let caller_mode = caller.limit();
    beyond(caller.agent.as_deref(), caller_mode, agent, mode).then(|| Beyond {
        caller_mode: caller_mode.to_owned(),
        caller_known: caller.mode.is_some(),
        agent: agent.to_owned(),
        mode: mode.to_owned(),
    })
}

/// The mode `agent` starts in when `caller` asked for `requested`, `default`
/// being what it gets when nothing is asked for.
///
/// Without `hold` that is exactly what was asked for. With it, more than the
/// caller has is refused, not lowered, so that the caller is not left believing
/// it got what it asked for; a start that names no mode gets the most it may
/// have, up to `default`.
pub fn resolve(
    requested: Option<&str>,
    default: &str,
    agent: &str,
    caller: &Caller,
    hold: bool,
) -> Result<Decision, String> {
    if !hold {
        let mode = requested.unwrap_or(default);
        return Ok(Decision {
            mode: mode.to_owned(),
            beyond: compare(caller, agent, mode),
        });
    }
    let limit = (caller.agent.as_deref(), caller.limit());
    let mode = match requested {
        Some(mode) if beyond(limit.0, limit.1, agent, mode) => {
            return Err(format!(
                "{DENIED}: {} may start {agent} in '{}' at most, not in '{mode}'. Agents are held to the permissions of the agent that starts them; the person can change that (Settings, Agents)",
                caller.named(),
                largest_within(agent, &[limit]),
            ));
        }
        Some(mode) => mode,
        None => largest_within(agent, &[limit, (Some(agent), default)]),
    };
    Ok(Decision {
        mode: mode.to_owned(),
        beyond: None,
    })
}

/// Refuses a Mavi thread that may not start agents: its spawns go by the same
/// switch as its delegated threads while agents are held to their caller.
pub fn refuse_thread_without_delegation(caller: &Caller, hold: bool) -> Result<(), String> {
    if hold && caller.is_thread() && !crate::tool_config::agents_may_delegate() {
        return Err(format!(
            "{DENIED}: a thread's agent may start other agents only while the person lets agents start other agent threads (Settings, Agents)"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(agent: &str, mode: &str) -> Caller {
        Caller::session(agent, Some(mode.to_owned()))
    }

    #[test]
    fn off_starts_what_was_asked_for_and_says_when_it_is_more() {
        for requested in [None, Some("preapproved")] {
            let got = resolve(
                requested,
                "edit",
                "claude",
                &session("claude", "inspect"),
                false,
            )
            .expect("nothing is refused");
            assert_eq!(got.mode, requested.unwrap_or("edit"));
            let beyond = got.beyond.expect("more than plan mode");
            assert_eq!(beyond.caller_mode, "inspect");
            assert!(beyond.caller_known);
            assert!(beyond.warning().contains(&got.mode));
        }
        // No more than the caller says nothing.
        for caller in [session("claude", "edit"), session("claude", "bypass")] {
            let got = resolve(Some("edit"), "edit", "claude", &caller, false).unwrap();
            assert_eq!(
                (got.mode.as_str(), got.beyond),
                ("edit", None),
                "{caller:?}"
            );
        }
    }

    #[test]
    fn off_a_caller_whose_mode_is_not_known_starts_what_it_asked_for_and_the_person_is_told() {
        for caller in [Caller::default(), Caller::session("shell", None)] {
            for requested in [None, Some("edit"), Some("preapproved")] {
                let got = resolve(requested, "edit", "claude", &caller, false)
                    .expect("nothing is refused");
                assert_eq!(got.mode, requested.unwrap_or("edit"), "{caller:?}");
                let beyond = got.beyond.expect("more than ask");
                assert_eq!(beyond.caller_mode, UNKNOWN_CALLER_MODE);
                assert!(!beyond.caller_known, "{caller:?}");
                assert!(beyond.warning().contains("does not know"), "{beyond:?}");
            }
            for requested in ["inspect", "ask"] {
                let got = resolve(Some(requested), "edit", "claude", &caller, false).unwrap();
                assert_eq!((got.mode.as_str(), got.beyond), (requested, None));
            }
        }
    }

    /// What is told while agents are not held is what is refused while they are.
    #[test]
    fn the_person_is_told_of_exactly_the_starts_that_holding_would_refuse() {
        for caller in [
            Caller::default(),
            Caller::session("shell", None),
            session("claude", "inspect"),
            session("codex", "edit"),
            session("claude", "bypass"),
            Caller::thread("claude", "bypass"),
        ] {
            for mode in MODES {
                let told = resolve(Some(mode), "edit", "claude", &caller, false)
                    .expect("nothing is refused")
                    .beyond
                    .is_some();
                let refused = resolve(Some(mode), "edit", "claude", &caller, true).is_err();
                assert_eq!(told, refused, "{caller:?} {mode}");
            }
        }
    }

    #[test]
    fn on_refuses_an_explicit_larger_mode_and_names_the_largest_allowed() {
        for (caller, requested, largest) in [
            (session("claude", "inspect"), "ask", "'inspect'"),
            (session("claude", "ask"), "preapproved", "'ask'"),
            (session("claude", "edit"), "auto_review", "'edit'"),
            // Nobody it can name, and nobody whose mode it knows, count as ask.
            (Caller::default(), "edit", "'ask'"),
            (Caller::session("shell", None), "edit", "'ask'"),
            // A thread is an id, not a credential.
            (Caller::thread("claude", "bypass"), "preapproved", "'edit'"),
        ] {
            let why = resolve(Some(requested), "edit", "claude", &caller, true).unwrap_err();
            assert!(why.starts_with(DENIED), "{why}");
            assert!(
                why.contains(&format!("in {largest} at most, not in '{requested}'")),
                "{caller:?}: {why}"
            );
        }
        for (caller, requested) in [
            (session("claude", "edit"), "edit"),
            (session("claude", "preapproved"), "preapproved"),
            (session("codex", "bypass"), "preapproved"),
            (Caller::default(), "ask"),
        ] {
            let got = resolve(Some(requested), "edit", "claude", &caller, true).unwrap();
            assert_eq!(got.mode, requested, "{caller:?}");
        }
    }

    #[test]
    fn on_gives_a_start_that_names_no_mode_the_most_it_may_have_up_to_the_default() {
        for (caller, default, mode) in [
            (session("claude", "inspect"), "edit", "inspect"),
            (session("claude", "ask"), "edit", "ask"),
            (session("claude", "bypass"), "edit", "edit"),
            (session("claude", "edit"), "ask", "ask"),
            (Caller::default(), "edit", "ask"),
            (Caller::thread("codex", "auto_review"), "edit", "edit"),
        ] {
            let got = resolve(None, default, "claude", &caller, true).unwrap();
            assert_eq!(got.mode, mode, "{caller:?}");
        }
    }

    /// The order of the modes is not the whole story for one program: Claude
    /// Code's pre-approved mode refuses the edits its edit mode accepts.
    #[test]
    fn the_same_program_is_also_compared_by_what_its_modes_allow() {
        assert!(beyond(Some("claude"), "preapproved", "claude", "edit"));
        assert!(!beyond(Some("claude"), "preapproved", "codex", "edit"));
        for mode in MODES {
            assert!(!beyond(Some("claude"), mode, "claude", mode), "{mode}");
            assert!(!beyond(Some("codex"), mode, "codex", mode), "{mode}");
        }
        assert!(beyond(None, "edit", "claude", "no such mode"));
    }
}
