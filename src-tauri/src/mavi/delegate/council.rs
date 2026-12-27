// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What DevCouncil's parts say about a delegation: the launch gate and the
//! overlap with other work before it starts, a brief from the code index, the
//! file claims while it runs, what it changed and reaches afterwards, and its
//! entry on the Work board.
//!
//! Only the launch gate can refuse. Everything else is best effort, and says so
//! when it could not answer: a missing index is "impact unknown", never "no
//! impact".

use crate::delegation::{
    bounded, DelegateBackend, Delegation, DelegationOutcome, DelegationOverlap, DelegationRecord,
    DelegationRecordState, DelegationScope,
};
use crate::ipc_error::CommandError;
use crate::workbench::{intake, process_birth, WorkbenchError, WorkbenchState};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Files listed of what a delegation changed.
const MAX_CHANGED: usize = 200;
/// Affected tests listed.
const MAX_TESTS: usize = 50;
/// How many of a delegation's files are looked up in the index for overlaps, and how
/// many of the names in its task.
const MAX_LOOKUPS: usize = 6;
/// Ends a symbol that only looks like one ([`Judged::symbols`]). No symbol has it.
const GUESSED: char = '?';
/// The kinds of the index that declare something code can name.
const DECLARED: [&str; 9] = [
    "Class",
    "Struct",
    "Enum",
    "Interface",
    "Trait",
    "Function",
    "Method",
    "Variable",
    "Macro",
];
const BRIEF_TOKENS: u32 = 1500;
const MAX_BRIEF_BYTES: usize = 6_000;
/// How much of the task the index is asked about.
const MAX_QUERY_CHARS: usize = 1_000;

/// A delegation, before it is accepted.
#[derive(Debug, Clone)]
pub(crate) struct ScopeAsk {
    pub repo_root: String,
    pub branch: String,
    pub title: String,
    pub task: String,
    pub files: Vec<String>,
    /// Whether it may change files. One that only reads passes no launch gate.
    pub edits: bool,
    pub reviews: bool,
    pub force: bool,
    /// The conversation of the thread that asks. What it claimed itself is not in
    /// the way of what it delegates.
    pub session: Option<String>,
    pub siblings: Vec<Sibling>,
}

/// An unfinished delegation of the same parent.
#[derive(Debug, Clone)]
pub(crate) struct Sibling {
    pub id: String,
    pub title: String,
    pub files: Vec<String>,
    pub symbols: Vec<String>,
    /// Whether it may change files.
    pub edits: bool,
}

/// An accepted delegation's scope.
#[derive(Debug, Clone, Default)]
pub(crate) struct Judged {
    pub scope: DelegationScope,
    /// The symbols its task names, where nothing names a file. They are all that is
    /// known of what it will touch, so they are claimed in place of files. One that is
    /// only a word of the task that looks like code, as "TypeScript" does, ends in
    /// [`GUESSED`]: it is compared with the siblings', and never claimed.
    pub symbols: Vec<String>,
}

/// Who holds file claims, where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lane {
    pub id: String,
    pub worktree: String,
    pub branch: String,
    pub files: Vec<String>,
    /// Claimed only where no file is known: beside a file they would narrow its claim
    /// to these symbols, and they are read from prose. Those only [`GUESSED`] are not
    /// claimed at all.
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct RunAsk {
    pub delegation: Delegation,
    /// The board item the asker named.
    pub task_id: Option<String>,
    pub session: String,
    pub process_id: Option<u32>,
}

/// An open run on the Work board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunTicket {
    pub run_id: String,
    pub owner: String,
    pub session: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    Completed,
    Failed,
    Stopped,
}

