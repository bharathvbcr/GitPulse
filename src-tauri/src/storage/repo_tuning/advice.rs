// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Recommendations and the apply plan, on top of the detector's report.
//!
//! Everything here is pure: a report and the git version in, offers and plans
//! out. Nothing is read or spawned, so every rule is a unit test. The one place
//! a plan is run is `engine::tuning_apply`, behind the command gate.
//!
//! # Owner decision, 2026-11-06
//!
//! GitPulse may apply recommended git tuning, but only through a user-clicked,
//! previewed, gated action. This was the first exception to the 2026-10-12
//! "GitPulse never writes repo config" rule (ft-7450105d; the later ones are
//! listed in `tests/git_config_posture.rs`), and it is as narrow
//! as the code can make it: three changes, each one argv of a fixed shape
//! ([`change_argv`]), accepted back only through [`is_apply_argv`]. The only
//! config keys written are [`CONFIG_WRITE_KEYS`]; `tests/git_config_posture.rs`
//! pins that, and that this file is the only one that builds such an argv. (Two
//! `extensions.*` keys git sets by itself when it makes a worktree are listed in
//! that test; GitPulse builds no argv for them.)
//!
//! # Thresholds
//!
//! Each `*_MIN_*` constant is the smallest repository the measurements in
//! docs/PERFORMANCE.md ("2026-11-06: repository tuning thresholds") show the
//! change paying for itself. Below it nothing is offered, and
//! [`plan_apply`] refuses a change that is not currently offered.

use super::{config_true, IndexReadState, RepoTuningReport};
use crate::harness::HostCommand;
use serde::{Deserialize, Serialize};

/// `core.fsmonitor` slowed `git status` 1.29-1.73x below ~10k tracked files and
/// was 20-45 percent faster at 40k (spike ft-7450105d). Offered from here.
pub const FSMONITOR_MIN_TRACKED_FILES: u64 = 40_000;
/// `core.untrackedCache` (`scripts/bench-git-tuning.mjs files`, which gives a
/// plain control the same one index-refreshing `git status`): an ordinary
/// `git status` took 0.65 to 0.77x as long with only the untracked cache at
/// 20,000 and 40,000 files (0.93x at 100,000 under heavy load), and
/// `feature.manyFiles`, whose gain is that cache's, 0.63 to 0.74x in most runs.
/// `git status -u`, which is what GitPulse's own status reads run, showed no
/// gain (0.97 to 1.04x). 20,000 is the smallest size measured. See
/// docs/PERFORMANCE.md.
pub const UNTRACKED_CACHE_MIN_TRACKED_FILES: u64 = 20_000;
/// Loose objects past which git's own auto-gc should already have acted
/// (`gc.auto`'s default); a history walk over loose objects measured 2 to 9x
/// slower than the same history packed already at 5,000.
pub const MAINTENANCE_MIN_LOOSE_OBJECTS: u64 = 6_700;

/// A boolean `core.fsmonitor`, and the built-in daemon it turns on, arrived in
/// git 2.36.0. Git's own `Documentation/config/core.txt` at v2.35.1 and v2.35.2
/// describes only a hook command; at v2.36.0 it adds "if `core.fsmonitor` is set
/// to true" for the built-in daemon and says older git reads `true` as a hook
/// path. (2.35.2 is a security release of the 2.35 line, not a feature release.)
pub const FSMONITOR_BOOLEAN_MIN_GIT: (u32, u32, u32) = (2, 36, 0);
/// The apply is killed, and the rest not run, after this many seconds.
pub const TUNING_APPLY_TIMEOUT_SECS: u64 = 120;

/// The only config keys GitPulse may write. `feature.manyFiles` is detected and
/// never written: its measured gain is the untracked cache's, and its other
/// parts (`index.skipHash`, `index.version=4`) carry compatibility costs with no
/// measured win. `core.splitIndex` is never written either.
pub const CONFIG_WRITE_KEYS: [&str; 2] = ["core.untrackedCache", "core.fsmonitor"];

