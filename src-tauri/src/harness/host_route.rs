// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which of Waylode's own commands are marked as its own, and for whom.
//!
//! Manvi refuses most of the git plumbing Waylode lands, stashes and restores
//! with, because an agent that types it goes around every check. A request that
//! carries a [`Mark`] says the command is one Waylode built and is about to run,
//! and Manvi then judges it against a closed list of its own.
//!
//! A mark is worth no more than the way it is made, so there is one way per
//! route and each needs something only that route has:
//!
//! * the desktop app's buttons, an `AppAction`, which only `crate::commands` can
//!   make, and which a build without the app does not have;
//! * an MCP tool, a [`ToolRoute`], which does not exist for a request that asked
//!   to force anything, and marks only an [`AgentSafe`] command;
//! * Claude Code's worktree hook, a [`HookRoute`], which marks as little;
//! * the `waylode-worktree` command line making a worktree, a
//!   [`CommandLineRoute`], which marks what `waylode_worktree_create` does.
//!
//! [`TOOLS`] is the whole list for MCP: to stop marking a tool, delete its line.
//! Everything not on a route is judged as an agent's own command line is. That
//! includes phones, runners, the scheduler and Manvi's steward.

use super::host_command::{GateArgv, HostCommand};
use super::policy::PolicyVerdict;
use super::removal::IdleWorktree;
#[cfg(feature = "gui")]
use crate::commands::AppAction;
use crate::engine::worktree_hooks::HookCaller;
use crate::engine::worktree_tool::CommandLineCreate;
use crate::hooks::worktree::HookCreate;

/// What a refusal adds when the request asked to force something.
pub(crate) const FORCE_IN_APP: &str =
    "Forcing this skips a check for unsaved work, so only a person may do it. It can be done in \
     the Waylode app.";

/// The answer to an agent that asks to undo a whole operation, which moves and
/// deletes branches it did not name. Waylode's own, so it needs no Manvi.
pub(crate) const UNDO_IN_APP: &str =
    "Undoing a whole operation moves every branch and tag back and deletes the ones made since, so \
     only a person may do it. Nothing was changed. It can be done in the Waylode app: open Graph, \
     then HEAD moves, then Agent ops.";

/// Permission to tell Manvi that a command is Waylode's own. Its fields are
/// private and nothing outside this module builds one.
#[derive(Debug)]
pub(crate) struct Mark<'a> {
    argv: Vec<&'a str>,
    route: &'static str,
}

impl Mark<'_> {
    /// The words, program first, as they are sent.
    pub(super) fn argv(&self) -> &[&str] {
        &self.argv
    }

    /// The route's name, for the ledger.
    pub(super) fn route(&self) -> &'static str {
        self.route
    }
}

/// A command that skips no check for unsaved or unmerged work, or that shows
/// what it was checked against ([`super::removal`]). The only kind of command a
/// route an agent can reach may mark.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AgentSafe<'a>(&'a HostCommand);

impl<'a> AgentSafe<'a> {
    pub(crate) fn of(command: &'a HostCommand) -> Option<Self> {
        (command.vouched() && !command.forces_unbacked()).then_some(Self(command))
    }
}

/// The MCP tools whose commands are marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum McpTool {
    WorktreeCreate,
    WorktreeSwitch,
    KickoffAgent,
    WorktreePrune,
    WorktreeMerge,
    WorktreeMergeBatch,
    LandProposals,
    ResolveConflicts,
    CheckpointRestore,
    AgentHandoff,
}

/// What landing a branch runs: the merge itself, the checkout that follows it,
/// and the scratch worktree the candidate is checked in.
const LANDING: &[&str] = &[
    "merge-tree *",
    "hash-object -w --stdin",
    "mktree -z",
    "commit-tree",
    "hook list",
    "update-index -q --refresh",
    "read-tree -m -u",
    "read-tree --reset -u",
    "update-ref",
    "update-ref --no-deref HEAD",
    "worktree add *",
    "worktree remove",
    "worktree remove --force",
];

const CREATING: &[&str] = &[
    "worktree add *",
    "worktree lock *",
    "sparse-checkout init --cone",
    "sparse-checkout set --cone --",
    "worktree remove",
    "worktree remove --force",
];