pub(crate) trait Council: Send + Sync {
    /// Judges a delegation before it is accepted. `Err` is a refusal, in words
    /// for the asker. One the asker may go over with `force` is typed
    /// `PreflightBlocked`: that is what the page offers "Delegate anyway" for.
    fn scope(&self, ask: &ScopeAsk) -> Result<Judged, CommandError>;
    /// What the code index has for a task, or one line saying it has nothing.
    fn brief(&self, worktree: &Path, task: &str) -> String;
    fn claim(&self, lane: &Lane) -> Result<(), String>;
    fn release(&self, lane: &Lane);
    /// What changed in `worktree` since `base`, and what that reaches.
    fn outcome(&self, worktree: &Path, base: &str) -> DelegationOutcome;
    /// Puts a running delegation on the Work board.
    fn record_start(&self, ask: &RunAsk) -> (DelegationRecord, Option<RunTicket>);
    fn record_finish(&self, ticket: RunTicket, ending: Ending) -> Result<(), String>;
}

type Announce = Box<dyn Fn(&Value) + Send + Sync>;

/// The app's own [`Council`].
pub(crate) struct DevCouncil {
    /// None where the app has no Work board.
    board: Option<WorkbenchState>,
    /// Tells the page the board changed.
    announce: Announce,
}

impl DevCouncil {
    pub(crate) fn new(board: Option<WorkbenchState>, announce: Announce) -> Self {
        Self { board, announce }
    }
}

impl Council for DevCouncil {
    fn scope(&self, ask: &ScopeAsk) -> Result<Judged, CommandError> {
        let mut symbols = Vec::new();
        let mut scope = DelegationScope {
            files: ask.files.clone(),
            ..Default::default()
        };
        if ask.edits {
            symbols = pass_gate(ask, &mut scope)?;
        }
        match uncommitted(Path::new(&ask.repo_root)) {
            Ok(files) if files.is_empty() => {}
            Ok(files) => scope.warnings.push(format!(
                "This thread's worktree has {} uncommitted {}. The delegated thread starts from the last commit, without them.",
                files.len(),
                if files.len() == 1 { "file" } else { "files" }
            )),
            Err(why) => scope.warnings.push(format!(
                "It could not be read whether this thread has uncommitted changes, which the delegated thread would not see: {why}"
            )),
        }
        // A reviewer reads one commit. It meets nobody's edits.
        if !ask.reviews {
            compare(&mut scope, &symbols, ask.edits, &ask.siblings);
            reach(ask, &mut scope);
        } else {
            scope.reason = Some("A review covers one commit.".to_owned());
        }
        Ok(Judged { scope, symbols })
    }

    fn brief(&self, worktree: &Path, task: &str) -> String {
        let query: String = task.chars().take(MAX_QUERY_CHARS).collect();
        let pack = crate::codeintel::ask_evidence_with(
            &worktree.to_string_lossy(),
            &query,
            Some(BRIEF_TOKENS),
            None,
            &[],
            &[],
            true,
        );
        if !pack.available {
            return format!(
                "No code index was read for this task: {}",
                pack.reason.as_deref().unwrap_or("no reason was given.")
            );
        }
        let mut lines = Vec::new();
        for file in &pack.files {
            let symbols: Vec<String> = file
                .units
                .iter()
                .take(6)
                .map(|unit| {
                    format!(
                        "{} (line {})",
                        unit.hit.symbol_name, unit.hit.span_start_line
                    )
                })
                .collect();
            lines.push(match symbols.is_empty() {
                true => format!("- {}", file.file_path),
                false => format!("- {}: {}", file.file_path, symbols.join(", ")),
            });
        }
        if lines.is_empty() {
            return "The code index has nothing that matches this task.".to_owned();
        }
        let mut out =
            "Where the code index would look first. A starting point, not a limit:\n".to_owned();
        out.push_str(&lines.join("\n"));
        let tests: Vec<&str> = pack
            .related_tests
            .items
            .iter()
            .take(8)
            .map(|test| test.path.as_str())
            .collect();
        if !tests.is_empty() {
            out.push_str(&format!("\nRelated tests: {}", tests.join(", ")));
        }
        if pack.truncated || pack.walk_incomplete.is_some() {
            out.push_str("\nThe list is not complete.");
        }
        bounded(&out, MAX_BRIEF_BYTES).0
    }