/// The git this app drives, as the advisor needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GitEnv {
    /// `None` when git could not be probed: nothing version-dependent is offered.
    pub version: Option<(u32, u32, u32)>,
    /// Whether `core.fsmonitor`'s built-in daemon was measured on this
    /// platform (macOS; Windows runs the same daemon but was not measured).
    pub fsmonitor_measured: bool,
    /// Whether the resolved `git` binary identifies as Apple Git, whose
    /// `fsmonitor--daemon` lacks `pthread_cond_timedwait` and can deadlock
    /// indefinitely on cookie waits under FSEvents pressure.
    pub is_apple_git: bool,
}

impl GitEnv {
    /// This machine's git (the cached preflight probe) and platform.
    pub fn current() -> Self {
        let preflight = crate::engine::git_cli::git_preflight();
        Self {
            version: preflight
                .version
                .as_deref()
                .and_then(crate::engine::git_cli::parse_git_version),
            fsmonitor_measured: cfg!(target_os = "macos"),
            is_apple_git: preflight
                .version
                .as_deref()
                .is_some_and(|v| v.contains("Apple Git")),
        }
    }

    fn at_least(self, min: (u32, u32, u32)) -> bool {
        self.version.is_some_and(|v| v >= min)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TuningChange {
    /// `git config --local core.untrackedCache true`
    UntrackedCache,
    /// `git config --local core.fsmonitor true`
    Fsmonitor,
    /// `git maintenance start`
    Maintenance,
}

impl TuningChange {
    pub const ALL: [Self; 3] = [Self::UntrackedCache, Self::Fsmonitor, Self::Maintenance];

    fn title(self) -> &'static str {
        match self {
            Self::UntrackedCache => "Turn on the untracked cache",
            Self::Fsmonitor => "Turn on the file system monitor",
            Self::Maintenance => "Start background maintenance",
        }
    }
}

/// One change worth offering, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuningOffer {
    pub change: TuningChange,
    pub title: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuningAdvice {
    pub report: RepoTuningReport,
    pub offers: Vec<TuningOffer>,
    /// Things the person should know even though nothing is offered for them,
    /// such as a split index that keeps the untracked cache from being offered.
    pub warnings: Vec<String>,
    /// An apply is running in this repository's common directory right now.
    #[serde(default)]
    pub apply_in_flight: bool,
}

fn is_set(report: &RepoTuningReport, lower: &str) -> bool {
    report.key(lower).is_some_and(|k| k.value.is_some())
}

/// Whether the untracked cache is already on: `core.untrackedCache`, or
/// `feature.manyFiles`, which turns it on (any scope).
fn untracked_cache_on(report: &RepoTuningReport) -> bool {
    report.is_true("core.untrackedcache") || report.is_true("feature.manyfiles")
}

/// What was run and what was not, said in every split-index refusal.
const SPLIT_INDEX_EVIDENCE: &str = "On git 2.54 (Apple Git-157), `feature.manyFiles` over a split \
     index was reproduced breaking git's own add-then-commit (staged files read as deleted, then \
     as untracked) and crashing `git status`. `core.untrackedCache` alone over a split index, set \
     in config or carried as the index's own extension, including a delta past \
     `splitIndex.maxPercentChange`, was run for several add, commit and status rounds at 5,000 \
     and 30,000 files and did not reproduce it. `feature.manyFiles` includes the untracked cache \
     and which of its parts breaks the split index was not isolated, so Waylode refuses the \
     untracked cache over a split index instead of inferring it is safe";

/// The reason the untracked cache (or `feature.manyFiles`, which includes it)
/// and a split index must not meet, when writing `set` (lowercase key names
/// that would become true) would bring them together with each other or with
/// what the repository already has: its config, its index file, and every
/// other worktree's. Refused in both orders, and failing closed where a split
/// index cannot be ruled out. `None` when there is no conflict.
pub fn split_index_conflict(report: &RepoTuningReport, set: &[&str]) -> Option<String> {
    let sets = |key: &str| set.contains(&key);
    let cache = sets("core.untrackedcache") || sets("feature.manyfiles");
    let split = sets("core.splitindex");
    let reason = |first: &str, second: &str| {
        format!("{first} together with {second} is refused. {SPLIT_INDEX_EVIDENCE}")
    };
    if cache && (split || report.is_true("core.splitindex")) {
        return Some(reason("core.untrackedCache", "core.splitIndex"));
    }
    if split && (cache || untracked_cache_on(report)) {
        return Some(reason("core.splitIndex", "the untracked cache"));
    }
    if cache {
        // The index file itself, and every sibling worktree's, say more than
        // config does: a split index carried by the file is one whatever the
        // config says.
        if report.index.split_index == Some(true) {
            return Some(format!(
                "this worktree's index is a split index (a link extension or a sharedindex \
                 file), so the untracked cache is refused. {SPLIT_INDEX_EVIDENCE}"
            ));
        }
        if let Some(blocker) = report.family.split_index_blocker() {
            return Some(format!(
                "core.untrackedCache is refused: {blocker}. {SPLIT_INDEX_EVIDENCE}"
            ));
        }
    }
    None
}

fn offer(change: TuningChange, reason: String) -> TuningOffer {
    TuningOffer {
        change,
        title: change.title().to_string(),
        reason,
    }
}

fn untracked_cache_offer(report: &RepoTuningReport, env: GitEnv) -> Option<TuningOffer> {
    let entries = report.index.entries?;
    if report.index.state != IndexReadState::Present
        || !report.index.entries_exact
        || entries < UNTRACKED_CACHE_MIN_TRACKED_FILES
        // Any value the person set is their choice, and `feature.manyFiles`
        // already turns the cache on.
        || is_set(report, "core.untrackedcache")
        || untracked_cache_on(report)
        || report.is_true("core.splitindex")
        || report.index.split_index != Some(false)
        || report.family.split_index_blocker().is_some()
        || env.version.is_none()
    {
        return None;
    }
    Some(offer(
        TuningChange::UntrackedCache,
        format!(
            "{entries} tracked files (offered from {UNTRACKED_CACHE_MIN_TRACKED_FILES}): an \
             ordinary `git status` measured about a quarter faster at 20,000 files once git has \
             written the untracked cache into the index, which your next ordinary git status \
             does. It does not speed `git status -u` (all untracked files), which Waylode's own \
             status reads use: no change was measured there."
        ),
    ))
}

fn fsmonitor_offer(report: &RepoTuningReport, env: GitEnv) -> Option<TuningOffer> {
    let entries = report.index.entries?;
    if !env.fsmonitor_measured
        || env.is_apple_git
        || report.index.state != IndexReadState::Present
        || !report.index.entries_exact
        || entries < FSMONITOR_MIN_TRACKED_FILES
        // Any value is the person's choice: false, a hook path, or true.
        || is_set(report, "core.fsmonitor")
        || !env.at_least(FSMONITOR_BOOLEAN_MIN_GIT)
    {
        return None;
    }
    Some(offer(
        TuningChange::Fsmonitor,
        format!(
            "{entries} tracked files (offered from {FSMONITOR_MIN_TRACKED_FILES}): git status \
             measured 20 to 45 percent faster at this size, and slower below about 10,000. \
             Waylode bypasses core.fsmonitor on its own reads; on macOS, external Apple Git \
             (/usr/bin/git) callers can still spawn a deadlocking daemon."
        ),
    ))
}

fn maintenance_offer(report: &RepoTuningReport, env: GitEnv) -> Option<TuningOffer> {
    if report.maintenance.registered != Some(false) || env.version.is_none() {
        return None;
    }
    // A person who turned automatic gc off, or maintenance off, runs their own.
    let gc_off = report.objects.gc_auto == Some(0);
    let maintenance_off = report
        .maintenance
        .auto
        .as_deref()
        .is_some_and(|v| !config_true(v));
    if gc_off || maintenance_off {
        return None;
    }
    // Only loose objects are offered for: the loose-objects task measurably
    // restores a history walk (docs/PERFORMANCE.md). A pile of packs is
    // reported by the detector but not offered for, because one incremental
    // repack run did not consolidate them and a multi-pack-index alone did not
    // speed the walk up.
    let loose = report
        .objects
        .loose_objects
        .filter(|l| *l >= MAINTENANCE_MIN_LOOSE_OBJECTS)
        .filter(|_| report.objects.loose_over_gc_auto == Some(true))?;
    let reason = format!(
        "about {loose} loose objects, past gc.auto (offered from \
         {MAINTENANCE_MIN_LOOSE_OBJECTS}). A history walk over loose objects measured 3 to 13x \
         slower than over a pack at 15,000, and the loose-objects task restored it. It also \
         schedules an hourly background fetch of every remote and takes the object database \
         lock while tasks run."
    );
    Some(offer(TuningChange::Maintenance, reason))
}

/// What is worth offering for this repository right now. Below each
/// threshold, and wherever an input is unknown, nothing is offered.
pub fn recommend(report: &RepoTuningReport, env: GitEnv) -> Vec<TuningOffer> {
    if report.config_note.is_some() {
        return Vec::new();
    }
    [
        untracked_cache_offer(report, env),
        fsmonitor_offer(report, env),
        maintenance_offer(report, env),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Warnings that stand on their own, shown with the offers.
pub fn warnings(report: &RepoTuningReport) -> Vec<String> {
    let mut out = Vec::new();
    if report.is_true("core.splitindex") {
        out.push(
            "core.splitIndex is on, so Waylode will not turn the untracked cache on here (it \
             breaks git's own add-then-commit when combined with feature.manyFiles, which \
             includes it)."
                .to_string(),
        );
    }
    if report.index.split_index == Some(true) && !report.is_true("core.splitindex") {
        out.push(
            "This worktree's index is a split index, so Waylode will not turn the untracked \
             cache on here."
                .to_string(),
        );
    }
    if let Some(blocker) = report.family.split_index_blocker() {
        out.push(format!(
            "Waylode will not turn the untracked cache on: {blocker}."
        ));
    }
    if untracked_cache_on(report) {
        out.push(
            "The untracked cache is already on; Waylode will not turn core.splitIndex on \
             beside it."
                .to_string(),
        );
    }
    if report.is_true("core.fsmonitor") {
        if report.index.entries.is_some_and(|n| n < 10_000) {
            out.push(
                "core.fsmonitor=true slows git status on repositories under 10,000 tracked \
                 files, disables macOS idle poll skipping, and risks Apple Git \
                 fsmonitor--daemon IPC deadlocks for external /usr/bin/git tools (Waylode \
                 bypasses it on its own reads; unset it with `git config --local --unset \
                 core.fsmonitor`)."
                    .to_string(),
            );
        } else {
            out.push(
                "core.fsmonitor=true risks Apple Git fsmonitor--daemon IPC deadlocks under \
                 FSEvents pressure when external /usr/bin/git callers share the repository \
                 (Waylode disables core.fsmonitor on its own reads)."
                    .to_string(),
            );
        }
    }
    out
}

/// Detector, offers and warnings together: what the Storage panel shows.
pub fn advise(report: RepoTuningReport, env: GitEnv) -> TuningAdvice {
    TuningAdvice {
        offers: recommend(&report, env),
        warnings: warnings(&report),
        report,
        apply_in_flight: false,
    }
}

// ---------------------------------------------------------------------------
// Plan
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TuningScope {
    /// The repository's own `config` (shared by its linked worktrees).
    RepoConfig,
    /// The user's global git config.
    GlobalConfig,
    /// The per-user OS scheduler (launchd, cron or a systemd timer).
    OsScheduler,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuningWrite {
    pub scope: TuningScope,
    /// What lands there, in words (`maintenance.repo = <this repository>`).
    pub what: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuningStep {
    pub change: TuningChange,
    /// The exact line, program included. Empty when `skipped`.
    pub argv: Vec<String>,
    pub writes: Vec<TuningWrite>,
    /// Each command that reverses it, program included.
    pub undo: Vec<Vec<String>>,
    /// What the undo does not cover, and what to run alongside it.
    pub undo_note: Option<String>,
    /// Facts the person must see before confirming.
    pub notes: Vec<String>,
    /// Why nothing will run for this change (it is already in place).
    pub skipped: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuningPlan {
    pub common_dir: String,
    pub steps: Vec<TuningStep>,
    /// The run is stopped, and later steps not started, after this many seconds.
    pub timeout_secs: u64,
}

impl TuningPlan {
    /// The argvs that will actually run, in order.
    pub fn runnable(&self) -> Vec<Vec<String>> {
        self.steps
            .iter()
            .filter(|s| s.skipped.is_none())
            .map(|s| s.argv.clone())
            .collect()
    }
}

pub(super) fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_string()).collect()
}

/// The one argv a change runs. The only builder of a config-writing argv in
/// the application.
pub fn change_argv(change: TuningChange) -> Vec<String> {
    change_command(change).to_vec()
}

/// [`change_argv`] as the gate is handed it.
fn change_command(change: TuningChange) -> HostCommand {
    match change {
        TuningChange::UntrackedCache => {
            HostCommand::git(["config", "--local", "core.untrackedCache", "true"])
        }
        TuningChange::Fsmonitor => {
            HostCommand::git(["config", "--local", "core.fsmonitor", "true"])
        }
        TuningChange::Maintenance => HostCommand::git(["maintenance", "start"]),
    }
}

/// The change whose line `argv` is, as a command. `None` for any other line.
pub(crate) fn command_for(argv: &[String]) -> Option<HostCommand> {
    TuningChange::ALL
        .iter()
        .map(|change| change_command(*change))
        .find(|command| **command == *argv)
}

/// Whether `argv` is exactly one of the lines [`change_argv`] builds.
pub fn is_apply_argv(argv: &[String]) -> bool {
    TuningChange::ALL
        .iter()
        .any(|change| change_argv(*change) == argv)
}

/// A key an undo may unset. A closed set, so no undo can name another key.
#[derive(Clone, Copy)]
pub(super) enum UnsetKey {
    UntrackedCache,
    Fsmonitor,
    MaintenanceAuto,
    MaintenanceStrategy,
}

pub(super) fn unset_argv(key: UnsetKey) -> Vec<String> {
    match key {
        UnsetKey::UntrackedCache => {
            strings(&["git", "config", "--local", "--unset", "core.untrackedCache"])
        }
        UnsetKey::Fsmonitor => strings(&["git", "config", "--local", "--unset", "core.fsmonitor"]),
        UnsetKey::MaintenanceAuto => {
            strings(&["git", "config", "--local", "--unset", "maintenance.auto"])
        }
        UnsetKey::MaintenanceStrategy => strings(&[
            "git",
            "config",
            "--local",
            "--unset",
            "maintenance.strategy",
        ]),
    }
}

/// Removes the untracked cache from the index now. Shown in the undo list, never
/// run: unsetting the key alone leaves the `UNTR` extension in the index (git
/// keeps what the index has when the key is unset; run against git 2.54).
pub(super) fn no_untracked_cache_argv() -> Vec<String> {
    strings(&["git", "update-index", "--no-untracked-cache"])
}

fn step_for(change: TuningChange, report: &RepoTuningReport) -> TuningStep {
    match change {
        TuningChange::UntrackedCache => TuningStep {
            change,
            argv: change_argv(change),
            writes: vec![TuningWrite {
                scope: TuningScope::RepoConfig,
                what: "core.untrackedCache = true".to_string(),
            }],
            // In this order: with the key unset, `update-index
            // --no-untracked-cache` removes the cache without a warning.
            undo: vec![
                unset_argv(UnsetKey::UntrackedCache),
                no_untracked_cache_argv(),
            ],
            undo_note: Some(
                "Unsetting the key alone leaves the untracked cache in the index: git keeps what \
                 the index has when the key is unset. `git update-index --no-untracked-cache` \
                 removes it now, with the key already unset (run it second)."
                    .to_string(),
            ),
            notes: vec![
                "Nothing changes at the click. The untracked cache is added to the index the \
                 next time git rewrites it, and your next ordinary `git status` in this \
                 repository does that. Waylode's own reads cannot: they run with \
                 GIT_OPTIONAL_LOCKS=0, which never lets status write the index. Until then \
                 nothing is faster."
                    .to_string(),
                "It trusts the file system's directory timestamps. On a network or unusual file \
                 system, `git update-index --test-untracked-cache` checks that it can be used."
                    .to_string(),
            ],
            skipped: None,
        },
        TuningChange::Fsmonitor => TuningStep {
            change,
            argv: change_argv(change),
            writes: vec![TuningWrite {
                scope: TuningScope::RepoConfig,
                what: "core.fsmonitor = true".to_string(),
            }],
            undo: vec![
                strings(&["git", "fsmonitor--daemon", "stop"]),
                unset_argv(UnsetKey::Fsmonitor),
            ],
            undo_note: Some(
                "Stop the daemon first, then unset the key so it is not started again.".to_string(),
            ),
            notes: vec![
                "The first git command in this repository after this starts a long-lived \
                 `git fsmonitor--daemon`. Waylode does not own, supervise or stop it, and it \
                 keeps running after Waylode quits. Stop it with `git fsmonitor--daemon stop`."
                    .to_string(),
            ],
            skipped: None,
        },
        TuningChange::Maintenance => {
            let mut undo = vec![strings(&["git", "maintenance", "unregister"])];
            if report.maintenance.auto.is_none() {
                undo.push(unset_argv(UnsetKey::MaintenanceAuto));
            }
            if report.maintenance.strategy.is_none() {
                undo.push(unset_argv(UnsetKey::MaintenanceStrategy));
            }
            TuningStep {
                change,
                argv: change_argv(change),
                writes: vec![
                    TuningWrite {
                        scope: TuningScope::GlobalConfig,
                        what: "maintenance.repo += this repository".to_string(),
                    },
                    TuningWrite {
                        scope: TuningScope::RepoConfig,
                        what: "maintenance.auto = false, maintenance.strategy = incremental"
                            .to_string(),
                    },
                    TuningWrite {
                        scope: TuningScope::OsScheduler,
                        what: "a per-user job that runs hourly (launchd, cron or a systemd \
                               timer; the daily tasks run at midnight) for every registered \
                               repository"
                            .to_string(),
                    },
                ],
                undo,
                undo_note: Some(
                    "`git maintenance unregister` removes this repository from the list, so \
                     the scheduled tasks, prefetch included, stop running for it, but it leaves \
                     the scheduler job and the repository's maintenance.auto and \
                     maintenance.strategy values. `git maintenance stop` removes the scheduler job \
                     for every registered repository, so run it only if no other repository \
                     uses background maintenance."
                        .to_string(),
                ),
                notes: vec![
                    "Maintenance with the incremental strategy turns git's automatic gc off for \
                     this repository. `git help maintenance` lists its schedule: commit-graph \
                     hourly, prefetch hourly, loose-objects daily, incremental-repack daily, and \
                     gc disabled."
                        .to_string(),
                    "Background network: the hourly prefetch task \"updates the object directory \
                     with the latest objects from all registered remotes. For each remote, a git \
                     fetch command is run\", into refs/prefetch/ and without updating tags. It \
                     runs unattended, as you, with your credential helpers. Exclude a remote with \
                     remote.<name>.skipFetchAll. `git maintenance unregister` stops it for this \
                     repository."
                        .to_string(),
                    "Object database lock: per `git help maintenance`, \"each git maintenance run \
                     command takes a lock on the repository's object database\", which keeps \
                     other concurrent maintenance runs out, and a run that finds it held skips \
                     its task. The page says `git gc` \"does not take the lock in the same way\" \
                     and should not be combined with maintenance. The page does not say whether \
                     ordinary reads wait on the lock, so Waylode does not claim they are \
                     unaffected while a task runs."
                        .to_string(),
                ],
                skipped: None,
            }
        }
    }
}

/// Why `change` is already in place, when it is.
fn already_in_place(change: TuningChange, report: &RepoTuningReport) -> Option<String> {
    match change {
        TuningChange::UntrackedCache if untracked_cache_on(report) => {
            Some("the untracked cache is already on".to_string())
        }
        TuningChange::Fsmonitor if report.is_true("core.fsmonitor") => {
            Some("core.fsmonitor is already on".to_string())
        }
        TuningChange::Maintenance if report.maintenance.registered == Some(true) => {
            Some("this repository is already registered for maintenance".to_string())
        }
        _ => None,
    }
}

/// The preview of applying `requested`: exact argv, scope and undo for each
/// change, or the reason it may not be applied. Refuses a change that is not
/// offered (below its threshold, or an input unknown), the untracked cache
/// against a split index, and a boolean `core.fsmonitor` on git 2.35.1 or
/// older. A change already in place is a step that will not run, and says so.
pub fn plan_apply(
    report: &RepoTuningReport,
    env: GitEnv,
    common_dir: &str,
    requested: &[TuningChange],
) -> Result<TuningPlan, String> {
    if requested.is_empty() {
        return Err("Nothing was selected to apply".to_string());
    }
    if let Some(why) = &report.config_note {
        return Err(format!(
            "Nothing is applied while the config is unreadable: {why}"
        ));
    }
    let mut wanted: Vec<TuningChange> = Vec::new();
    for change in requested {
        if !wanted.contains(change) {
            wanted.push(*change);
        }
    }
    // Hazards first: they are refusals no threshold can excuse.
    let mut would_set: Vec<&str> = Vec::new();
    for change in &wanted {
        if already_in_place(*change, report).is_some() {
            continue;
        }
        match change {
            TuningChange::UntrackedCache => would_set.push("core.untrackedcache"),
            TuningChange::Fsmonitor => {
                if env.is_apple_git {
                    return Err(
                        "core.fsmonitor=true is refused on Apple Git: its fsmonitor--daemon \
                         lacks a cookie-wait timeout and deadlocks indefinitely under FSEvents \
                         pressure"
                            .to_string(),
                    );
                }
                if !env.at_least(FSMONITOR_BOOLEAN_MIN_GIT) {
                    return Err(format!(
                        "core.fsmonitor=true needs git {}.{}.{} or newer: older git reads the \
                         value as a hook path{}",
                        FSMONITOR_BOOLEAN_MIN_GIT.0,
                        FSMONITOR_BOOLEAN_MIN_GIT.1,
                        FSMONITOR_BOOLEAN_MIN_GIT.2,
                        if env.version.is_none() {
                            " (the installed git could not be checked)"
                        } else {
                            ""
                        }
                    ));
                }
                would_set.push("core.fsmonitor");
            }
            TuningChange::Maintenance => {}
        }
    }
    if let Some(conflict) = split_index_conflict(report, &would_set) {
        return Err(conflict);
    }
    let offers = recommend(report, env);
    let mut steps = Vec::new();
    for change in wanted {
        if let Some(why) = already_in_place(change, report) {
            let mut step = step_for(change, report);
            step.argv = Vec::new();
            step.skipped = Some(why);
            steps.push(step);
            continue;
        }
        if !offers.iter().any(|o| o.change == change) {
            return Err(format!(
                "{} is not offered for this repository: it is below its measured threshold, or \
                 something it depends on could not be read",
                change.title()
            ));
        }
        steps.push(step_for(change, report));
    }
    Ok(TuningPlan {
        common_dir: common_dir.to_string(),
        steps,
        timeout_secs: TUNING_APPLY_TIMEOUT_SECS,
    })
}

// ---------------------------------------------------------------------------
// Outcome
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TuningStepStatus {
    /// The command ran and git reported success.
    Applied,
    /// Already in place; nothing ran.
    Skipped,
    /// The command ran and failed, or timed out.
    Failed,
    /// An earlier step failed or the person stopped the run first.
    NotRun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuningStepResult {
    pub change: TuningChange,
    pub argv: Vec<String>,
    pub status: TuningStepStatus,
    /// Git's own words for a failure, or why a step was skipped.
    pub detail: Option<String>,
}

/// How a confirmed apply ended. A failed or timed-out step is a result, with
/// the steps before it still reported as applied: they were written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuningOutcome {
    /// The person stopped the run before it finished.
    pub cancelled: bool,
    /// This click joined an apply another click had already started here, and
    /// reports that apply's result.
    pub joined: bool,
    pub elapsed_ms: u64,
    pub results: Vec<TuningStepResult>,
    /// The detector's answer after the run.
    pub advice: TuningAdvice,
}