/// Each marked tool, its name, and how the commands it may mark begin. An entry
/// is every literal word before the first value; `*` allows more of them. A tool
/// that is not here, or a command its line does not list, is not marked.
const TOOLS: &[(McpTool, &str, &[&str])] = &[
    (McpTool::WorktreeCreate, "waylode_worktree_create", CREATING),
    (McpTool::WorktreeSwitch, "waylode_worktree_switch", CREATING),
    (McpTool::KickoffAgent, "waylode_kickoff_agent", CREATING),
    (
        McpTool::WorktreePrune,
        "waylode_worktree_prune",
        &["worktree remove", "update-ref"],
    ),
    (McpTool::WorktreeMerge, "waylode_worktree_merge", LANDING),
    (
        McpTool::WorktreeMergeBatch,
        "waylode_worktree_merge_batch",
        LANDING,
    ),
    (
        McpTool::LandProposals,
        "waylode_land_proposals",
        &[
            "merge-tree *",
            "commit-tree",
            "hook list",
            "update-index -q --refresh",
            "read-tree -m -u",
            "read-tree --reset -u",
            "update-ref",
            "update-ref -d",
            "update-ref --no-deref HEAD",
            "worktree add *",
            "worktree remove --force",
        ],
    ),
    (
        McpTool::ResolveConflicts,
        "waylode_resolve_conflicts",
        &["hash-object -w *", "update-index -z --index-info"],
    ),
    (
        McpTool::CheckpointRestore,
        "waylode_checkpoint_restore",
        &["read-tree --reset -u"],
    ),
    (
        McpTool::AgentHandoff,
        "waylode_agent_handoff",
        &["update-ref"],
    ),
];

/// Whether a command that opens with `opening` is the one `entry` names.
fn opens_with(opening: &[&'static str], entry: &str) -> bool {
    let mut words = entry.split(' ').peekable();
    let mut at = 0;
    while let Some(word) = words.next() {
        if word == "*" && words.peek().is_none() {
            return true;
        }
        if opening.get(at) != Some(&word) {
            return false;
        }
        at += 1;
    }
    at == opening.len()
}

/// The desktop app acting on a click. Everything it builds may be marked: what
/// may be forced is asked of the person before the command exists.
#[cfg(feature = "gui")]
fn mark_app<'a>(_: AppAction, command: &'a HostCommand) -> Option<Mark<'a>> {
    command.vouched().then(|| Mark {
        argv: command.words(),
        route: "app",
    })
}

/// One MCP request, by a tool on the list, that asked to force nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ToolRoute(McpTool);

impl ToolRoute {
    /// `None` when the caller asked to force: there is no value of this type
    /// for such a request, so nothing it runs can be marked.
    pub(crate) fn unless_forced(tool: McpTool, force: bool) -> Option<Self> {
        (!force).then_some(Self(tool))
    }

    pub(crate) fn mark(self, command: AgentSafe<'_>) -> Option<Mark<'_>> {
        let (_, name, commands) = TOOLS.iter().find(|(tool, ..)| *tool == self.0)?;
        commands
            .iter()
            .any(|entry| opens_with(command.0.opening(), entry))
            .then(|| Mark {
                argv: command.0.words(),
                route: name,
            })
    }
}

/// Claude Code asking for a worktree through its `WorktreeCreate` hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HookRoute(HookCreate);

impl HookRoute {
    pub(crate) fn new(hook: HookCreate) -> Self {
        Self(hook)
    }

    pub(crate) fn mark(self, command: AgentSafe<'_>) -> Option<Mark<'_>> {
        ["worktree add *", "worktree remove"]
            .iter()
            .any(|entry| opens_with(command.0.opening(), entry))
            .then(|| Mark {
                argv: command.0.words(),
                route: "claude worktree hook",
            })
    }
}

/// The `waylode-worktree` command line making a worktree. An agent can run that
/// tool, so this marks exactly what `waylode_worktree_create` marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CommandLineRoute(CommandLineCreate);

impl CommandLineRoute {
    pub(crate) fn new(create: CommandLineCreate) -> Self {
        Self(create)
    }