    fn claim(&self, lane: &Lane) -> Result<(), String> {
        let symbols: Vec<String> = match lane.files.is_empty() {
            true => lane
                .symbols
                .iter()
                .filter(|symbol| !symbol.ends_with(GUESSED))
                .cloned()
                .collect(),
            false => Vec::new(),
        };
        if lane.files.is_empty() && symbols.is_empty() {
            return Ok(());
        }
        let worktree = Path::new(&lane.worktree);
        // An untrusted repository gets no claim files under its `.git`.
        if !crate::insights::claims::admitted(worktree)? {
            return Err("this repository is not trusted.".to_owned());
        }
        let common = crate::engine::git_cli::resolve_git_common_dir(worktree)
            .map_err(CommandError::into_message)?;
        crate::insights::claims::declare(
            &common,
            &lane.id,
            &lane.worktree,
            &lane.files,
            crate::insights::claims::now_ms(),
        )?;
        // Owned by this app's process, so that nothing holds the files once it is gone,
        // however it ended.
        crate::engine::agent_bus::register_or_update_lane_with_owner(
            &lane.worktree,
            &holder(lane),
            &lane.branch,
            Some(&lane.worktree),
            &[],
            &lane.files,
            &symbols,
            Some(std::process::id()),
            None,
            None,
        )
        .map(drop)
        .map_err(CommandError::into_message)
    }

    fn release(&self, lane: &Lane) {
        let holder = holder(lane);
        let files = crate::insights::claims::release_file_claims(
            Path::new(&lane.worktree),
            &[&lane.id, &holder],
            &lane.files,
            crate::insights::claims::now_ms(),
        );
        let bus = crate::engine::agent_bus::release_lane(&lane.worktree, &holder)
            .map_err(CommandError::into_message);
        for why in [files.err(), bus.err()].into_iter().flatten() {
            log::warn!(target: "mavi", "the claims of {} were not released: {why}", lane.id);
        }
    }

    fn outcome(&self, worktree: &Path, base: &str) -> DelegationOutcome {
        let facts = match git_facts(worktree, base) {
            Ok(facts) => facts,
            Err(why) => {
                return DelegationOutcome {
                    impact_reason: Some(format!("its worktree could not be read: {why}")),
                    run_full_suite: true,
                    ..Default::default()
                }
            }
        };
        let mut outcome = DelegationOutcome {
            head_oid: Some(facts.head.clone()),
            commits: facts.commits,
            uncommitted: facts.uncommitted,
            files_truncated: facts.files.len() > MAX_CHANGED,
            files: facts.files.iter().take(MAX_CHANGED).cloned().collect(),
            ..Default::default()
        };
        if facts.files.is_empty() {
            // Known: nothing changed, so nothing is reached.
            outcome.impact_available = true;
            return outcome;
        }
        judge_impact(worktree, base, &facts, &mut outcome);
        outcome
    }

    fn record_start(&self, ask: &RunAsk) -> (DelegationRecord, Option<RunTicket>) {
        let mut task_id = None;
        match self.open_run(ask, &mut task_id) {
            Ok(ticket) => (
                DelegationRecord {
                    state: DelegationRecordState::Recorded,
                    task_id,
                    run_id: Some(ticket.run_id.clone()),
                    reason: None,
                },
                Some(ticket),
            ),
            Err(why) => (
                DelegationRecord {
                    state: DelegationRecordState::NotRecorded,
                    task_id,
                    run_id: None,
                    reason: Some(crate::ledger::redact::text(&why)),
                },
                None,
            ),
        }
    }

    fn record_finish(&self, ticket: RunTicket, ending: Ending) -> Result<(), String> {
        let store = self.store()?;
        let run = crate::workbench::query(
            &store,
            "runs.get",
            &json!({"id": ticket.run_id}).to_string(),
        )
        .map_err(words)?;
        let run = &run["item"];
        // The sweep may have closed it first: the agent's process is gone.
        if matches!(
            run["state"].as_str(),
            Some("exited" | "failed" | "cancelled")
        ) {
            return Ok(());
        }
        self.write(
            &store,
            "runs.finish",
            &json!({
                "id": ticket.run_id,
                "request_id": format!("{}-finished", ticket.owner),
                "expected_revision": run["revision"],
                "owner_id": ticket.owner,
                "session_id": ticket.session,
                "outcome": "exited",
                "exit_code": null,
                "reason": match ending {
                    Ending::Completed => "The delegated thread completed its work.",
                    Ending::Failed => "The delegated thread did not complete its work.",
                    Ending::Stopped => "The delegated thread was stopped.",
                },
            }),
        )
        .map(drop)
    }
}

fn holder(lane: &Lane) -> String {
    format!("run:{}", lane.id)
}

fn words(error: WorkbenchError) -> String {
    error.message
}

/// The gate a terminal agent's isolated launch passes, asked the same way
/// (`waylode_terminal_spawn`): who else works on these files, and whether it is
/// known at all which files they are. Returns the symbols the task names, if they are
/// all that is known.
fn pass_gate(ask: &ScopeAsk, scope: &mut DelegationScope) -> Result<Vec<String>, CommandError> {
    let trusted = crate::repository_trust::TrustedRepoRoot::require(Path::new(&ask.repo_root))?;
    let passed = crate::preflight_policy::LaunchCoordinator::for_repo(&ask.repo_root)
        .enforce_launch_gate(
            &trusted,
            crate::preflight_policy::LaunchGateRequest {
                preflight: crate::engine::agent_bus::LaunchPreflightRequest {
                    repo_path: ask.repo_root.clone(),
                    checkout_path: Some(ask.repo_root.clone()),
                    target_branch: Some(ask.branch.clone()),
                    candidate_files: ask.files.clone(),
                    exclude_session_id: ask.session.clone(),
                    isolate_worktree: true,
                    ..Default::default()
                },
                task_title: Some(ask.title.clone()),
                task_description: Some(ask.task.clone()),
                override_conflicts: ask.force,
                caller: "mavi.delegate".to_owned(),
                target_label: ask.branch.clone(),
                ..Default::default()
            },
        )
        .map_err(|refusal| gate_refusal(*refusal, &ask.repo_root))?;
    for file in passed.inferred_scope.files {
        if !scope.files.contains(&file) {
            scope.files.push(file);
        }
    }
    if passed.policy.overridden {
        scope.warnings.push(format!(
            "Started over a refusal: {}",
            passed
                .policy
                .reason
                .as_deref()
                .unwrap_or("no reason given.")
        ));
    }
    scope.warnings.extend(passed.policy.warnings);
    Ok(match scope.files.is_empty() {
        true => mark_guesses(ask, passed.inferred_scope.symbols),
        false => Vec::new(),
    })
}

/// Marks as [`GUESSED`] each symbol the task neither writes as code nor the index
/// knows. A claim on a mere word would refuse every other launch that uses it.
fn mark_guesses(ask: &ScopeAsk, symbols: Vec<String>) -> Vec<String> {
    let mut lookups = 0;
    symbols
        .into_iter()
        .map(|symbol| {
            if symbol.contains("::") || [&ask.title, &ask.task].iter().any(|t| quotes(t, &symbol)) {
                return symbol;
            }
            lookups += 1;
            match lookups <= MAX_LOOKUPS && declared(&ask.repo_root, &symbol) {
                true => symbol,
                false => format!("{symbol}{GUESSED}"),
            }
        })
        .collect()
}

/// Whether `text` has `symbol` in backticks, alone or as a call.
fn quotes(text: &str, symbol: &str) -> bool {
    text.split('`').skip(1).step_by(2).any(|span| {
        span.split('(')
            .next()
            .is_some_and(|name| name.trim() == symbol)
    })
}

/// Whether the code index has a declaration of exactly this name. The kinds are not
/// asked for: the index refuses one the repository has none of.
fn declared(repo_root: &str, symbol: &str) -> bool {
    crate::codeintel::search(repo_root, symbol, Some(2_000))
        .items
        .iter()
        .any(|hit| hit.symbol_name == symbol && DECLARED.contains(&hit.kind.as_str()))
}