    pub(crate) fn mark(self, command: AgentSafe<'_>) -> Option<Mark<'_>> {
        CREATING
            .iter()
            .any(|entry| opens_with(command.0.opening(), entry))
            .then(|| Mark {
                argv: command.0.words(),
                route: "waylode-worktree",
            })
    }
}

/// Judges the unforced removal of a worktree a timer may take back. `idle` is
/// the reason, and only its own method builds `remove`.
pub(super) fn guard_idle(
    _idle: &IdleWorktree,
    repo_path: &str,
    remove: &HostCommand,
) -> Result<PolicyVerdict, String> {
    let mark = AgentSafe::of(remove).map(|safe| Mark {
        argv: safe.0.words(),
        route: "idle worktree",
    });
    super::judge_marked(
        repo_path,
        repo_path,
        &remove.line().full(),
        &[],
        mark.as_ref(),
    )
    .and_then(super::gated)
}

/// How one request's commands are judged, handed down to whatever runs them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum HostRoute {
    /// Judged as an agent's own command line is.
    #[default]
    Unmarked,
    #[cfg(feature = "gui")]
    App(AppAction),
    Tool(ToolRoute),
    /// A listed tool asked for what only a person may do, such as forcing:
    /// judged unmarked, and a refusal adds these words.
    PersonsOwn(&'static str),
    Hook(HookRoute),
    CommandLine(CommandLineRoute),
}

impl HostRoute {
    pub(crate) fn tool(tool: McpTool, force: bool) -> Self {
        ToolRoute::unless_forced(tool, force).map_or(Self::PersonsOwn(FORCE_IN_APP), Self::Tool)
    }

    fn mark<'a>(self, argv: &GateArgv<'a>) -> Option<Mark<'a>> {
        let command = argv.host()?;
        match self {
            Self::Unmarked | Self::PersonsOwn(_) => None,
            #[cfg(feature = "gui")]
            Self::App(action) => mark_app(action, command),
            Self::Tool(route) => route.mark(AgentSafe::of(command)?),
            Self::Hook(route) => route.mark(AgentSafe::of(command)?),
            Self::CommandLine(route) => route.mark(AgentSafe::of(command)?),
        }
    }

    /// For whom worktree hooks are asked for on this route. The app's own buttons
    /// are a person's; everything else is, or may be, an agent's.
    pub(crate) fn hook_caller(self) -> HookCaller {
        match self {
            #[cfg(feature = "gui")]
            Self::App(_) => HookCaller::Person,
            Self::Unmarked
            | Self::Tool(_)
            | Self::PersonsOwn(_)
            | Self::Hook(_)
            | Self::CommandLine(_) => HookCaller::Agent,
        }
    }

    /// Whether this route marks `argv`.
    #[cfg(test)]
    pub(crate) fn marks(self, argv: &GateArgv<'_>) -> bool {
        self.mark(argv).is_some()
    }

    /// Judges and records `argv`, marked when this route may mark it. `Err` only
    /// when there is no checkout to judge it under, as for
    /// [`super::judge_command`].
    pub(crate) fn judge(
        self,
        repo_path: &str,
        argv: &GateArgv<'_>,
    ) -> Result<PolicyVerdict, String> {
        let verdict = super::judge_marked(
            repo_path,
            argv.root(repo_path)?,
            &argv.full(),
            &[],
            self.mark(argv).as_ref(),
        )?;
        #[cfg(test)]
        if !verdict.blocks() {
            super::same_folder::allowed(&argv.full()[1..]);
        }
        Ok(verdict)
    }

    /// [`super::guard_argv`] on this route.
    pub(crate) fn guard(
        self,
        repo_path: &str,
        argv: &GateArgv<'_>,
    ) -> Result<PolicyVerdict, String> {
        let mark = self.mark(argv);
        let verdict = super::judge_marked(
            repo_path,
            argv.root(repo_path)?,
            &argv.full(),
            &[],
            mark.as_ref(),
        )?;
        #[cfg(test)]
        if !verdict.blocks() {
            super::same_folder::allowed(&argv.full()[1..]);
            if argv.host().is_some() {
                super::same_folder::judged(&argv.full()[1..], argv.root(repo_path)?);
            }
        }
        let off_the_allowlist = verdict.blocks() && verdict.rule == "command.not_allowed";
        let refused = verdict.blocks();
        super::gated(verdict).map_err(|refusal| {
            if let (true, Self::PersonsOwn(who_may)) = (refused, self) {
                format!("{refusal}\n{who_may}")
            } else if mark.is_some() && off_the_allowlist {
                format!(
                    "{refusal}\nWaylode runs this command itself, but the allowlist in force here \
                     (Manvi's or your organization's) does not include it. Whoever keeps that \
                     list can add it."
                )
            } else {
                refusal
            }
        })
    }
}

/// The app's route for a test outside the command layer. A build without the
/// desktop app has no such route.
#[cfg(test)]
pub(crate) fn app_route_for_tests() -> HostRoute {
    #[cfg(feature = "gui")]
    {
        crate::commands::test_app_route()
    }
    #[cfg(not(feature = "gui"))]
    {
        HostRoute::Unmarked
    }
}

#[cfg(test)]
#[path = "host_route_tests.rs"]
pub(crate) mod tests;