/// The gate's refusal, with the kind and the detail that tell the page whether
/// `force` lifts it. A repository that is not trusted keeps its own kind: no
/// `force` makes it trusted. Where the parent's own uncommitted edits are in the way,
/// in `parent`, it says what the parent can do about them.
fn gate_refusal(refusal: crate::preflight_policy::LaunchGateRefusal, parent: &str) -> CommandError {
    use crate::ipc_error::IpcErrorKind::{PreflightBlocked, RepositoryTrustRequired};
    match refusal.error {
        Some(error) if error.origin() == Some(RepositoryTrustRequired) => error,
        _ => CommandError::typed_with_detail(
            PreflightBlocked,
            match own_edits(refusal.verdict.as_ref(), parent) {
                Some(files) => format!(
                    "{} This thread's own worktree has uncommitted changes in {files}. Commit them first: the delegated thread starts from the last commit and would not have them.",
                    refusal.reason
                ),
                None => refusal.reason,
            },
            json!({"code": refusal.code, "override_hint": refusal.policy.override_hint}),
        ),
    }
}

/// The uncommitted files of the worktree `parent` that refused a launch, for a sentence.
fn own_edits(
    verdict: Option<&crate::engine::agent_bus::LaunchPreflightVerdict>,
    parent: &str,
) -> Option<String> {
    let own = verdict?
        .dirty_hits
        .iter()
        .find(|hit| crate::engine::agent_bus::same_worktree_path(&hit.worktree, parent))?;
    let named: Vec<&str> = own.paths.iter().take(3).map(String::as_str).collect();
    let more = match own.paths.len().saturating_sub(named.len()) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    Some(format!("{}{more}", named.join(", ")))
}

/// Whether one path is the other, or a folder that holds it.
fn meets(a: &str, b: &str) -> bool {
    let holds = |folder: &str, file: &str| {
        file.strip_prefix(folder.trim_end_matches('/'))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    holds(a, b) || holds(b, a)
}

/// Compares the scope of a delegation with its unfinished siblings': what they share,
/// and which of them may turn out to share something. Says nothing twice, so it can be
/// asked again when the siblings have changed.
pub(super) fn compare(
    scope: &mut DelegationScope,
    symbols: &[String],
    edits: bool,
    siblings: &[Sibling],
) {
    scope.overlaps = overlaps(&scope.files, siblings);
    let mut said = Vec::new();
    // A guess is enough to warn.
    fn name(symbol: &str) -> &str {
        symbol.trim_end_matches(GUESSED)
    }
    for sibling in siblings {
        let shared: Vec<&str> = sibling
            .symbols
            .iter()
            .map(|theirs| name(theirs))
            .filter(|theirs| symbols.iter().any(|ours| name(ours) == *theirs))
            .collect();
        if !shared.is_empty() {
            said.push(format!(
                "\"{}\" is also about {}.",
                sibling.title,
                shared.join(", ")
            ));
        } else if edits && sibling.edits && sibling.files.is_empty() {
            said.push(format!(
                "It is not known which files \"{}\" will change, so the two may overlap.",
                sibling.title
            ));
        }
    }
    for warning in said {
        if !scope.warnings.contains(&warning) {
            scope.warnings.push(warning);
        }
    }
}

fn overlaps(files: &[String], siblings: &[Sibling]) -> Vec<DelegationOverlap> {
    siblings
        .iter()
        .filter_map(|sibling| {
            let shared: Vec<String> = sibling
                .files
                .iter()
                .filter(|theirs| files.iter().any(|ours| meets(ours, theirs)))
                .cloned()
                .collect();
            (!shared.is_empty()).then(|| DelegationOverlap {
                delegation_id: sibling.id.clone(),
                title: sibling.title.clone(),
                files: shared,
            })
        })
        .collect()
}

/// Asks the code index what these files are bound to, and warns where that is a
/// file another delegated thread works on.
fn reach(ask: &ScopeAsk, scope: &mut DelegationScope) {
    if scope.files.is_empty() {
        scope.reason = Some("No files were named, so what it may touch is not known.".to_owned());
        return;
    }
    if scope.files.len() > MAX_LOOKUPS {
        scope.reason = Some(format!(
            "Only the first {MAX_LOOKUPS} files were looked up."
        ));
    }
    let mut bound: Vec<(String, String)> = Vec::new();
    for file in scope.files.iter().take(MAX_LOOKUPS) {
        let found = crate::codeintel::impact(&ask.repo_root, file, Some(2_000));
        if !found.available {
            scope.reason = Some(
                found
                    .reason
                    .unwrap_or_else(|| "The code index did not answer.".to_owned()),
            );
            return;
        }
        if found.truncated || found.walk_incomplete.is_some() {
            scope.reason = Some("The code index answered only in part.".to_owned());
        }
        for edge in found.items {
            for other in [edge.source_file, edge.target_file] {
                if !meets(&other, file) {
                    bound.push((file.clone(), other));
                }
            }
        }
    }
    scope.symbols_available = true;
    bound.sort();
    bound.dedup();
    for sibling in &ask.siblings {
        let hit = bound
            .iter()
            .find(|(_, other)| sibling.files.iter().any(|file| meets(file, other)));
        if let Some((file, other)) = hit {
            scope.warnings.push(format!(
                "{file} is bound to {other}, which \"{}\" works on.",
                sibling.title
            ));
        }
    }
}

/// What Git says of a delegation's worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GitFacts {
    pub head: String,
    pub commits: u32,
    /// Every file that differs from the base, committed or not.
    pub files: Vec<String>,
    pub uncommitted: u32,
}

pub(super) fn git_facts(worktree: &Path, base: &str) -> Result<GitFacts, String> {
    let head = crate::engine::handoff::head_oid(worktree)?;
    let commits = git(
        worktree,
        &["rev-list", "--count", &format!("{base}..{head}")],
    )?;
    let commits = commits
        .trim()
        .parse()
        .map_err(|_| "Git gave no commit count.".to_owned())?;
    let dirty = uncommitted(worktree)?;
    let mut files = names(&git(
        worktree,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            base,
            &head,
            "--",
        ],
    )?);
    files.extend(dirty.iter().cloned());
    files.sort();
    files.dedup();
    Ok(GitFacts {
        head,
        commits,
        files,
        uncommitted: u32::try_from(dirty.len()).unwrap_or(u32::MAX),
    })
}

fn git(worktree: &Path, args: &[&str]) -> Result<String, String> {
    crate::engine::git_cli::git_text(worktree, args).map_err(CommandError::into_message)
}

fn names(listed: &str) -> Vec<String> {
    listed
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The files with changes no commit has, new ones included.
fn uncommitted(worktree: &Path) -> Result<Vec<String>, String> {
    Ok(git(
        worktree,
        &[
            "status",
            "--porcelain",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ],
    )?
    .split('\0')
    .filter_map(|entry| entry.get(3..))
    .filter(|name| !name.is_empty())
    .map(str::to_owned)
    .collect())
}

/// Brings the worktree's own index up to date, if it has one. Never builds one:
/// a repository nobody indexed is not indexed for this.
fn sync_index(worktree: &Path) -> Result<(), String> {
    let path = worktree.to_string_lossy();
    if devmap_extract::paths::stack_lease_path(worktree).is_file() {
        crate::devmap::cli::sync_stacked_delta(&path).map(drop)
    } else if crate::codeintel::devmap_db_path(&path).is_file() {
        crate::devmap::cli::refresh(&path).map(drop)
    } else {
        Err("this repository has no code index.".to_owned())
    }
}

/// Fills in what the change reaches. Anything short of a whole answer leaves
/// the impact unknown, or asks for the full suite.
fn judge_impact(worktree: &Path, base: &str, facts: &GitFacts, outcome: &mut DelegationOutcome) {
    outcome.run_full_suite = true;
    if outcome.files_truncated {
        outcome.impact_reason = Some(format!(
            "{} files changed, more than are looked up.",
            facts.files.len()
        ));
        return;
    }
    if let Err(why) = sync_index(worktree) {
        outcome.impact_reason = Some(why);
        return;
    }
    let path = worktree.to_string_lossy();
    let tests = crate::codeintel::affected_tests(
        &path,
        &facts.files,
        None,
        crate::codeintel::WalkBounds::default(),
    );
    let blast = crate::codeintel::blast::blast_since(&path, base, None);
    weigh(tests, &blast, facts, outcome);
}

/// What the two answers of the index about a change come to.
fn weigh(
    tests: crate::codeintel::CodeintelAffectedTests,
    blast: &crate::codeintel::blast::CodeintelBlastPayload,
    facts: &GitFacts,
    outcome: &mut DelegationOutcome,
) {
    outcome.affected_tests = tests
        .tests
        .items
        .iter()
        .take(MAX_TESTS)
        .map(|test| test.path.clone())
        .collect();
    let tests_whole = tests.available
        && !tests.fail_closed
        && !tests.tests.truncated
        && tests.tests.walk_incomplete.is_none()
        && tests.tests.items.len() <= MAX_TESTS;
    outcome.run_full_suite = !tests_whole;
    // The change-set answer covers commits only, and only up to the one the
    // index was made for.
    let whole = blast.response.available
        && blast.complete
        && !blast.response.truncated
        && facts.uncommitted == 0
        && blast
            .scope
            .as_ref()
            .is_some_and(|scope| scope.indexed_head == facts.head);
    if whole {
        outcome.impact_available = true;
        outcome.impacted = blast.response.total;
    } else if tests_whole {
        outcome.impact_available = true;
        outcome.impacted = tests.blast_radius.total_impacted;
    } else {
        outcome.impact_reason = Some(
            tests
                .fail_closed_reason
                .or(tests.reason)
                .or_else(|| blast.response.reason.clone())
                .unwrap_or_else(|| "the code index answered only in part.".to_owned()),
        );
    }
}

impl DevCouncil {
    /// The board, when there is one. Recording never makes one.
    fn store(&self) -> Result<dc_store::Store, String> {
        self.board
            .as_ref()
            .ok_or("There is no Work board here.")?
            .open_existing_upgraded()
            .map_err(words)?
            .ok_or_else(|| "There is no Work board yet.".to_owned())
    }

    fn write(&self, store: &dc_store::Store, method: &str, input: &Value) -> Result<Value, String> {
        let written = crate::workbench::query(store, method, &input.to_string()).map_err(words)?;
        (self.announce)(&written);
        Ok(written)
    }

    /// Records a running delegation as a run of its board item. `task_id` is
    /// set as soon as the item is known, so a run that could not be written
    /// still says what it belongs to.
    fn open_run(&self, ask: &RunAsk, task_id: &mut Option<String>) -> Result<RunTicket, String> {
        let d = &ask.delegation;
        let provider = match d.backend {
            DelegateBackend::Claude => "claude",
            DelegateBackend::Codex => "codex",
            DelegateBackend::Manvi => "manvi",
            DelegateBackend::Acp => {
                return Err("The Work board does not record custom ACP agents.".to_owned())
            }
        };
        let pid = ask
            .process_id
            .ok_or("Its agent's process could not be told.")?;
        let birth = process_birth::read(pid)?;
        let worktree = d.worktree.as_deref().ok_or("It has no worktree.")?;
        let store = self.store()?;
        let local = intake::resolve(&d.repo_root).map_err(words)?;
        let owner = owner_id();
        let repository = intake::find_or_migrate(&store, &local, &format!("{owner}-repository"))
            .map_err(words)?
            .ok_or("This repository is not on the Work board.")?;
        let repository_id = repository["id"].as_str().unwrap_or_default();
        // A thread that goes on after it finished stays with its item.
        let known = d
            .record
            .as_ref()
            .and_then(|record| record.task_id.clone())
            .or_else(|| ask.task_id.clone());
        let item = match known {
            Some(task) => {
                intake::find_live_task(&store, repository_id, &task)
                    .map_err(words)?
                    .0
            }
            None => self.file_task(&store, d)?,
        };
        *task_id = Some(item.clone());
        let read = crate::workbench::query(&store, "items.get", &json!({"id": item}).to_string())
            .map_err(words)?;
        let place = crate::workbench::checkout(worktree).map_err(words)?;
        let run_id = format!("{}-{}", d.id, sequence());
        let prepared = self.write(
            &store,
            "runs.prepare",
            &json!({
                "id": run_id,
                "request_id": format!("{owner}-prepare"),
                "expected_revision": 0,
                "kind": "mavi",
                "task_id": item,
                "source_revision": read["item"]["revision"],
                "repository_id": repository_id,
                "repository_revision": repository["revision"],
                "provider": provider,
                "permission_mode": d.mode,
                "acknowledge_bypass": false,
                "cwd": place.cwd,
                "git_dir": place.git_dir,
                "git_common_dir": place.git_common_dir,
                "head_oid": place.head_oid,
                "head_ref": place.head_ref,
                "max_active_runs": self
                    .board
                    .as_ref()
                    .map_or(crate::tool_config::DEFAULT_LIVE_RUNS, WorkbenchState::live_runs),
                "mavi_thread_key": d.child_key,
            }),
        )?;
        let ticket = RunTicket {
            run_id: run_id.clone(),
            owner: owner.clone(),
            session: ask.session.clone(),
        };
        let claimed = self.write(
            &store,
            "runs.claim",
            &json!({
                "id": run_id,
                "request_id": format!("{owner}-claim"),
                "expected_revision": prepared["item"]["revision"],
                "kind": "mavi",
                "owner_id": owner,
                "session_id": ask.session,
            }),
        )?;
        let started = self.write(
            &store,
            "runs.started",
            &json!({
                "id": run_id,
                "request_id": format!("{owner}-started"),
                "expected_revision": claimed["item"]["revision"],
                "owner_id": owner,
                "session_id": ask.session,
                "process_id": pid,
                "process_start": birth,
            }),
        );
        if let Err(why) = started {
            // Claimed, and no process of it was written down: closed here, or
            // it would hold the item until the next sweep.
            if let Err(also) = self.write(
                &store,
                "runs.finish",
                &json!({
                    "id": run_id,
                    "request_id": format!("{owner}-finished"),
                    "expected_revision": claimed["item"]["revision"],
                    "owner_id": owner,
                    "session_id": ask.session,
                    "outcome": "failed",
                    "exit_code": null,
                    "reason": "Its start could not be recorded.",
                }),
            ) {
                log::warn!(target: "mavi", "run {run_id} stays open on the board: {also}");
            }
            return Err(why);
        }
        Ok(ticket)
    }

    /// Files a new item for the delegation. Where the board already has work
    /// that looks the same, nothing is filed: which of them it is, a person or
    /// the parent says with `task_id`.
    fn file_task(&self, store: &dc_store::Store, d: &Delegation) -> Result<String, String> {
        let filed = intake::add_task(
            store,
            &d.repo_root,
            intake::ExternalTask {
                key: format!("mavi-{}", d.id),
                title: d.title.clone(),
                description: d.task.clone(),
                planned_files: d
                    .scope
                    .as_ref()
                    .map(|scope| scope.files.clone())
                    .unwrap_or_default(),
                ..Default::default()
            },
            false,
            &[],
        )
        .map_err(|error| {
            if error.code != "related_tasks_exist" {
                return error.message;
            }
            let named: Vec<&str> = error
                .message
                .lines()
                .filter_map(|line| line.strip_prefix("- "))
                .take(5)
                .collect();
            format!(
                "The board already has open work that may be the same: {}. Name one as task_id to record it there.",
                named.join("; ")
            )
        })?;
        (self.announce)(&filed);
        filed["item_id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "The board named no item for it.".to_owned())
    }
}

fn sequence() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The owner of a run, in the shape the board's sweep reads
/// (`workbench::reconcile`): it releases the run once this app is gone.
fn owner_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    format!("native-{}-{nanos}-{}", std::process::id(), sequence())
}

#[cfg(all(test, unix))]
#[path = "council_tests.rs"]
mod tests;
