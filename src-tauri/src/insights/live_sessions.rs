//! Live agent sessions, and the worktree each one is working in.
//!
//! Worktree layout (`.claude/worktrees/<slug>`) says where an agent *was
//! given* a checkout; it says nothing about how many agents are running in
//! one. Two sessions in the same checkout share one layout label — or none,
//! in the main checkout — so a collision scan that only compares worktrees
//! reads them as clean. This module answers the other half: which agent
//! processes are alive right now, and which worktree each one's directory
//! sits in.
//!
//! Sessions are found by the host-load process scan
//! (`sysload::procscan`): a Claude Code or Codex process is recognised by its
//! executable, wherever it was started and whichever `CLAUDE_CONFIG_DIR` it
//! registered under. Claude Code's own registry (`<config>/sessions/*.json`)
//! only adds what the process table cannot say — the entrypoint and the
//! agent's last-reported status. Counting from that registry undercounted:
//! a second account's config directory, or a session that never wrote an
//! entry, was invisible (5 of 7 live sessions counted, 2026-10-09).
//!
//! Each kind reports whether it could look. Where there is no process scan
//! (any platform but macOS, Linux and 64-bit Windows) the registry is the
//! detector again, and a kind with no detector
//! is reported as unknown, never as zero sessions: "we cannot see Codex
//! sessions" and "no Codex session is running" are different facts.

use super::{LiveKindStatus, LiveSession, LiveSessionFacet, LiveSessionNode, LiveWorktree};
use crate::alerts::{HubSessionState, HubStateRead, HubStateSnapshot};
use crate::workbench::process_birth::{self, Liveness};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Registry entries one probe will read. Claude Code prunes its registry as
/// sessions exit, so a real one holds tens of entries; past this the kind is
/// reported `truncated` rather than silently sampled.
const MAX_REGISTRY_ENTRIES: usize = 1024;
/// Largest registry entry read. A real one is well under 1 KiB.
const MAX_ENTRY_BYTES: u64 = 64 * 1024;
/// How far a process's kernel-recorded birth may trail the wall-clock
/// `startedAt` its session wrote and still be the same process.
///
/// The two come from different clocks — the kernel derives start time from
/// boot time, the agent reads the wall clock — and they disagree by
/// milliseconds. Without slack a session that registered the instant it
/// started reads as a pid reuse, which turns a live session into "gone": the
/// unsafe direction. A pid reused within these seconds is still missed, but
/// only a session that died and had its pid recycled that fast.
const BIRTH_CLOCK_SLACK_NANOS: u128 = 5_000_000_000;

/// Agent kinds the registry fallback (a platform with no process scan) has no
/// way to observe.
///
/// Codex keeps rollout logs under `~/.codex/sessions`, which record that a
/// session happened, not that it is running or where. Listing it here is
/// what makes its absence from the fallback's counts an explicit "unknown".
const UNOBSERVABLE_KINDS: &[(&str, &str)] = &[
    (
        "codex",
        "Codex keeps no registry of running sessions that GitPulse can read, so its live sessions cannot be counted",
    ),
    (
        "antigravity",
        "Antigravity keeps no registry of running sessions that GitPulse can read, so its live sessions cannot be counted",
    ),
    (
        "devcouncil",
        "DevCouncil keeps no registry of running sessions that GitPulse can read, so its live sessions cannot be counted",
    ),
    (
        "manvi",
        "Manvi keeps no registry of running sessions that GitPulse can read, so its live sessions cannot be counted",
    ),
    (
        "cursor",
        "Cursor keeps no process-indexed registry of running sessions that GitPulse can read without a process scan, so its live sessions cannot be counted",
    ),
];

/// What one detector saw, before attribution to any repository.
#[derive(Debug, Clone, Default)]
pub(crate) struct KindObservation {
    pub kind: String,
    /// Whether the detector could look at all.
    pub ok: bool,
    pub error: String,
    /// Sessions established to be running.
    pub live: Vec<LiveSession>,
    /// Entries that could not be read, or whose process could not be judged
    /// alive or gone. The cwd is kept when it was readable, so attribution
    /// can still say "possibly in this worktree"; `None` could be anywhere.
    pub unverified: Vec<Option<String>>,
    /// True when the registry held more entries than one probe reads.
    pub truncated: bool,
    /// Additional workspace roots per PID (multi-workspace Antigravity IDE).
    pub(crate) workspace_paths_by_pid: HashMap<u32, Vec<String>>,
    /// Additional workspace roots per canonical lowercase `session_id`.
    pub(crate) workspace_paths_by_sid: HashMap<String, Vec<String>>,
}

/// Every detector's observation. Repository-independent, so one probe can
/// serve the agents facet and the collision scan of the same snapshot.
pub(crate) type Observation = Vec<KindObservation>;

/// One entry of Claude Code's session registry, `<config>/sessions/<pid>.json`.
///
/// Only the fields read here are declared. The registry belongs to Claude
/// Code, so an entry missing `pid` or `cwd` is unreadable — counted as
/// unverified — rather than guessed at.
#[derive(Deserialize)]
struct ClaudeRegistryEntry {
    pid: u32,
    cwd: String,
    /// Milliseconds since the Unix epoch when the session registered. A
    /// process holding `pid` that started after this is a reuse of the pid.
    #[serde(rename = "startedAt")]
    started_at: u64,
    #[serde(default)]
    entrypoint: String,
    #[serde(default)]
    status: String,
    #[serde(default, rename = "sessionId")]
    session_id: String,
    #[serde(default, rename = "procStart")]
    proc_start: String,
}

/// Names a JSON file a debug build reads its whole [`Observation`] from instead
/// of looking at this machine. A test that drives a binary end to end
/// (`waylode-mcp call …`) cannot hand it an observation, and the host's process
/// table belongs to whatever else is running: one Manvi session elsewhere on
/// the machine that the scan could not place turned the insights scale suite's
/// collision check into exit 3 (2026-11-30). Release builds never read it.
#[cfg(debug_assertions)]
const OBSERVATION_FIXTURE_ENV: &str = "WAYLODE_TEST_SESSION_OBSERVATION";

/// One kind of a fixture [`Observation`]: `[{"kind": "manvi", "ok": true,
/// "unverified": [null]}, …]`. Everything but `kind` and `ok` defaults to
/// empty, and an unknown field is refused rather than ignored.
#[cfg(debug_assertions)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureKind {
    kind: String,
    ok: bool,
    #[serde(default)]
    error: String,
    #[serde(default)]
    live: Vec<LiveSession>,
    #[serde(default)]
    unverified: Vec<Option<String>>,
    #[serde(default)]
    truncated: bool,
}

/// The observation in `path`. A fixture that cannot be read or parsed is a
/// failed scan for every kind, never an empty (quiet) one.
#[cfg(debug_assertions)]
fn fixture_observation(path: &Path) -> Observation {
    let parsed = std::fs::read(path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| {
            serde_json::from_slice::<Vec<FixtureKind>>(&bytes).map_err(|error| error.to_string())
        });
    match parsed {
        Ok(kinds) => kinds
            .into_iter()
            .map(|k| KindObservation {
                kind: k.kind,
                ok: k.ok,
                error: k.error,
                live: k.live,
                unverified: k.unverified,
                truncated: k.truncated,
                ..KindObservation::default()
            })
            .collect(),
        Err(error) => failed_scan(&format!(
            "the session fixture {} is unreadable: {error}",
            path.display()
        )),
    }
}

/// Observes every agent kind on this machine.
pub(crate) fn observe() -> Observation {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os(OBSERVATION_FIXTURE_ENV) {
        return fixture_observation(Path::new(&path));
    }
    let configs = crate::workbench::conversation::claude_config_dirs();
    let registries: Vec<PathBuf> = configs
        .dirs
        .iter()
        .map(|dir| dir.join("sessions"))
        .collect();
    match crate::sysload::procscan::observe_sessions_with_roots() {
        Ok(scanned) => {
            let reg = read_claude_registry_snapshot(&registries, None);
            let agy_snap = crate::workbench::conversation::discover_antigravity_sessions();
            let codex_reg = read_codex_registry_snapshot(codex_sessions_dir().as_deref());
            let cursor_reg =
                read_cursor_registry_snapshot(cursor_workspace_storage_dir().as_deref());
            let manvi_reg = read_manvi_registry_snapshot(manvi_sessions_dir_default().as_deref());
            from_scan_snapshot_with(
                &scanned.scan.sessions,
                scanned.scan.caller,
                &reg,
                &agy_snap,
                &codex_reg,
                &cursor_reg,
                &manvi_reg,
                &scanned.workspace_roots,
            )
        }
        // A scan that exists and failed is a failed detector; falling back to
        // the registry would report its undercount as if it were the answer.
        Err(error) if crate::sysload::procscan::SCAN_SUPPORTED => failed_scan(&error),
        Err(_) => observe_registries(
            &registries,
            configs.error.as_deref(),
            &process_birth::running_since,
        ),
    }
}

/// The kinds the process scan observes.
const SCANNED_KINDS: [crate::sysload::AgentKind; 6] = [
    crate::sysload::AgentKind::Claude,
    crate::sysload::AgentKind::Codex,
    crate::sysload::AgentKind::Antigravity,
    crate::sysload::AgentKind::DevCouncil,
    crate::sysload::AgentKind::Manvi,
    crate::sysload::AgentKind::Cursor,
];

/// Turns the process scan's sessions into per-kind observations, enriched
/// from Claude Code's registries at `claude_sessions` (one per config
/// directory) where an entry names the same process.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn from_scan(
    sessions: &[crate::sysload::AgentSession],
    claude_sessions: &[PathBuf],
) -> Observation {
    from_scan_with(sessions, None, claude_sessions)
}

pub(crate) fn from_scan_with(
    sessions: &[crate::sysload::AgentSession],
    caller: Option<crate::sysload::CallerIdentity>,
    claude_sessions: &[PathBuf],
) -> Observation {
    let reg = read_claude_registry_snapshot(claude_sessions, None);
    let agy_snap = crate::workbench::conversation::AntigravityDiscoverySnapshot::default();
    let codex_reg = CodexRegistrySnapshot::default();
    let cursor_reg = CursorRegistrySnapshot::default();
    let manvi_reg = ManviRegistrySnapshot::default();
    let empty_roots = HashMap::new();
    from_scan_snapshot_with(
        sessions,
        caller,
        &reg,
        &agy_snap,
        &codex_reg,
        &cursor_reg,
        &manvi_reg,
        &empty_roots,
    )
}

#[cfg(test)]
pub(crate) fn from_scan_with_provider_registries(
    sessions: &[crate::sysload::AgentSession],
    caller: Option<crate::sysload::CallerIdentity>,
    claude_sessions: &[PathBuf],
    codex_sessions: Option<&Path>,
    cursor_storage: Option<&Path>,
    manvi_sessions: Option<&Path>,
) -> Observation {
    let reg = read_claude_registry_snapshot(claude_sessions, None);
    let agy_snap = crate::workbench::conversation::AntigravityDiscoverySnapshot::default();
    let codex_reg = read_codex_registry_snapshot(codex_sessions);
    let cursor_reg = read_cursor_registry_snapshot(cursor_storage);
    let manvi_reg = read_manvi_registry_snapshot(manvi_sessions);
    let empty_roots = HashMap::new();
    from_scan_snapshot_with(
        sessions,
        caller,
        &reg,
        &agy_snap,
        &codex_reg,
        &cursor_reg,
        &manvi_reg,
        &empty_roots,
    )
}

fn agy_birth_matches(
    start_us: u64,
    proc_start_ns: Option<u64>,
    updated_at_ms: Option<u64>,
) -> bool {
    if start_us == 0 {
        return true;
    }
    let start_ns = u128::from(start_us) * 1_000;
    if let Some(ns) = proc_start_ns.filter(|&v| v > 0) {
        let recorded = u128::from(ns);
        return start_ns.abs_diff(recorded) <= BIRTH_CLOCK_SLACK_NANOS;
    }
    if let Some(ms) = updated_at_ms {
        return start_ns <= u128::from(ms) * 1_000_000 + BIRTH_CLOCK_SLACK_NANOS;
    }
    true
}

fn agy_workspace_overlaps(
    proc_roots: &[String],
    proc_cwd: Option<&str>,
    discovered: &crate::workbench::conversation::DiscoveredAntigravitySession,
) -> bool {
    let mut candidates: Vec<PathBuf> = proc_roots.iter().map(|p| comparable(p)).collect();
    if let Some(cwd) = proc_cwd.filter(|c| *c != "/") {
        candidates.push(comparable(cwd));
    }
    if candidates.is_empty() {
        return false;
    }
    let disc_paths: Vec<PathBuf> = discovered
        .workspace_paths
        .iter()
        .chain(discovered.cwd.iter())
        .map(|p| comparable(p))
        .collect();
    candidates.iter().any(|c| {
        disc_paths
            .iter()
            .any(|d| c.starts_with(d) || d.starts_with(c))
    })
}

fn push_unique_paths(target: &mut Vec<String>, paths: impl IntoIterator<Item = String>) {
    for p in paths {
        if !p.is_empty() && !target.iter().any(|existing| existing == &p) {
            target.push(p);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn from_scan_snapshot_with(
    sessions: &[crate::sysload::AgentSession],
    caller: Option<crate::sysload::CallerIdentity>,
    reg: &ClaudeRegistrySnapshot,
    agy_snap: &crate::workbench::conversation::AntigravityDiscoverySnapshot,
    codex_reg: &CodexRegistrySnapshot,
    cursor_reg: &CursorRegistrySnapshot,
    manvi_reg: &ManviRegistrySnapshot,
    proc_workspace_roots: &HashMap<i32, Vec<PathBuf>>,
) -> Observation {
    use crate::sysload::AgentKind;
    use crate::workbench::conversation::DiscoveredAntigravitySession;

    let mut kinds: Vec<KindObservation> = SCANNED_KINDS
        .iter()
        .map(|kind| KindObservation {
            kind: kind.name().into(),
            ok: true,
            ..KindObservation::default()
        })
        .collect();

    // Match Antigravity process rows against discovered Antigravity sessions
    // (1: exact PID + start_us from `agy-workspaces/*.json`, 2: unambiguous
    // `presence/*.lock` fallback, 3: unambiguous recent `brain/<uuid>/` fallback).
    let mut agy_matched: HashMap<i32, &DiscoveredAntigravitySession> = HashMap::new();
    let mut agy_brain_matched: HashMap<i32, &str> = HashMap::new();
    let mut claimed_sids: HashSet<String> = HashSet::new();

    let agy_procs: Vec<&crate::sysload::AgentSession> = sessions
        .iter()
        .filter(|s| {
            s.kind == AgentKind::Antigravity && u32::try_from(s.pid).is_ok() && s.cwd.is_some()
        })
        .collect();

    // Pass 1: exact PID + birth match from `agy-workspaces/<uuid>.json`.
    for s in &agy_procs {
        let Ok(pid_u32) = u32::try_from(s.pid) else {
            continue;
        };
        if let Some(best) = agy_snap
            .sessions
            .iter()
            .filter(|d| {
                d.pid == Some(pid_u32)
                    && !claimed_sids.contains(&d.session_id)
                    && agy_birth_matches(s.start_us, d.proc_start_ns, d.updated_at_ms)
            })
            .max_by(|a, b| {
                a.presence_locked
                    .cmp(&b.presence_locked)
                    .then_with(|| a.updated_at_ms.cmp(&b.updated_at_ms))
                    .then_with(|| a.lock_mtime_ms.cmp(&b.lock_mtime_ms))
                    .then_with(|| b.session_id.cmp(&a.session_id))
            })
        {
            claimed_sids.insert(best.session_id.clone());
            agy_matched.insert(s.pid, best);
        }
    }

    // Pass 2: unambiguous `presence/*.lock` matching for unmatched Antigravity processes.
    for ide_hosted in [true, false] {
        let unmatched: Vec<&&crate::sysload::AgentSession> = agy_procs
            .iter()
            .filter(|s| s.ide_hosted == ide_hosted && !agy_matched.contains_key(&s.pid))
            .collect();
        if unmatched.is_empty() {
            continue;
        }
        // First match by overlapping workspace roots when unique.
        for s in &unmatched {
            let roots: Vec<String> = proc_workspace_roots
                .get(&s.pid)
                .map(|v| v.iter().map(|p| p.to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            let overlapping: Vec<&DiscoveredAntigravitySession> = agy_snap
                .sessions
                .iter()
                .filter(|d| {
                    d.presence_locked
                        && d.is_cli_home == !ide_hosted
                        && !claimed_sids.contains(&d.session_id)
                        && d.pid.is_none()
                        && agy_workspace_overlaps(&roots, s.cwd.as_deref(), d)
                })
                .collect();
            if overlapping.len() == 1 {
                let d = overlapping[0];
                claimed_sids.insert(d.session_id.clone());
                agy_matched.insert(s.pid, d);
            }
        }
        // If exactly 1 unmatched process of this flavor remains and 1 unclaimed
        // locked session of this flavor exists (or 1+ for IDE where extra tabs
        // are surfaced by `augment_ide_peers`), attach unambiguously.
        let remaining: Vec<&&crate::sysload::AgentSession> = unmatched
            .into_iter()
            .filter(|s| !agy_matched.contains_key(&s.pid))
            .collect();
        if remaining.len() == 1 {
            let s = remaining[0];
            let locked_pool: Vec<&DiscoveredAntigravitySession> = agy_snap
                .sessions
                .iter()
                .filter(|d| {
                    d.presence_locked
                        && d.is_cli_home == !ide_hosted
                        && !claimed_sids.contains(&d.session_id)
                        && d.pid.is_none()
                })
                .collect();
            if locked_pool.len() == 1 || (ide_hosted && !locked_pool.is_empty()) {
                let d = locked_pool[0];
                claimed_sids.insert(d.session_id.clone());
                agy_matched.insert(s.pid, d);
            } else if locked_pool.is_empty() && s.start_us > 0 {
                // Pass 3: unambiguous recent `<agy_home>/brain/<uuid>/` fallback
                // (for lockless/pre-lock environments such as Windows).
                let start_ms = s.start_us / 1_000;
                let recent_brains: Vec<&str> = agy_snap
                    .brain_candidates
                    .iter()
                    .filter(|b| {
                        b.is_cli_home == !ide_hosted
                            && !claimed_sids.contains(&b.session_id)
                            && b.modified_ms.is_some_and(|m| m + 5_000 >= start_ms)
                    })
                    .map(|b| b.session_id.as_str())
                    .collect();
                if recent_brains.len() == 1 {
                    let sid = recent_brains[0];
                    claimed_sids.insert(sid.to_string());
                    agy_brain_matched.insert(s.pid, sid);
                }
            }
        }
    }

    let mut claimed_codex_sids: HashSet<String> = HashSet::new();
    let mut claimed_cursor_sids: HashSet<String> = HashSet::new();

    for session in sessions {
        let Some(seen) = kinds.iter_mut().find(|k| k.kind == session.kind.name()) else {
            continue;
        };
        let (Ok(pid), Some(cwd)) = (u32::try_from(session.pid), session.cwd.as_ref()) else {
            // Running, but where is unknown: possibly in any repository.
            seen.unverified.push(None);
            continue;
        };
        // The entry describes this process only if the process was already
        // running when the entry was written; a later process on the same pid
        // is a reuse and inherits nothing from it.
        let entry = (session.kind == AgentKind::Claude)
            .then(|| reg.matching_entry(pid, session.start_us).map(|r| &r.entry))
            .flatten();
        let agy_match = (session.kind == AgentKind::Antigravity)
            .then(|| agy_matched.get(&session.pid).copied())
            .flatten();
        let agy_brain_sid = (session.kind == AgentKind::Antigravity)
            .then(|| agy_brain_matched.get(&session.pid).copied())
            .flatten();
        let codex_match = (session.kind == AgentKind::Codex)
            .then(|| codex_reg.matching_entry(pid, cwd, session.start_us, &claimed_codex_sids))
            .flatten();
        if let Some(m) = codex_match {
            claimed_codex_sids.insert(m.session_id.to_ascii_lowercase());
        }
        let cursor_match = (session.kind == AgentKind::Cursor)
            .then(|| {
                let roots = proc_workspace_roots
                    .get(&session.pid)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                cursor_reg.matching_entry(cwd, roots, session.start_us, &claimed_cursor_sids)
            })
            .flatten();
        if let Some(m) = cursor_match {
            claimed_cursor_sids.insert(m.session_id.to_ascii_lowercase());
        }
        let manvi_match = (session.kind == AgentKind::Manvi)
            .then(|| manvi_reg.matching_entry(pid, session.start_us))
            .flatten();
        let session_id = entry
            .and_then(|e| nonempty(&e.session_id))
            .or_else(|| agy_match.map(|m| m.session_id.clone()))
            .or_else(|| agy_brain_sid.map(str::to_string))
            .or_else(|| codex_match.map(|m| m.session_id.clone()))
            .or_else(|| cursor_match.map(|m| m.session_id.clone()))
            .or_else(|| manvi_match.map(|m| m.session_id.clone()));
        let registry_cwd = entry
            .map(|e| e.cwd.clone())
            .or_else(|| {
                agy_match.and_then(|m| m.cwd.clone().or_else(|| m.workspace_paths.first().cloned()))
            })
            .or_else(|| codex_match.map(|m| m.cwd.clone()))
            .or_else(|| cursor_match.map(|m| m.workspace_path.clone()))
            .or_else(|| manvi_match.map(|m| m.cwd.clone()));
        let entrypoint = if let Some(e) = entry {
            e.entrypoint.clone()
        } else if let Some(m) = agy_match {
            m.surface.clone().unwrap_or_else(|| {
                if session.ide_hosted {
                    "ide".into()
                } else {
                    "cli".into()
                }
            })
        } else if session.kind == AgentKind::Antigravity {
            if session.ide_hosted {
                "ide".into()
            } else {
                "cli".into()
            }
        } else if let Some(m) = manvi_match {
            m.entrypoint.clone()
        } else if cursor_match.is_some() {
            "ide".into()
        } else {
            String::new()
        };

        let mut extra_roots: Vec<String> = Vec::new();
        if let Some(roots) = proc_workspace_roots.get(&session.pid) {
            push_unique_paths(
                &mut extra_roots,
                roots.iter().map(|p| p.to_string_lossy().into_owned()),
            );
        }
        if let Some(m) = agy_match {
            push_unique_paths(&mut extra_roots, m.workspace_paths.iter().cloned());
            if let Some(ref c) = m.cwd {
                push_unique_paths(&mut extra_roots, std::iter::once(c.clone()));
            }
        }
        if !extra_roots.is_empty() {
            seen.workspace_paths_by_pid.insert(pid, extra_roots.clone());
            if let Some(ref sid) = session_id {
                seen.workspace_paths_by_sid
                    .insert(sid.to_ascii_lowercase(), extra_roots);
            }
        }

        let is_caller =
            caller.is_some_and(|c| c.pid == session.pid && c.start_us == session.start_us);
        seen.live.push(LiveSession {
            kind: session.kind.name().into(),
            pid,
            entrypoint,
            status: entry.map(|e| e.status.clone()).unwrap_or_default(),
            cwd: cwd.clone(),
            tree: session.tree.clone(),
            run_id: session.run_id.clone(),
            parent_pid: session.parent_pid.and_then(|pid| u32::try_from(pid).ok()),
            session_id,
            proc_start: entry.and_then(|e| nonempty(&e.proc_start)),
            registry_cwd,
            start_us: (session.start_us > 0).then_some(session.start_us),
            is_caller,
            ide_hosted: session.ide_hosted,
            terminal_session_id: session.terminal_session_id.clone(),
        });
    }
    kinds
}

fn failed_scan(error: &str) -> Observation {
    SCANNED_KINDS
        .iter()
        .map(|kind| KindObservation {
            kind: kind.name().into(),
            error: format!("the process table could not be scanned: {error}"),
            ..KindObservation::default()
        })
        .collect()
}

struct ClaudeRegistryRecord {
    entry: ClaudeRegistryEntry,
    mtime_ms: Option<u64>,
}

#[derive(Default)]
struct ClaudeRegistrySnapshot {
    entries: HashMap<u32, ClaudeRegistryRecord>,
    corrupt_pids: HashSet<u32>,
    has_unkeyed_corrupt: bool,
    errors: Vec<String>,
}

impl ClaudeRegistrySnapshot {
    fn matching_entry(&self, pid: u32, start_us: u64) -> Option<&ClaudeRegistryRecord> {
        self.entries.get(&pid).filter(|rec| {
            u128::from(start_us) * 1_000
                <= u128::from(rec.entry.started_at) * 1_000_000 + BIRTH_CLOCK_SLACK_NANOS
        })
    }

    fn has_corruption_for(&self, pid: u32) -> bool {
        self.has_unkeyed_corrupt || self.corrupt_pids.contains(&pid) || !self.errors.is_empty()
    }

    fn degraded_error(&self) -> Option<String> {
        if !self.errors.is_empty() {
            return Some(self.errors.join("; "));
        }
        if !self.corrupt_pids.is_empty() || self.has_unkeyed_corrupt {
            return Some(
                "one or more Claude session registry entries are unreadable or corrupt".into(),
            );
        }
        None
    }
}

fn system_time_ms(ts: SystemTime) -> Option<u64> {
    ts.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
}

fn read_claude_registry_snapshot(
    dirs: &[PathBuf],
    discovery_error: Option<&str>,
) -> ClaudeRegistrySnapshot {
    let mut out = ClaudeRegistrySnapshot::default();
    if let Some(error) = discovery_error {
        out.errors.push(error.to_owned());
    }
    for dir in dirs {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                out.errors
                    .push(format!("cannot read {}: {error}", dir.display()));
                continue;
            }
        };
        let mut paths = Vec::new();
        for item in entries {
            match item {
                Ok(entry) => {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "json") {
                        paths.push(path);
                    }
                }
                Err(error) => {
                    out.errors
                        .push(format!("cannot list {}: {error}", dir.display()));
                    break;
                }
            }
        }
        paths.sort();
        if paths.len() > MAX_REGISTRY_ENTRIES {
            out.errors.push(format!(
                "{} holds more than {MAX_REGISTRY_ENTRIES} entries; truncated",
                dir.display()
            ));
            paths.truncate(MAX_REGISTRY_ENTRIES);
        }
        for path in paths {
            match read_entry(&path) {
                Ok(parsed) => {
                    let mtime_ms = std::fs::metadata(&path)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(system_time_ms);
                    let replace = out
                        .entries
                        .get(&parsed.pid)
                        .is_none_or(|prev| parsed.started_at >= prev.entry.started_at);
                    if replace {
                        out.entries.insert(
                            parsed.pid,
                            ClaudeRegistryRecord {
                                entry: parsed,
                                mtime_ms,
                            },
                        );
                    }
                }
                Err(_) => {
                    let parsed_pid = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .and_then(|s| s.parse::<u32>().ok());
                    if let Some(pid) = parsed_pid {
                        out.corrupt_pids.insert(pid);
                    } else {
                        out.has_unkeyed_corrupt = true;
                    }
                }
            }
        }
    }
    out
}

/// [`observe`]'s registry fallback, for a platform with no process scan, with
/// one registry directory and the liveness probe as arguments, so tests can
/// point it at a fixture registry.
#[cfg(test)]
pub(crate) fn observe_with(
    claude_sessions: Option<&Path>,
    alive: &dyn Fn(u32, u128) -> Liveness,
) -> Observation {
    let dirs: Vec<PathBuf> = claude_sessions.map(Path::to_path_buf).into_iter().collect();
    observe_registries(&dirs, None, alive)
}

/// Observes every agent kind, reading Claude Code's registry from each of
/// `claude_sessions` and merging them into one `claude` observation.
///
/// The merge keeps the strictest reading: the kind is `ok` only when every
/// directory was read, entries count as truncated if any directory was, and
/// `discovery_error` (the config-directory list itself could not be completed)
/// fails the kind so a missed directory never reads as a clean zero.
pub(crate) fn observe_registries(
    claude_sessions: &[PathBuf],
    discovery_error: Option<&str>,
    alive: &dyn Fn(u32, u128) -> Liveness,
) -> Observation {
    let mut claude = KindObservation {
        kind: "claude".into(),
        ok: true,
        ..KindObservation::default()
    };
    if claude_sessions.is_empty() {
        claude.ok = false;
        claude.error = "no home directory to find Claude Code's session registry in".into();
    }
    let mut errors: Vec<String> = discovery_error.map(str::to_string).into_iter().collect();
    for dir in claude_sessions {
        let one = read_claude_registry(dir, alive);
        claude.ok &= one.ok;
        if !one.error.is_empty() {
            errors.push(one.error);
        }
        claude.truncated |= one.truncated;
        for session in one.live {
            // One session registers in one directory; a repeat is the same
            // directory reached through two spellings.
            if !claude
                .live
                .iter()
                .any(|s| s.pid == session.pid && s.cwd == session.cwd)
            {
                claude.live.push(session);
            }
        }
        claude.unverified.extend(one.unverified);
    }
    if discovery_error.is_some() {
        claude.ok = false;
    }
    if !errors.is_empty() {
        claude.error = errors.join("; ");
    }
    let mut kinds = vec![claude];
    for (kind, why) in UNOBSERVABLE_KINDS {
        kinds.push(KindObservation {
            kind: (*kind).into(),
            error: (*why).into(),
            ..KindObservation::default()
        });
    }
    enrich_fallback_provider_registries(
        &mut kinds,
        codex_sessions_dir().as_deref(),
        cursor_workspace_storage_dir().as_deref(),
        manvi_sessions_dir_default().as_deref(),
        alive,
    );
    kinds
}

/// [`observe_registries`] with explicit Codex, Cursor, and Manvi registry
/// directories for deterministic tests on fallback platforms.
#[cfg(test)]
pub(crate) fn observe_registries_with(
    claude_sessions: &[PathBuf],
    discovery_error: Option<&str>,
    codex_sessions: Option<&Path>,
    cursor_storage: Option<&Path>,
    manvi_sessions: Option<&Path>,
    alive: &dyn Fn(u32, u128) -> Liveness,
) -> Observation {
    let mut kinds = observe_registries(claude_sessions, discovery_error, alive);
    for kind in &mut kinds {
        if matches!(kind.kind.as_str(), "codex" | "cursor" | "manvi") {
            kind.live.clear();
            kind.unverified.clear();
        }
    }
    enrich_fallback_provider_registries(
        &mut kinds,
        codex_sessions,
        cursor_storage,
        manvi_sessions,
        alive,
    );
    kinds
}

fn enrich_fallback_provider_registries(
    kinds: &mut [KindObservation],
    codex_sessions: Option<&Path>,
    cursor_storage: Option<&Path>,
    manvi_sessions: Option<&Path>,
    alive: &dyn Fn(u32, u128) -> Liveness,
) {
    let codex_reg = read_codex_registry_snapshot(codex_sessions);
    if let Some(codex_kind) = kinds.iter_mut().find(|k| k.kind == "codex") {
        for rec in &codex_reg.entries {
            let Some(pid) = rec.pid.filter(|&p| p > 0) else {
                continue;
            };
            let Some(ts_ns) = rec.reference_time_ns() else {
                continue;
            };
            let instant = ts_ns.saturating_add(BIRTH_CLOCK_SLACK_NANOS);
            if matches!(alive(pid, instant), Liveness::Alive)
                && !codex_kind
                    .live
                    .iter()
                    .any(|s| s.pid == pid && s.session_id.as_deref() == Some(&rec.session_id))
            {
                codex_kind.live.push(LiveSession {
                    kind: "codex".into(),
                    pid,
                    entrypoint: "cli".into(),
                    status: String::new(),
                    cwd: rec.cwd.clone(),
                    tree: None,
                    run_id: None,
                    parent_pid: None,
                    session_id: Some(rec.session_id.clone()),
                    proc_start: None,
                    registry_cwd: Some(rec.cwd.clone()),
                    start_us: rec.proc_start_ns.filter(|&ns| ns > 0).map(|ns| ns / 1_000),
                    is_caller: false,
                    ide_hosted: false,
                    terminal_session_id: None,
                });
            }
        }
    }

    let cursor_reg = read_cursor_registry_snapshot(cursor_storage);
    if let Some(cursor_kind) = kinds.iter_mut().find(|k| k.kind == "cursor") {
        for rec in &cursor_reg.entries {
            let Some(pid) = rec.pid.filter(|&p| p > 0) else {
                continue;
            };
            let Some(ts_ns) = rec.reference_time_ns() else {
                continue;
            };
            let instant = ts_ns.saturating_add(BIRTH_CLOCK_SLACK_NANOS);
            if matches!(alive(pid, instant), Liveness::Alive)
                && !cursor_kind
                    .live
                    .iter()
                    .any(|s| s.pid == pid && s.session_id.as_deref() == Some(&rec.session_id))
            {
                cursor_kind.live.push(LiveSession {
                    kind: "cursor".into(),
                    pid,
                    entrypoint: "ide".into(),
                    status: String::new(),
                    cwd: rec.workspace_path.clone(),
                    tree: None,
                    run_id: None,
                    parent_pid: None,
                    session_id: Some(rec.session_id.clone()),
                    proc_start: None,
                    registry_cwd: Some(rec.workspace_path.clone()),
                    start_us: rec.proc_start_ns.filter(|&ns| ns > 0).map(|ns| ns / 1_000),
                    is_caller: false,
                    ide_hosted: true,
                    terminal_session_id: None,
                });
            }
        }
    }

    let manvi_reg = read_manvi_registry_snapshot(manvi_sessions);
    if let Some(manvi_kind) = kinds.iter_mut().find(|k| k.kind == "manvi") {
        for rec in manvi_reg.entries.values() {
            let Some(ts_ns) = rec.reference_time_ns() else {
                continue;
            };
            let instant = ts_ns.saturating_add(BIRTH_CLOCK_SLACK_NANOS);
            if matches!(alive(rec.pid, instant), Liveness::Alive)
                && !manvi_kind
                    .live
                    .iter()
                    .any(|s| s.pid == rec.pid && s.session_id.as_deref() == Some(&rec.session_id))
            {
                manvi_kind.live.push(LiveSession {
                    kind: "manvi".into(),
                    pid: rec.pid,
                    entrypoint: rec.entrypoint.clone(),
                    status: String::new(),
                    cwd: rec.cwd.clone(),
                    tree: None,
                    run_id: None,
                    parent_pid: None,
                    session_id: Some(rec.session_id.clone()),
                    proc_start: None,
                    registry_cwd: Some(rec.cwd.clone()),
                    start_us: rec.proc_start_ns.filter(|&ns| ns > 0).map(|ns| ns / 1_000),
                    is_caller: false,
                    ide_hosted: false,
                    terminal_session_id: None,
                });
            }
        }
    }
}

/* ── Native provider session registries (Codex, Cursor, Manvi) ───────────── */

/// Maximum subdirectories scanned when walking nested Codex rollout directories
/// (`~/.codex/sessions/YYYY/MM/DD/*.jsonl`) or Cursor workspace storage hashes.
const MAX_PROVIDER_WALK_DEPTH: usize = 4;
/// Maximum `state.vscdb` file size opened for read-only Cursor state lookups.
const MAX_CURSOR_VSCDB_BYTES: u64 = 64 * 1024 * 1024;

#[cfg(not(test))]
fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

fn codex_sessions_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home).join("sessions"));
    }
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        user_home_dir().map(|h| h.join(".codex").join("sessions"))
    }
}

fn cursor_workspace_storage_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CURSOR_WORKSPACE_STORAGE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("CURSOR_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("User").join("workspaceStorage"));
    }
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        #[cfg(target_os = "macos")]
        {
            user_home_dir().map(|h| {
                h.join("Library")
                    .join("Application Support")
                    .join("Cursor")
                    .join("User")
                    .join("workspaceStorage")
            })
        }
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("APPDATA")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .map(|app| app.join("Cursor").join("User").join("workspaceStorage"))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| user_home_dir().map(|h| h.join(".config")))
                .map(|cfg| cfg.join("Cursor").join("User").join("workspaceStorage"))
        }
    }
}

fn manvi_sessions_dir_default() -> Option<PathBuf> {
    crate::workbench::conversation::waylode_config_dir()
        .map(|cfg| crate::workbench::conversation::manvi_sessions_dir(&cfg))
}

/// Validates process birth timestamp against a registry record's recorded
/// `proc_start_ns` or wall-clock `timestamp_ms` using [`BIRTH_CLOCK_SLACK_NANOS`].
/// A process that started strictly after the registry entry was written (beyond
/// clock slack) is a PID reuse and must not inherit the old session ID.
fn birth_matches_registry(
    start_us: u64,
    proc_start_ns: Option<u64>,
    timestamp_ms: Option<u64>,
) -> bool {
    if start_us == 0 {
        return true;
    }
    let start_ns = u128::from(start_us) * 1_000;
    if let Some(ns) = proc_start_ns.filter(|&v| v > 0) {
        return start_ns.abs_diff(u128::from(ns)) <= BIRTH_CLOCK_SLACK_NANOS;
    }
    if let Some(ms) = timestamp_ms.filter(|&v| v > 0) {
        return start_ns <= u128::from(ms) * 1_000_000 + BIRTH_CLOCK_SLACK_NANOS;
    }
    false
}

/// Parses an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SS(.fff)Z`) into epoch
/// milliseconds without external date-parsing dependencies. Returns `None` on
/// any unrecognised format so third-party schema changes fail open.
fn parse_iso8601_utc_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let s = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))?;
    let (date_part, time_part) = s.split_once('T').or_else(|| s.split_once(' '))?;
    let mut d = date_part.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hms, frac) = match time_part.split_once('.') {
        Some((h, f)) => (h, Some(f)),
        None => (time_part, None),
    };
    let mut t = hms.split(':');
    let hour: u64 = t.next()?.parse().ok()?;
    let min: u64 = t.next()?.parse().ok()?;
    let sec: u64 = t.next()?.parse().ok()?;
    if t.next().is_some() || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let millis: u64 = match frac {
        Some(f) if !f.is_empty() => {
            let digits: String = f.chars().take(3).collect();
            let val: u64 = digits.parse().ok()?;
            match digits.len() {
                1 => val * 100,
                2 => val * 10,
                _ => val,
            }
        }
        _ => 0,
    };
    // Howard Hinnant's civil-from-days inverse for UTC epoch seconds.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    let secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + min * 60 + sec)?;
    secs.checked_mul(1_000)?.checked_add(millis)
}

fn json_timestamp_ms(value: Option<&serde_json::Value>) -> Option<u64> {
    let val = value?;
    if let Some(n) = val.as_u64() {
        // Values under 10^11 are seconds since epoch; normalize to milliseconds.
        return Some(if n > 0 && n < 100_000_000_000 {
            n.saturating_mul(1_000)
        } else {
            n
        });
    }
    val.as_str().and_then(parse_iso8601_utc_ms)
}

fn read_bounded_prefix(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(max_bytes + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() as u64 > max_bytes {
        // For JSONL rollouts, keep only the first complete line if it fits.
        let first_nl = text.find('\n')?;
        text.truncate(first_nl);
    }
    Some(text)
}

#[derive(Debug, Clone)]
struct CodexRegistryRecord {
    session_id: String,
    cwd: String,
    pid: Option<u32>,
    started_at_ms: Option<u64>,
    proc_start_ns: Option<u64>,
    mtime_ms: Option<u64>,
}

impl CodexRegistryRecord {
    fn reference_time_ms(&self) -> Option<u64> {
        self.started_at_ms.or(self.mtime_ms)
    }

    fn reference_time_ns(&self) -> Option<u128> {
        self.proc_start_ns
            .filter(|&ns| ns > 0)
            .map(u128::from)
            .or_else(|| {
                self.reference_time_ms()
                    .filter(|&ms| ms > 0)
                    .map(|ms| u128::from(ms) * 1_000_000)
            })
    }
}

#[derive(Default)]
struct CodexRegistrySnapshot {
    entries: Vec<CodexRegistryRecord>,
}

impl CodexRegistrySnapshot {
    fn matching_entry(
        &self,
        pid: u32,
        cwd: &str,
        start_us: u64,
        claimed_sids: &HashSet<String>,
    ) -> Option<&CodexRegistryRecord> {
        // Pass 1: exact PID match with birth-clock reuse validation.
        if let Some(best) = self
            .entries
            .iter()
            .filter(|rec| {
                rec.pid == Some(pid)
                    && !claimed_sids.contains(&rec.session_id.to_ascii_lowercase())
                    && birth_matches_registry(start_us, rec.proc_start_ns, rec.reference_time_ms())
            })
            .max_by(|a, b| {
                a.reference_time_ms()
                    .cmp(&b.reference_time_ms())
                    .then_with(|| b.session_id.cmp(&a.session_id))
            })
        {
            return Some(best);
        }
        // Pass 2: rollout index entries without a PID matched by comparable cwd
        // and birth-clock validation (rejecting stale prior rollouts).
        let proc_cwd = comparable(cwd);
        let candidates: Vec<&CodexRegistryRecord> = self
            .entries
            .iter()
            .filter(|rec| {
                rec.pid.is_none()
                    && !claimed_sids.contains(&rec.session_id.to_ascii_lowercase())
                    && comparable(&rec.cwd) == proc_cwd
                    && birth_matches_registry(start_us, rec.proc_start_ns, rec.reference_time_ms())
            })
            .collect();
        candidates.into_iter().max_by(|a, b| {
            a.reference_time_ms()
                .cmp(&b.reference_time_ms())
                .then_with(|| b.session_id.cmp(&a.session_id))
        })
    }
}

fn collect_bounded_files(dir: &Path, depth: usize, extensions: &[&str], out: &mut Vec<PathBuf>) {
    if depth > MAX_PROVIDER_WALK_DEPTH || out.len() >= MAX_REGISTRY_ENTRIES {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
    children.sort();
    for path in children {
        if out.len() >= MAX_REGISTRY_ENTRIES {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_bounded_files(&path, depth + 1, extensions, out);
        } else if meta.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| extensions.iter().any(|want| ext.eq_ignore_ascii_case(want)))
        {
            out.push(path);
        }
    }
}

fn parse_codex_record(path: &Path) -> Option<CodexRegistryRecord> {
    let text = read_bounded_prefix(path, MAX_ENTRY_BYTES)?;
    let first_line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let val: serde_json::Value = serde_json::from_str(first_line).ok()?;
    let payload = val.get("payload").filter(|v| v.is_object());

    let str_field = |obj: Option<&serde_json::Value>, keys: &[&str]| -> Option<String> {
        let obj = obj?;
        for key in keys {
            if let Some(s) = obj.get(*key).and_then(serde_json::Value::as_str) {
                if let Some(clean) = nonempty(s) {
                    return Some(clean);
                }
            }
        }
        None
    };

    let session_id = str_field(payload, &["id", "session_id", "sessionId"])
        .or_else(|| str_field(Some(&val), &["session_id", "sessionId", "id"]))?;
    let cwd = str_field(payload, &["cwd", "workingDirectory"])
        .or_else(|| str_field(Some(&val), &["cwd", "workingDirectory"]))?;
    if !Path::new(&cwd).is_absolute() {
        return None;
    }
    let pid = payload
        .and_then(|p| p.get("pid"))
        .or_else(|| val.get("pid"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .filter(|&p| p > 0);
    let proc_start_ns = payload
        .and_then(|p| p.get("proc_start_ns").or_else(|| p.get("procStartNs")))
        .or_else(|| val.get("proc_start_ns").or_else(|| val.get("procStartNs")))
        .and_then(serde_json::Value::as_u64)
        .filter(|&v| v > 0);
    let started_at_ms = json_timestamp_ms(
        payload
            .and_then(|p| {
                p.get("startedAt")
                    .or_else(|| p.get("started_at"))
                    .or_else(|| p.get("timestamp"))
            })
            .or_else(|| {
                val.get("startedAt")
                    .or_else(|| val.get("started_at"))
                    .or_else(|| val.get("timestamp"))
            }),
    );
    let mtime_ms = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(system_time_ms);

    Some(CodexRegistryRecord {
        session_id,
        cwd,
        pid,
        started_at_ms,
        proc_start_ns,
        mtime_ms,
    })
}

fn read_codex_registry_snapshot(dir: Option<&Path>) -> CodexRegistrySnapshot {
    let Some(dir) = dir else {
        return CodexRegistrySnapshot::default();
    };
    let mut files = Vec::new();
    collect_bounded_files(dir, 0, &["jsonl", "json"], &mut files);
    let mut entries = Vec::new();
    for path in files {
        if let Some(rec) = parse_codex_record(&path) {
            entries.push(rec);
        }
    }
    CodexRegistrySnapshot { entries }
}

#[derive(Debug, Clone)]
struct CursorRegistryRecord {
    session_id: String,
    workspace_path: String,
    pid: Option<u32>,
    updated_at_ms: Option<u64>,
    proc_start_ns: Option<u64>,
}

impl CursorRegistryRecord {
    fn reference_time_ns(&self) -> Option<u128> {
        self.proc_start_ns
            .filter(|&ns| ns > 0)
            .map(u128::from)
            .or_else(|| {
                self.updated_at_ms
                    .filter(|&ms| ms > 0)
                    .map(|ms| u128::from(ms) * 1_000_000)
            })
    }
}

#[derive(Default)]
struct CursorRegistrySnapshot {
    entries: Vec<CursorRegistryRecord>,
}

impl CursorRegistrySnapshot {
    fn matching_entry(
        &self,
        cwd: &str,
        workspace_roots: &[PathBuf],
        start_us: u64,
        claimed_sids: &HashSet<String>,
    ) -> Option<&CursorRegistryRecord> {
        let mut proc_paths: Vec<PathBuf> = workspace_roots
            .iter()
            .map(|p| comparable(&p.to_string_lossy()))
            .collect();
        if cwd != "/" && !cwd.is_empty() {
            proc_paths.push(comparable(cwd));
        }
        if proc_paths.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .filter(|rec| {
                !claimed_sids.contains(&rec.session_id.to_ascii_lowercase())
                    && birth_matches_registry(start_us, rec.proc_start_ns, rec.updated_at_ms)
                    && {
                        let ws = comparable(&rec.workspace_path);
                        proc_paths
                            .iter()
                            .any(|p| p == &ws || p.starts_with(&ws) || ws.starts_with(p))
                    }
            })
            .max_by(|a, b| {
                a.updated_at_ms
                    .cmp(&b.updated_at_ms)
                    .then_with(|| b.session_id.cmp(&a.session_id))
            })
    }
}

fn decode_file_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let body = if let Some(rest) = trimmed.strip_prefix("file://") {
        rest
    } else if Path::new(trimmed).is_absolute() {
        return Some(trimmed.to_string());
    } else {
        return None;
    };
    let bytes = body.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            if let Ok(b) = u8::from_str_radix(hex, 16) {
                decoded.push(b);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    let mut s = String::from_utf8(decoded).ok()?;
    // Handle Windows file URIs like `file:///C:/repo` -> `C:/repo`.
    if cfg!(windows) && s.starts_with('/') && s.as_bytes().get(2) == Some(&b':') {
        s.remove(0);
    }
    if Path::new(&s).is_absolute() {
        Some(s)
    } else {
        None
    }
}

type CursorExtractedSession = (String, Option<u64>, Option<u32>, Option<u64>);

fn extract_cursor_session_from_json(val: &serde_json::Value) -> Option<CursorExtractedSession> {
    let pid = val
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .filter(|&p| p > 0);
    let proc_start_ns = val
        .get("proc_start_ns")
        .or_else(|| val.get("procStartNs"))
        .and_then(serde_json::Value::as_u64)
        .filter(|&v| v > 0);

    // 1. Direct composerData shape: `{ selectedComposerId, allComposers: [{ composerId, lastUpdatedAt, createdAt }] }`.
    if let Some(composers) = val
        .get("allComposers")
        .and_then(serde_json::Value::as_array)
    {
        let selected = val
            .get("selectedComposerId")
            .and_then(serde_json::Value::as_str)
            .and_then(nonempty);
        let picked = selected
            .as_deref()
            .and_then(|sel| {
                composers.iter().find(|c| {
                    c.get("composerId")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| id == sel)
                })
            })
            .or_else(|| {
                composers.iter().max_by_key(|c| {
                    json_timestamp_ms(
                        c.get("lastUpdatedAt")
                            .or_else(|| c.get("updatedAt"))
                            .or_else(|| c.get("createdAt")),
                    )
                    .unwrap_or(0)
                })
            });
        if let Some(c) = picked {
            if let Some(id) = c
                .get("composerId")
                .or_else(|| c.get("id"))
                .and_then(serde_json::Value::as_str)
                .and_then(nonempty)
            {
                let ts = json_timestamp_ms(
                    c.get("lastUpdatedAt")
                        .or_else(|| c.get("updatedAt"))
                        .or_else(|| c.get("createdAt")),
                );
                return Some((id, ts, pid, proc_start_ns));
            }
        }
        if let Some(sel) = selected {
            return Some((sel, None, pid, proc_start_ns));
        }
    }

    // 2. Chat tabs shape: `{ tabs: [{ chatId, lastSendTime }] }`.
    if let Some(tabs) = val.get("tabs").and_then(serde_json::Value::as_array) {
        if let Some(best) = tabs.iter().max_by_key(|t| {
            json_timestamp_ms(t.get("lastSendTime").or_else(|| t.get("timestamp"))).unwrap_or(0)
        }) {
            if let Some(id) = best
                .get("chatId")
                .or_else(|| best.get("id"))
                .and_then(serde_json::Value::as_str)
                .and_then(nonempty)
            {
                let ts =
                    json_timestamp_ms(best.get("lastSendTime").or_else(|| best.get("timestamp")));
                return Some((id, ts, pid, proc_start_ns));
            }
        }
    }

    // 3. Direct session/conversation object shape.
    for key in [
        "sessionId",
        "session_id",
        "conversationId",
        "conversation_id",
        "composerId",
    ] {
        if let Some(id) = val
            .get(key)
            .and_then(serde_json::Value::as_str)
            .and_then(nonempty)
        {
            let ts = json_timestamp_ms(
                val.get("lastUpdatedAt")
                    .or_else(|| val.get("updatedAt"))
                    .or_else(|| val.get("startedAt"))
                    .or_else(|| val.get("createdAt")),
            );
            return Some((id, ts, pid, proc_start_ns));
        }
    }
    None
}

fn read_cursor_state_vscdb(vscdb_path: &Path) -> Option<CursorExtractedSession> {
    let meta = std::fs::symlink_metadata(vscdb_path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_CURSOR_VSCDB_BYTES {
        return None;
    }
    let mtime_ms = meta.modified().ok().and_then(system_time_ms);
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(vscdb_path, flags).ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(50));
    let mut stmt = conn
        .prepare(
            "SELECT value FROM ItemTable \
             WHERE key IN ('composer.composerData', 'workbench.panel.aichat.view.aichat.chatdata') \
             LIMIT 4",
        )
        .ok()?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0)).ok()?;
    for raw in rows.flatten() {
        if raw.len() as u64 > MAX_ENTRY_BYTES * 8 {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if let Some((sid, ts, pid, proc_start_ns)) = extract_cursor_session_from_json(&val) {
            return Some((sid, ts.or(mtime_ms), pid, proc_start_ns));
        }
    }
    None
}

fn read_cursor_workspace_entry(ws_dir: &Path) -> Option<CursorRegistryRecord> {
    let ws_json = ws_dir.join("workspace.json");
    let ws_text = read_bounded_prefix(&ws_json, MAX_ENTRY_BYTES)?;
    let ws_val: serde_json::Value = serde_json::from_str(&ws_text).ok()?;
    let raw_folder = ws_val
        .get("folder")
        .or_else(|| ws_val.get("workspace"))
        .and_then(serde_json::Value::as_str)?;
    let workspace_path = decode_file_uri(raw_folder)?;

    // Prefer state.vscdb (native Cursor workspace storage), falling back to a
    // JSON state file if present.
    let vscdb_path = ws_dir.join("state.vscdb");
    let parsed = read_cursor_state_vscdb(&vscdb_path).or_else(|| {
        for name in ["state.json", "session.json"] {
            let p = ws_dir.join(name);
            let Some(text) = read_bounded_prefix(&p, MAX_ENTRY_BYTES) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            let mtime_ms = std::fs::metadata(&p)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(system_time_ms);
            if let Some((sid, ts, pid, proc_start_ns)) = extract_cursor_session_from_json(&val) {
                return Some((sid, ts.or(mtime_ms), pid, proc_start_ns));
            }
        }
        None
    })?;

    Some(CursorRegistryRecord {
        session_id: parsed.0,
        workspace_path,
        pid: parsed.2,
        updated_at_ms: parsed.1,
        proc_start_ns: parsed.3,
    })
}

fn read_cursor_registry_snapshot(dir: Option<&Path>) -> CursorRegistrySnapshot {
    let Some(dir) = dir else {
        return CursorRegistrySnapshot::default();
    };
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return CursorRegistrySnapshot::default();
    };
    let mut dirs: Vec<PathBuf> = read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
    dirs.sort();
    dirs.truncate(MAX_REGISTRY_ENTRIES);
    let mut entries = Vec::new();
    for ws_dir in dirs {
        let Ok(meta) = std::fs::symlink_metadata(&ws_dir) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        if let Some(rec) = read_cursor_workspace_entry(&ws_dir) {
            entries.push(rec);
        }
    }
    CursorRegistrySnapshot { entries }
}

/// One entry of Waylode's managed Manvi PID registry,
/// `<waylode_config>/manvi-sessions/<pid>.json`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct ManviRegistryEntry {
    pub pid: u32,
    #[serde(alias = "session_id", rename = "sessionId")]
    pub session_id: String,
    pub cwd: String,
    #[serde(default, alias = "started_at", rename = "startedAt")]
    pub started_at: u64,
    #[serde(default, alias = "proc_start_ns", rename = "procStartNs")]
    pub proc_start_ns: Option<u64>,
    #[serde(default, alias = "proc_identity", rename = "procIdentity")]
    pub proc_identity: Option<String>,
    #[serde(default)]
    pub entrypoint: String,
}

impl ManviRegistryEntry {
    fn reference_time_ns(&self) -> Option<u128> {
        self.proc_start_ns
            .filter(|&ns| ns > 0)
            .map(u128::from)
            .or_else(|| (self.started_at > 0).then(|| u128::from(self.started_at) * 1_000_000))
    }
}

#[derive(Default)]
struct ManviRegistrySnapshot {
    entries: HashMap<u32, ManviRegistryEntry>,
}

impl ManviRegistrySnapshot {
    fn matching_entry(&self, pid: u32, start_us: u64) -> Option<&ManviRegistryEntry> {
        self.entries.get(&pid).filter(|rec| {
            birth_matches_registry(
                start_us,
                rec.proc_start_ns,
                (rec.started_at > 0).then_some(rec.started_at),
            )
        })
    }
}

fn read_manvi_entry(path: &Path) -> Option<ManviRegistryEntry> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_ENTRY_BYTES {
        return None;
    }
    let text = read_bounded_prefix(path, MAX_ENTRY_BYTES)?;
    let entry: ManviRegistryEntry = serde_json::from_str(&text).ok()?;
    if entry.pid == 0
        || nonempty(&entry.session_id).is_none()
        || !Path::new(&entry.cwd).is_absolute()
    {
        return None;
    }
    Some(entry)
}

fn read_manvi_registry_snapshot(dir: Option<&Path>) -> ManviRegistrySnapshot {
    let Some(dir) = dir else {
        return ManviRegistrySnapshot::default();
    };
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return ManviRegistrySnapshot::default();
    };
    let mut paths: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths.truncate(MAX_REGISTRY_ENTRIES);
    let mut out = ManviRegistrySnapshot::default();
    for path in paths {
        let Some(parsed) = read_manvi_entry(&path) else {
            continue;
        };
        let replace = out
            .entries
            .get(&parsed.pid)
            .is_none_or(|prev| parsed.started_at >= prev.started_at);
        if replace {
            out.entries.insert(parsed.pid, parsed);
        }
    }
    out
}

fn read_claude_registry(dir: &Path, alive: &dyn Fn(u32, u128) -> Liveness) -> KindObservation {
    let mut seen = KindObservation {
        kind: "claude".into(),
        ..KindObservation::default()
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // No registry is what a machine that never ran Claude Code has: the
        // detector looked, and there is nothing running.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            seen.ok = true;
            return seen;
        }
        Err(error) => {
            seen.error = format!("cannot read {}: {error}", dir.display());
            return seen;
        }
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "json") {
                    paths.push(path);
                }
            }
            Err(error) => {
                seen.error = format!("cannot list {}: {error}", dir.display());
                return seen;
            }
        }
    }
    paths.sort();
    if paths.len() > MAX_REGISTRY_ENTRIES {
        seen.truncated = true;
        paths.truncate(MAX_REGISTRY_ENTRIES);
    }
    for path in paths {
        let entry = match read_entry(&path) {
            Ok(entry) => entry,
            Err(_) => {
                seen.unverified.push(None);
                continue;
            }
        };
        let instant = u128::from(entry.started_at) * 1_000_000 + BIRTH_CLOCK_SLACK_NANOS;
        match alive(entry.pid, instant) {
            Liveness::Alive => seen.live.push(LiveSession {
                kind: "claude".into(),
                pid: entry.pid,
                entrypoint: entry.entrypoint,
                status: entry.status,
                cwd: entry.cwd.clone(),
                // A registry entry says nothing about launch or lineage.
                tree: None,
                run_id: None,
                parent_pid: None,
                session_id: nonempty(&entry.session_id),
                proc_start: nonempty(&entry.proc_start),
                registry_cwd: Some(entry.cwd),
                start_us: None,
                is_caller: false,
                ide_hosted: false,
                terminal_session_id: None,
            }),
            // Claude Code removes an entry when its session exits cleanly; one
            // left behind by a crash names a process that is gone.
            Liveness::Gone => {}
            Liveness::Unknown(_) => seen.unverified.push(Some(entry.cwd)),
        }
    }
    seen.ok = true;
    seen
}

fn read_entry(path: &Path) -> Result<ClaudeRegistryEntry, String> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take(MAX_ENTRY_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() as u64 > MAX_ENTRY_BYTES {
        return Err("registry entry exceeds its size limit".into());
    }
    let entry: ClaudeRegistryEntry = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if entry.pid == 0 || !Path::new(&entry.cwd).is_absolute() {
        return Err("registry entry has no usable pid or cwd".into());
    }
    Ok(entry)
}

fn nonempty(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// The canonical spelling of a path when it exists, else the path as given.
///
/// Both sides of a containment test go through this, so `/tmp` and
/// `/private/tmp` meet; a directory that no longer exists keeps its raw
/// spelling and can still match a worktree listed the same way.
fn comparable(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}

/// The worktree among `worktrees` that contains `cwd`, choosing the deepest
/// when they nest — a linked worktree under `.claude/worktrees/` lives inside
/// the main checkout's directory, and belongs to the linked one.
fn owning_worktree<'a>(cwd: &Path, worktrees: &'a [(String, PathBuf)]) -> Option<&'a str> {
    worktrees
        .iter()
        .filter(|(_, root)| cwd.starts_with(root))
        .max_by_key(|(_, root)| root.components().count())
        .map(|(path, _)| path.as_str())
}

/// A worktree lock whose pid and start identify the session git assigned
/// the checkout to. A pid with no start is not a match: a reused pid must
/// not inherit a lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorktreeLock {
    pub worktree: String,
    pub pid: u32,
    pub start_text: Option<String>,
}

/// Attributes an observation to the worktrees of one repository.
///
/// `worktree_paths` is the repository's worktree listing, spelled as git
/// listed it; the facet reports paths in that spelling. A session whose
/// directory is in none of them belongs to another repository and is not
/// counted here.
///
/// Ownership, first match wins: the worktree lock's pid and start, then the
/// cwd the edit hook last claimed for the session, then the registry cwd,
/// then the process cwd. Isolation worktrees keep the process inside the
/// parent checkout, so the process cwd alone files that session on main.
pub(crate) fn attribute(observation: &Observation, worktree_paths: &[String]) -> LiveSessionFacet {
    let locks = read_worktree_locks(worktree_paths);
    let (claims, problems) = load_claims(worktree_paths);
    let mut facet = attribute_with(observation, worktree_paths, &locks, &claims);
    augment_ide_peers(worktree_paths, &mut facet);
    if !problems.is_empty() {
        // Attribution fell back to the registry or process cwd for whatever
        // the claims would have said, so the facet is not "observed
        // completely and verifiably".
        facet.ok = false;
        facet.attribution_error = format!("hook claims not read in full: {}", problems.join("; "));
    }
    facet
}

const PEERS_MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct IdePeersFile {
    #[serde(default)]
    peers: Vec<IdePeerRecord>,
}

#[derive(Deserialize)]
struct IdePeerRecord {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    surface: String,
    #[serde(default)]
    provider_session_id: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    worktree_path: String,
    #[serde(default, alias = "workspacePaths")]
    workspace_paths: Vec<String>,
    #[serde(default)]
    turn_state: String,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    proc_start_ns: Option<u64>,
    #[serde(default)]
    proc_identity: Option<String>,
    #[serde(default)]
    updated_at_ms: u64,
}

/// Supplements `facet` with live Antigravity IDE sessions recorded in
/// `<git-common-dir>/gitpulse/lanes/peers.json` and discovered from
/// `<agy_home>/presence/*.lock` + `<waylode_config>/agy-workspaces/*.json`
/// whose presence lock is actively held (or whose `(pid, proc_start_ns)` is
/// alive, `turn_state != "exited"` and which was active within
/// [`crate::engine::agent_bus::IDE_ACTIVE_WINDOW_MS`]: every conversation of an IDE window
/// records the IDE's one pid, so a live pid alone proves nothing about one conversation).
/// Strictly read-only: never takes `.bus.lock` or writes any files.
pub(crate) fn augment_ide_peers(worktree_paths: &[String], facet: &mut LiveSessionFacet) {
    let agy_homes = crate::workbench::conversation::antigravity_homes();
    let waylode_cfg = crate::workbench::conversation::waylode_config_dir();
    let agy_snap = crate::workbench::conversation::discover_antigravity_sessions_in(
        &agy_homes,
        waylode_cfg.as_deref(),
    );
    augment_ide_peers_with(
        worktree_paths,
        &agy_homes,
        &agy_snap,
        &process_birth::running_since,
        facet,
    );
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn augment_ide_peers_in(
    worktree_paths: &[String],
    agy_homes: &[PathBuf],
    alive_probe: &dyn Fn(u32, u128) -> Liveness,
    facet: &mut LiveSessionFacet,
) {
    let empty = crate::workbench::conversation::AntigravityDiscoverySnapshot::default();
    augment_ide_peers_with(worktree_paths, agy_homes, &empty, alive_probe, facet);
}

fn enrich_agy_placeholder(
    facet: &mut LiveSessionFacet,
    pid: u32,
    sid: &str,
    entrypoint: &str,
    registry_cwd: Option<&str>,
    start_us: Option<u64>,
) -> bool {
    if pid == 0 {
        return false;
    }
    for wt in &mut facet.worktrees {
        for s in &mut wt.sessions {
            if s.kind == "antigravity" && s.pid == pid && s.session_id.is_none() {
                s.session_id = Some(sid.to_string());
                if s.entrypoint.is_empty() && !entrypoint.is_empty() {
                    s.entrypoint = entrypoint.to_string();
                }
                if s.registry_cwd.is_none() {
                    s.registry_cwd = registry_cwd.map(str::to_string);
                }
                if s.start_us.is_none() {
                    s.start_us = start_us;
                }
                return true;
            }
        }
    }
    false
}

pub(crate) fn augment_ide_peers_with(
    worktree_paths: &[String],
    agy_homes: &[PathBuf],
    agy_snap: &crate::workbench::conversation::AntigravityDiscoverySnapshot,
    alive_probe: &dyn Fn(u32, u128) -> Liveness,
    facet: &mut LiveSessionFacet,
) {
    use std::io::Read;

    if worktree_paths.is_empty() {
        return;
    }
    let roots: Vec<(String, PathBuf)> = worktree_paths
        .iter()
        .map(|p| (p.clone(), comparable(p)))
        .collect();

    let mut seen_common = HashSet::new();
    let mut existing_sids: HashSet<String> = HashSet::new();
    let mut existing_pids: HashSet<u32> = HashSet::new();
    for wt in &facet.worktrees {
        for s in &wt.sessions {
            if s.pid > 0 {
                existing_pids.insert(s.pid);
            }
            if let Some(ref sid) = s.session_id {
                existing_sids.insert(sid.to_ascii_lowercase());
            }
        }
    }

    let mut added = 0u32;
    let mut touched_worktrees: HashSet<String> = HashSet::new();

    for path in worktree_paths {
        let Ok(common) = crate::engine::git_cli::resolve_git_common_dir(Path::new(path)) else {
            continue;
        };
        if !seen_common.insert(common.clone()) {
            continue;
        }
        if !matches!(super::claims::admitted(Path::new(path)), Ok(true)) {
            continue;
        }
        let peers_path = common.join("gitpulse").join("lanes").join("peers.json");
        let Ok(file) = std::fs::File::open(&peers_path) else {
            continue;
        };
        let mut buf = Vec::new();
        if file
            .take(PEERS_MAX_BYTES + 1)
            .read_to_end(&mut buf)
            .is_err()
        {
            continue;
        }
        if buf.len() as u64 > PEERS_MAX_BYTES || buf.is_empty() {
            continue;
        }
        let Ok(parsed) = serde_json::from_slice::<IdePeersFile>(&buf) else {
            continue;
        };
        for peer in parsed.peers {
            let provider = crate::engine::agent_bus::canonical_provider(&peer.provider);
            let surface = crate::engine::agent_bus::canonical_surface(&peer.surface);
            if provider != "agy" || surface != "ide" {
                continue;
            }
            let owner_wt = (!peer.worktree_path.trim().is_empty())
                .then(|| owning_worktree(&comparable(peer.worktree_path.trim()), &roots))
                .flatten()
                .or_else(|| {
                    peer.workspace_paths
                        .iter()
                        .map(|p| p.trim())
                        .filter(|p| !p.is_empty() && Path::new(p).is_absolute())
                        .find_map(|p| owning_worktree(&comparable(p), &roots))
                });
            let Some(owner_wt) = owner_wt else {
                continue;
            };
            let sid_lower = peer
                .provider_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| crate::workbench::terminal_command::is_canonical_uuid(s))
                .map(|s| s.to_ascii_lowercase());
            let presence_locked = sid_lower.as_deref().is_some_and(|sid| {
                crate::engine::agent_bus::is_antigravity_presence_locked(agy_homes, sid)
                    || agy_snap
                        .sessions
                        .iter()
                        .any(|d| d.session_id == sid && d.presence_locked)
            });
            let pid_alive = peer.turn_state != "exited"
                && crate::engine::agent_bus::ide_recently_active(
                    peer.updated_at_ms,
                    crate::engine::agent_bus::now_epoch_ms(),
                )
                && match (peer.pid, peer.proc_start_ns) {
                    (Some(pid), Some(start_ns)) => matches!(
                        process_birth::recorded_liveness(
                            pid,
                            start_ns,
                            peer.proc_identity.as_deref(),
                            alive_probe,
                        ),
                        Liveness::Alive
                    ),
                    _ => false,
                };
            if !presence_locked && !pid_alive {
                continue;
            }
            let peer_start_us = peer.proc_start_ns.filter(|&ns| ns > 0).map(|ns| ns / 1_000);
            let reg_cwd = (!peer.worktree_path.trim().is_empty())
                .then(|| peer.worktree_path.trim().to_string())
                .or_else(|| peer.workspace_paths.first().cloned());
            if let Some(ref sid) = sid_lower {
                if existing_sids.contains(sid) {
                    continue;
                }
                existing_sids.insert(sid.clone());
                if let Some(pid) = peer.pid.filter(|&p| p > 0) {
                    if enrich_agy_placeholder(
                        facet,
                        pid,
                        sid,
                        "ide",
                        reg_cwd.as_deref(),
                        peer_start_us,
                    ) {
                        continue;
                    }
                }
            } else if let Some(pid) = peer.pid.filter(|&p| p > 0) {
                if existing_pids.contains(&pid) {
                    continue;
                }
                existing_pids.insert(pid);
            }

            let owner_wt_owned = owner_wt.to_string();
            let session = LiveSession {
                kind: "antigravity".to_string(),
                pid: peer.pid.unwrap_or(0),
                entrypoint: "ide".to_string(),
                status: if peer.turn_state.trim().is_empty() {
                    "idle".to_string()
                } else {
                    peer.turn_state.clone()
                },
                cwd: owner_wt_owned.clone(),
                tree: None,
                run_id: peer.run_id.clone(),
                parent_pid: None,
                session_id: sid_lower,
                proc_start: None,
                registry_cwd: reg_cwd,
                start_us: peer_start_us,
                is_caller: false,
                ide_hosted: true,
                terminal_session_id: None,
            };
            touched_worktrees.insert(owner_wt_owned.clone());
            match facet
                .worktrees
                .iter_mut()
                .find(|w| w.path == owner_wt_owned)
            {
                Some(row) => row.sessions.push(session),
                None => facet.worktrees.push(LiveWorktree {
                    path: owner_wt_owned,
                    sessions: vec![session],
                    children: Vec::new(),
                    children_truncated: false,
                }),
            }
            added += 1;
        }
    }

    // Surface live presence-locked / hook-mapped Antigravity sessions from
    // `<agy_home>/presence/*.lock` + `<waylode_config>/agy-workspaces/*.json`
    // even when `peers.json` has not yet recorded them for this checkout.
    for discovered in &agy_snap.sessions {
        if existing_sids.contains(&discovered.session_id) {
            continue;
        }
        let pid_alive = match (discovered.pid, discovered.proc_start_ns) {
            (Some(pid), Some(start_ns)) => matches!(
                process_birth::recorded_liveness(
                    pid,
                    start_ns,
                    discovered.proc_identity.as_deref(),
                    alive_probe,
                ),
                Liveness::Alive
            ),
            _ => false,
        };
        if !discovered.presence_locked && !pid_alive {
            continue;
        }
        let owner_wt = discovered
            .cwd
            .as_deref()
            .filter(|c| !c.trim().is_empty() && Path::new(c).is_absolute())
            .and_then(|c| owning_worktree(&comparable(c), &roots))
            .or_else(|| {
                discovered
                    .workspace_paths
                    .iter()
                    .filter(|p| !p.trim().is_empty() && Path::new(p).is_absolute())
                    .find_map(|p| owning_worktree(&comparable(p), &roots))
            });
        let Some(owner_wt) = owner_wt else {
            continue;
        };
        existing_sids.insert(discovered.session_id.clone());
        let ide_hosted = discovered.surface.as_deref() != Some("external_cli")
            && discovered.surface.as_deref() != Some("terminal")
            && !discovered.is_cli_home;
        let entrypoint = discovered.surface.clone().unwrap_or_else(|| {
            if ide_hosted {
                "ide".into()
            } else {
                "cli".into()
            }
        });
        let disc_start_us = discovered
            .proc_start_ns
            .filter(|&ns| ns > 0)
            .map(|ns| ns / 1_000);
        let reg_cwd = discovered
            .cwd
            .as_deref()
            .or_else(|| discovered.workspace_paths.first().map(String::as_str));
        if let Some(pid) = discovered.pid.filter(|&p| p > 0) {
            if enrich_agy_placeholder(
                facet,
                pid,
                &discovered.session_id,
                &entrypoint,
                reg_cwd,
                disc_start_us,
            ) {
                continue;
            }
        }

        let owner_wt_owned = owner_wt.to_string();
        let session = LiveSession {
            kind: "antigravity".to_string(),
            pid: discovered.pid.unwrap_or(0),
            entrypoint,
            status: "idle".to_string(),
            cwd: owner_wt_owned.clone(),
            tree: None,
            run_id: None,
            parent_pid: None,
            session_id: Some(discovered.session_id.clone()),
            proc_start: None,
            registry_cwd: reg_cwd.map(str::to_string),
            start_us: disc_start_us,
            is_caller: false,
            ide_hosted,
            terminal_session_id: None,
        };
        touched_worktrees.insert(owner_wt_owned.clone());
        match facet
            .worktrees
            .iter_mut()
            .find(|w| w.path == owner_wt_owned)
        {
            Some(row) => row.sessions.push(session),
            None => facet.worktrees.push(LiveWorktree {
                path: owner_wt_owned,
                sessions: vec![session],
                children: Vec::new(),
                children_truncated: false,
            }),
        }
        added += 1;
    }

    if added > 0 {
        for row in &mut facet.worktrees {
            if touched_worktrees.contains(&row.path) {
                row.sessions.sort_by_key(|s| s.pid);
                (row.children, row.children_truncated) = nest(&row.sessions);
            }
        }
        facet.worktrees.sort_by(|a, b| a.path.cmp(&b.path));
        if let Some(kind) = facet.kinds.iter_mut().find(|k| k.kind == "antigravity") {
            kind.sessions += added;
        } else {
            facet.kinds.push(LiveKindStatus {
                kind: "antigravity".to_string(),
                ok: true,
                error: String::new(),
                sessions: added,
                unverified: 0,
                truncated: false,
            });
        }
        facet.sessions = facet.kinds.iter().map(|k| k.sessions).sum();
    }
}

pub(crate) fn attribute_with(
    observation: &Observation,
    worktree_paths: &[String],
    locks: &[WorktreeLock],
    claims: &[super::claims::FileClaim],
) -> LiveSessionFacet {
    let roots: Vec<(String, PathBuf)> = worktree_paths
        .iter()
        .map(|path| (path.clone(), comparable(path)))
        .collect();
    let mut worktrees: Vec<LiveWorktree> = Vec::new();
    let mut kinds = Vec::new();
    for seen in observation {
        let mut sessions = 0u32;
        for session in &seen.live {
            let extra = session
                .session_id
                .as_deref()
                .and_then(|sid| seen.workspace_paths_by_sid.get(&sid.to_ascii_lowercase()))
                .or_else(|| seen.workspace_paths_by_pid.get(&session.pid))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let Some(owner) = owner_of_with_workspaces(session, &roots, locks, claims, extra)
            else {
                continue;
            };
            sessions += 1;
            let mut placed = session.clone();
            if placed.cwd == "/" {
                placed.cwd = owner.to_string();
            }
            match worktrees.iter_mut().find(|w| w.path == owner) {
                Some(row) => row.sessions.push(placed),
                None => worktrees.push(LiveWorktree {
                    path: owner.to_string(),
                    sessions: vec![placed],
                    children: Vec::new(),
                    children_truncated: false,
                }),
            }
        }
        // An entry with no readable cwd could be in any repository, so it is
        // unverified for every one of them.
        let unverified = seen
            .unverified
            .iter()
            .filter(|cwd| match cwd {
                Some(cwd) => owning_worktree(&comparable(cwd), &roots).is_some(),
                None => true,
            })
            .count() as u32;
        kinds.push(LiveKindStatus {
            kind: seen.kind.clone(),
            ok: seen.ok,
            error: seen.error.clone(),
            sessions,
            unverified,
            truncated: seen.truncated,
        });
    }
    for row in &mut worktrees {
        row.sessions.sort_by_key(|s| s.pid);
        (row.children, row.children_truncated) = nest(&row.sessions);
    }
    worktrees.sort_by(|a, b| a.path.cmp(&b.path));
    let sessions = kinds.iter().map(|k| k.sessions).sum();
    LiveSessionFacet {
        ok: kinds
            .iter()
            .all(|k| k.ok && k.unverified == 0 && !k.truncated),
        sessions,
        kinds,
        worktrees,
        attribution_error: String::new(),
    }
}

fn owner_of_with_workspaces<'a>(
    session: &LiveSession,
    roots: &'a [(String, PathBuf)],
    locks: &[WorktreeLock],
    claims: &[super::claims::FileClaim],
    extra_workspaces: &[String],
) -> Option<&'a str> {
    // One parent CLI that started several isolation agents has one pid and one
    // start across all their locks, so "the lock names this session" is true of
    // every lane at once. That is no evidence for any one of them: the session
    // is not moved, and the rest of the order decides.
    let mut matching = locks.iter().filter(|lock| lock_matches(session, lock));
    if let (Some(locked), None) = (matching.next(), matching.next()) {
        if let Some((path, _)) = roots.iter().find(|(path, _)| path == &locked.worktree) {
            return Some(path.as_str());
        }
    }
    if let Some(cwd) = session
        .session_id
        .as_deref()
        .and_then(|id| super::claims::last_claimed_cwd(claims, id))
    {
        if let Some(owner) = owning_worktree(&comparable(cwd), roots) {
            return Some(owner);
        }
    }
    if let Some(cwd) = session.registry_cwd.as_deref() {
        if Path::new(cwd).is_absolute() {
            if let Some(owner) = owning_worktree(&comparable(cwd), roots) {
                return Some(owner);
            }
        }
    }
    if let Some(owner) = owning_worktree(&comparable(&session.cwd), roots) {
        return Some(owner);
    }
    let resolve_common = |p: &str| {
        (Path::new(p).is_absolute() && p != "/")
            .then(|| crate::engine::git_cli::resolve_git_common_dir(Path::new(p)).ok())
            .flatten()
    };
    let primary_common = session
        .registry_cwd
        .as_deref()
        .and_then(resolve_common)
        .or_else(|| resolve_common(&session.cwd));
    for ws in extra_workspaces {
        if Path::new(ws).is_absolute() {
            if let Some(owner) = owning_worktree(&comparable(ws), roots) {
                if primary_common.is_some()
                    && crate::engine::git_cli::resolve_git_common_dir(Path::new(owner)).ok()
                        == primary_common
                {
                    continue;
                }
                return Some(owner);
            }
        }
    }
    None
}

#[cfg(test)]
#[allow(dead_code)]
fn owner_of<'a>(
    session: &LiveSession,
    roots: &'a [(String, PathBuf)],
    locks: &[WorktreeLock],
    claims: &[super::claims::FileClaim],
) -> Option<&'a str> {
    owner_of_with_workspaces(session, roots, locks, claims, &[])
}

fn lock_matches(session: &LiveSession, lock: &WorktreeLock) -> bool {
    if lock.pid != session.pid {
        return false;
    }
    match (&lock.start_text, &session.proc_start) {
        (Some(lock_start), Some(session_start)) => lock_start == session_start,
        _ => false,
    }
}

/// Lock files of the listed worktrees. A linked worktree's `.git` is a
/// `gitdir:` pointer; the lock is `<admin>/locked`. A missing file is an
/// unlocked checkout, not an error. At most one lock is read per worktree.
pub(crate) fn read_worktree_locks(worktree_paths: &[String]) -> Vec<WorktreeLock> {
    let mut locks = Vec::new();
    for path in worktree_paths.iter().take(64) {
        let Some(admin) = gitdir_admin(Path::new(path)) else {
            continue;
        };
        let Ok(text) = read_small(&admin.join("locked"), 1024) else {
            continue;
        };
        if let Some((pid, start_text)) = parse_lock_reason(&text) {
            if start_text.is_none() {
                continue;
            }
            locks.push(WorktreeLock {
                worktree: path.clone(),
                pid,
                start_text,
            });
        }
    }
    locks
}

fn gitdir_admin(worktree: &Path) -> Option<PathBuf> {
    let git = worktree.join(".git");
    let meta = fs_meta(&git)?;
    if !meta.is_file() {
        return None;
    }
    let text = read_small(&git, 4096).ok()?;
    let line = text.lines().next()?.trim();
    let rest = line.strip_prefix("gitdir:")?.trim();
    if rest.is_empty() || rest.contains('\0') {
        return None;
    }
    let pointed = PathBuf::from(rest);
    if pointed.is_absolute() {
        Some(pointed)
    } else {
        Some(worktree.join(pointed))
    }
}

fn fs_meta(path: &Path) -> Option<std::fs::Metadata> {
    std::fs::symlink_metadata(path).ok()
}

fn read_small(path: &Path, cap: u64) -> Result<String, ()> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|_| ())?;
    let mut buf = String::new();
    file.take(cap + 1)
        .read_to_string(&mut buf)
        .map_err(|_| ())?;
    if buf.len() as u64 > cap {
        return Err(());
    }
    Ok(buf)
}

/// Claude Code writes `claude agent|session <id> (pid N start <procStart>)`.
/// A pid with no start is parsed and then ignored: it cannot be checked
/// against pid reuse. The structured `pid=<n> start_us=<n>` form is accepted
/// so a test can name a start without inventing a date string; it is stored
/// as text and matched against `proc_start` the same way.
pub(crate) fn parse_lock_reason(text: &str) -> Option<(u32, Option<String>)> {
    let line = text.lines().next()?.trim();
    if let Some(rest) = line.strip_prefix("pid=") {
        let (pid, start) = rest.split_once(" start_us=")?;
        let pid: u32 = pid.parse().ok()?;
        if start.is_empty() || !start.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return Some((pid, Some(format!("start_us:{start}"))));
    }
    let rest = line
        .strip_prefix("claude agent ")
        .or_else(|| line.strip_prefix("claude session "))?;
    let marker = " (pid ";
    let at = rest.rfind(marker)?;
    if at == 0 || at > 255 {
        return None;
    }
    let after = rest[at + marker.len()..].strip_suffix(')')?;
    let (pid_text, start) = match after.split_once(" start ") {
        Some((pid, start)) if !start.is_empty() && start.len() <= 255 => {
            (pid, Some(start.to_string()))
        }
        Some(_) => return None,
        None => (after, None),
    };
    if pid_text.is_empty() || pid_text.len() > 10 || !pid_text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((pid_text.parse().ok()?, start))
}

/// The hook claims of every repository in `worktree_paths`, and why any of them
/// could not be read in full. A repository GitPulse does not trust has no
/// claims to read; a store that failed, or was read with unreadable lines
/// skipped, is a problem the caller reports, never an empty list.
fn load_claims(worktree_paths: &[String]) -> (Vec<super::claims::FileClaim>, Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    let mut problems = Vec::new();
    let now = super::claims::now_ms();
    for path in worktree_paths.iter().take(16) {
        let Ok(common) = crate::engine::git_cli::resolve_git_common_dir(Path::new(path)) else {
            // A listed worktree whose git dir cannot be resolved (pruned, or
            // gone from disk) has no store of its own to read.
            continue;
        };
        if !seen.insert(common.clone()) {
            continue;
        }
        match super::claims::admitted(Path::new(path)) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                problems.push(format!("trust for {path} could not be read ({error})"));
                continue;
            }
        }
        match super::claims::read_store(
            &super::claims::store_path(&common),
            now,
            super::claims::DEFAULT_TTL_MS,
            super::claims::DEFAULT_CAP,
        ) {
            Ok(read) => {
                if let Some(degraded) = read.degraded() {
                    problems.push(format!("{}: {degraded}", common.display()));
                }
                rows.extend(read.rows);
            }
            Err(error) => problems.push(error),
        }
    }
    (rows, problems)
}

/// How deep [`nest`] descends. Real agent trees are a few levels (Manvi bounds
/// its own spawn depth); the bound keeps the output's recursion shallow for the
/// readers that parse it, and a tree past it says so.
pub(crate) const MAX_NEST_DEPTH: usize = 16;

/// The sessions of one worktree that sit under another session of the same
/// worktree, nested under it, and whether the depth bound cut any.
///
/// A root is a session with at least one child here. A parent that is not in
/// `sessions` (another worktree, another repository, a pid the scan did not
/// keep) leaves its child a root of its own rather than a node of anything,
/// and a parent chain that loops back on itself is entered once, at the
/// lowest pid, and cut where it would repeat — so every session appears at
/// most once and the walk ends.
fn nest(sessions: &[LiveSession]) -> (Vec<LiveSessionNode>, bool) {
    let index: std::collections::HashMap<u32, usize> = sessions
        .iter()
        .enumerate()
        .map(|(at, session)| (session.pid, at))
        .collect();
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); sessions.len()];
    let mut has_parent = vec![false; sessions.len()];
    for (at, session) in sessions.iter().enumerate() {
        let Some(&parent) = session.parent_pid.and_then(|pid| index.get(&pid)) else {
            continue;
        };
        if parent == at {
            continue;
        }
        kids[parent].push(at);
        has_parent[at] = true;
    }
    let mut placed = vec![false; sessions.len()];
    let mut truncated = false;
    let mut forest = Vec::new();
    let order = (0..sessions.len())
        .filter(|at| !has_parent[*at])
        .chain((0..sessions.len()).filter(|at| has_parent[*at]));
    for root in order {
        if placed[root] || kids[root].is_empty() {
            continue;
        }
        forest.push(node(root, 1, sessions, &kids, &mut placed, &mut truncated));
    }
    (forest, truncated)
}

fn node(
    at: usize,
    depth: usize,
    sessions: &[LiveSession],
    kids: &[Vec<usize>],
    placed: &mut [bool],
    truncated: &mut bool,
) -> LiveSessionNode {
    placed[at] = true;
    let mut children = Vec::new();
    for &child in &kids[at] {
        if placed[child] {
            continue;
        }
        if depth >= MAX_NEST_DEPTH {
            // Cut here, and keep the rest of the subtree from resurfacing as
            // a root of its own further on.
            *truncated = true;
            hide(child, kids, placed);
            continue;
        }
        children.push(node(child, depth + 1, sessions, kids, placed, truncated));
    }
    LiveSessionNode {
        pid: sessions[at].pid,
        kind: sessions[at].kind.clone(),
        children,
    }
}

/// Marks `at` and everything under it placed without emitting it.
fn hide(at: usize, kids: &[Vec<usize>], placed: &mut [bool]) {
    let mut stack = vec![at];
    while let Some(next) = stack.pop() {
        if std::mem::replace(&mut placed[next], true) {
            continue;
        }
        stack.extend(kids[next].iter().copied());
    }
}

/// The facet for a repository whose worktree listing failed: nothing can be
/// attributed, so every kind is reported as not looked at.
pub(crate) fn unattributed(error: &str) -> LiveSessionFacet {
    let kinds = SCANNED_KINDS
        .iter()
        .map(|kind| kind.name())
        .map(|kind| LiveKindStatus {
            kind: kind.into(),
            ok: false,
            error: error.to_string(),
            sessions: 0,
            unverified: 0,
            truncated: false,
        })
        .collect();
    LiveSessionFacet {
        ok: false,
        sessions: 0,
        kinds,
        worktrees: Vec::new(),
        attribution_error: String::new(),
    }
}

/// Default number of rows returned by [`sessions`] when a caller omits `limit`.
pub const DEFAULT_SESSIONS_CAP: u32 = 64;
const MAX_SESSIONS_CAP: u32 = 256;

/// Status of the desktop app's live hook-state snapshot facet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppStateFacet {
    pub ok: bool,
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_ms: Option<u64>,
}

/// One attributed agent session with caller flag, launch metadata, task
/// binding, and sourced execution state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRow {
    pub kind: String,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_us: Option<u64>,
    pub is_caller: bool,
    pub worktree: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    pub state: String,
    pub state_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_age_s: Option<u64>,
}

/// Bounded read-only session snapshot for `gitpulse_sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsReport {
    pub repo_path: String,
    pub ok: bool,
    pub error: String,
    pub app_state: AppStateFacet,
    pub kinds: Vec<LiveKindStatus>,
    pub cap: u32,
    pub total: u32,
    pub returned: u32,
    pub truncated: bool,
    pub sessions: Vec<SessionRow>,
}

/// Read-only `gitpulse_sessions` query: process scan + Claude registry +
/// Antigravity discovery + CARD 11 worktree attribution + desktop hook-state
/// snapshot, with zero `git` subprocesses.
pub fn sessions(
    repo_path: &str,
    cap: Option<u32>,
    run_task_lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<SessionsReport, String> {
    let pair = crate::engine::worktree::admit_worktree_pair_git_safe(repo_path, repo_path)
        .map_err(|e| e.into_message())?;
    let (checkouts, checkouts_error) = match pair.registered_checkouts() {
        Some(paths) => (paths, None),
        None => (
            vec![pair.repo_path().to_path_buf()],
            Some(
                "worktree registry metadata is incomplete; only the requested checkout was checked"
                    .to_string(),
            ),
        ),
    };
    let worktree_paths: Vec<String> = checkouts
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let primary_repo = worktree_paths
        .first()
        .cloned()
        .unwrap_or_else(|| pair.repo_path().to_string_lossy().into_owned());
    let now_ms = super::claims::now_ms();
    let mut problems = Vec::new();
    if let Some(err) = checkouts_error {
        problems.push(err);
    }
    let claim_rows = match super::claims::read_store(
        &super::claims::store_path(pair.common_dir()),
        now_ms,
        super::claims::DEFAULT_TTL_MS,
        super::claims::DEFAULT_CAP,
    ) {
        Ok(read) => {
            if let Some(degraded) = read.degraded() {
                problems.push(format!("{}: {degraded}", pair.common_dir().display()));
            }
            read.rows
        }
        Err(error) => {
            problems.push(error);
            Vec::new()
        }
    };
    let locks = read_worktree_locks(&worktree_paths);
    let configs = crate::workbench::conversation::claude_config_dirs();
    let registries: Vec<PathBuf> = configs
        .dirs
        .iter()
        .map(|dir| dir.join("sessions"))
        .collect();
    let (scan, proc_workspace_roots) = match crate::sysload::procscan::observe_sessions_with_roots()
    {
        Ok(with_roots) => (Ok(with_roots.scan), with_roots.workspace_roots),
        Err(err) => (Err(err), HashMap::new()),
    };
    let reg = read_claude_registry_snapshot(&registries, configs.error.as_deref());
    let agy_homes = crate::workbench::conversation::antigravity_homes();
    let waylode_cfg = crate::workbench::conversation::waylode_config_dir();
    let agy_snap = crate::workbench::conversation::discover_antigravity_sessions_in(
        &agy_homes,
        waylode_cfg.as_deref(),
    );
    let hub_read = crate::alerts::read_state_snapshot();
    let ledger_task = |wt: &str| {
        if crate::ledger::is_initialised(&primary_repo) {
            if let Ok(Some((_, Some(tid)))) =
                crate::ledger::newest_binding_readonly(&primary_repo, wt, wt)
            {
                return Some(tid);
            }
        }
        if wt != primary_repo && crate::ledger::is_initialised(wt) {
            if let Ok(Some((_, Some(tid)))) = crate::ledger::newest_binding_readonly(wt, wt, wt) {
                return Some(tid);
            }
        }
        None
    };

    Ok(assemble_sessions_report_with(
        pair.repo_path().to_string_lossy().into_owned(),
        &worktree_paths,
        &locks,
        &claim_rows,
        problems,
        scan,
        &proc_workspace_roots,
        &reg,
        &agy_homes,
        &agy_snap,
        &process_birth::running_since,
        hub_read,
        cap,
        now_ms,
        run_task_lookup,
        &ledger_task,
    ))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn assemble_sessions_report(
    repo_path: String,
    worktree_paths: &[String],
    locks: &[WorktreeLock],
    claim_rows: &[super::claims::FileClaim],
    problems: Vec<String>,
    scan: Result<crate::sysload::SessionScan, String>,
    reg: &ClaudeRegistrySnapshot,
    hub_read: HubStateRead,
    cap: Option<u32>,
    now_ms: u64,
    run_task_lookup: &dyn Fn(&str) -> Option<String>,
    ledger_task_lookup: &dyn Fn(&str) -> Option<String>,
) -> SessionsReport {
    let agy_homes = crate::workbench::conversation::antigravity_homes();
    let agy_snap = crate::workbench::conversation::AntigravityDiscoverySnapshot::default();
    let empty_roots = HashMap::new();
    assemble_sessions_report_with(
        repo_path,
        worktree_paths,
        locks,
        claim_rows,
        problems,
        scan,
        &empty_roots,
        reg,
        &agy_homes,
        &agy_snap,
        &process_birth::running_since,
        hub_read,
        cap,
        now_ms,
        run_task_lookup,
        ledger_task_lookup,
    )
}

#[allow(clippy::too_many_arguments)]
fn assemble_sessions_report_with(
    repo_path: String,
    worktree_paths: &[String],
    locks: &[WorktreeLock],
    claim_rows: &[super::claims::FileClaim],
    mut problems: Vec<String>,
    scan: Result<crate::sysload::SessionScan, String>,
    proc_workspace_roots: &HashMap<i32, Vec<PathBuf>>,
    reg: &ClaudeRegistrySnapshot,
    agy_homes: &[PathBuf],
    agy_snap: &crate::workbench::conversation::AntigravityDiscoverySnapshot,
    alive_probe: &dyn Fn(u32, u128) -> Liveness,
    hub_read: HubStateRead,
    cap: Option<u32>,
    now_ms: u64,
    run_task_lookup: &dyn Fn(&str) -> Option<String>,
    ledger_task_lookup: &dyn Fn(&str) -> Option<String>,
) -> SessionsReport {
    let resolved_cap = cap
        .unwrap_or(DEFAULT_SESSIONS_CAP)
        .clamp(1, MAX_SESSIONS_CAP);
    let (app_state, hub_snap) = match hub_read {
        HubStateRead::Ok(snap) => (
            AppStateFacet {
                ok: true,
                error: String::new(),
                updated_ms: Some(snap.updated_ms),
            },
            Some(snap),
        ),
        HubStateRead::Unavailable(reason) => (
            AppStateFacet {
                ok: false,
                error: reason,
                updated_ms: None,
            },
            None,
        ),
    };

    let obs = match scan {
        Ok(ref scanned) => {
            let codex_reg = read_codex_registry_snapshot(codex_sessions_dir().as_deref());
            let cursor_reg =
                read_cursor_registry_snapshot(cursor_workspace_storage_dir().as_deref());
            let manvi_reg = read_manvi_registry_snapshot(manvi_sessions_dir_default().as_deref());
            from_scan_snapshot_with(
                &scanned.sessions,
                scanned.caller,
                reg,
                agy_snap,
                &codex_reg,
                &cursor_reg,
                &manvi_reg,
                proc_workspace_roots,
            )
        }
        Err(ref error) => failed_scan(error),
    };
    let mut facet = attribute_with(&obs, worktree_paths, locks, claim_rows);
    augment_ide_peers_with(worktree_paths, agy_homes, agy_snap, alive_probe, &mut facet);

    let mut kinds = Vec::with_capacity(facet.kinds.len());
    for mut kind in facet.kinds {
        kind.ok = kind.ok && kind.unverified == 0 && !kind.truncated;
        if kind.kind == "claude" {
            if let Some(reg_err) = reg.degraded_error() {
                kind.ok = false;
                if kind.error.is_empty() {
                    kind.error = reg_err;
                } else {
                    kind.error = format!("{}; {reg_err}", kind.error);
                }
            }
        }
        if !kind.ok && !kind.error.is_empty() {
            problems.push(format!("{}: {}", kind.kind, kind.error));
        }
        kinds.push(kind);
    }

    let mut attributed: Vec<(String, LiveSession)> = Vec::new();
    for wt in facet.worktrees {
        for session in wt.sessions {
            attributed.push((wt.path.clone(), session));
        }
    }

    let hub_index = hub_snap
        .as_ref()
        .map(|snap| HubIndex::build(snap, &attributed));
    let mut run_task_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut wt_task_cache: HashMap<String, Option<String>> = HashMap::new();

    let mut rows: Vec<SessionRow> = attributed
        .into_iter()
        .map(|(worktree, live)| {
            let (state, state_source, state_age_s) =
                resolve_session_state(&live, reg, hub_index.as_ref(), now_ms);
            let task_id = live
                .run_id
                .as_deref()
                .and_then(|rid| {
                    run_task_cache
                        .entry(rid.to_string())
                        .or_insert_with(|| run_task_lookup(rid))
                        .clone()
                })
                .or_else(|| {
                    wt_task_cache
                        .entry(worktree.clone())
                        .or_insert_with(|| ledger_task_lookup(&worktree))
                        .clone()
                });
            let entrypoint = (!live.entrypoint.is_empty()).then_some(live.entrypoint);
            SessionRow {
                kind: live.kind,
                pid: live.pid,
                start_us: live.start_us,
                is_caller: live.is_caller,
                worktree,
                cwd: live.cwd,
                tree: live.tree,
                run_id: live.run_id,
                task_id,
                parent_pid: live.parent_pid,
                session_id: live.session_id,
                entrypoint,
                state,
                state_source,
                state_age_s,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        (!a.is_caller)
            .cmp(&(!b.is_caller))
            .then_with(|| a.worktree.cmp(&b.worktree))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    let total = u32::try_from(rows.len()).unwrap_or(u32::MAX);
    rows.truncate(resolved_cap as usize);
    let returned = u32::try_from(rows.len()).unwrap_or(u32::MAX);
    let truncated = total > returned;
    let ok = problems.is_empty() && kinds.iter().all(|k| k.ok);
    let error = problems.join("; ");

    SessionsReport {
        repo_path,
        ok,
        error,
        app_state,
        kinds,
        cap: resolved_cap,
        total,
        returned,
        truncated,
        sessions: rows,
    }
}

struct HubIndex<'a> {
    by_key: HashMap<&'a str, &'a HubSessionState>,
    by_provider_sid: HashMap<&'a str, &'a HubSessionState>,
    by_place: HashMap<PathBuf, Vec<&'a HubSessionState>>,
    live_kind_cwd_counts: HashMap<(String, PathBuf), usize>,
}

impl<'a> HubIndex<'a> {
    fn build(snap: &'a HubStateSnapshot, attributed: &[(String, LiveSession)]) -> Self {
        let mut by_key = HashMap::new();
        let mut by_provider_sid = HashMap::new();
        let mut by_place: HashMap<PathBuf, Vec<&HubSessionState>> = HashMap::new();
        for entry in &snap.sessions {
            by_key.insert(entry.key.as_str(), entry);
            if let Some(sid) = entry
                .provider_session_id
                .as_deref()
                .filter(|s| !s.is_empty())
            {
                by_provider_sid.insert(sid, entry);
            }
            if entry.key.starts_with("hook-") {
                if let Some(place) = entry.place.as_deref().filter(|s| !s.is_empty()) {
                    by_place.entry(comparable(place)).or_default().push(entry);
                }
            }
        }
        let mut live_kind_cwd_counts = HashMap::new();
        for (_, live) in attributed {
            let key = (live.kind.clone(), comparable(&live.cwd));
            *live_kind_cwd_counts.entry(key).or_insert(0) += 1;
        }
        Self {
            by_key,
            by_provider_sid,
            by_place,
            live_kind_cwd_counts,
        }
    }

    fn find(&self, live: &LiveSession) -> Option<&'a HubSessionState> {
        if let Some(term_key) = live.terminal_session_id.as_deref() {
            if let Some(entry) = self.by_key.get(term_key).copied() {
                return Some(entry);
            }
        }
        if let Some(sid) = live.session_id.as_deref() {
            if let Some(entry) = self.by_provider_sid.get(sid).copied() {
                return Some(entry);
            }
        }
        let cwd_canon = comparable(&live.cwd);
        if self
            .live_kind_cwd_counts
            .get(&(live.kind.clone(), cwd_canon.clone()))
            .copied()
            .unwrap_or(0)
            != 1
        {
            return None;
        }
        let candidates = self.by_place.get(&cwd_canon)?;
        let matching: Vec<&HubSessionState> = candidates
            .iter()
            .copied()
            .filter(|entry| {
                hook_key_matches_kind(&entry.key, &live.kind)
                    && match (&entry.provider_session_id, &live.session_id) {
                        (Some(a), Some(b)) => a == b,
                        _ => true,
                    }
            })
            .collect();
        (matching.len() == 1).then(|| matching[0])
    }
}

fn hook_key_matches_kind(key: &str, kind: &str) -> bool {
    let Some(rest) = key.strip_prefix("hook-") else {
        return false;
    };
    if rest.starts_with(&format!("{kind}-")) {
        return true;
    }
    !SCANNED_KINDS
        .iter()
        .any(|k| rest.starts_with(&format!("{}-", k.name())))
}

fn resolve_session_state(
    live: &LiveSession,
    reg: &ClaudeRegistrySnapshot,
    hub: Option<&HubIndex<'_>>,
    now_ms: u64,
) -> (String, String, Option<u64>) {
    if let Some(entry) = hub.and_then(|idx| idx.find(live)) {
        return (
            entry.state.clone(),
            "hub".into(),
            Some(now_ms.saturating_sub(entry.changed_ms) / 1000),
        );
    }
    if live.kind == "claude" {
        if let Some(rec) = reg.matching_entry(live.pid, live.start_us.unwrap_or(0)) {
            let state = normalize_registry_status(&rec.entry.status).to_owned();
            let age = rec.mtime_ms.map(|m| now_ms.saturating_sub(m) / 1000);
            return (state, "registry".into(), age);
        }
        if reg.has_corruption_for(live.pid) {
            return ("unknown".into(), "unknown".into(), None);
        }
    }
    ("unknown".into(), "none".into(), None)
}

fn normalize_registry_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "busy" | "working" | "running" => "working",
        "idle" => "idle",
        "blocked" | "waiting" | "attention" | "permission" | "needs_input" | "needs_you" => {
            "blocked"
        }
        "done" | "finished" | "completed" | "stopped" => "done",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn registry(entries: &[(&str, String)]) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        for (name, body) in entries {
            fs::write(dir.path().join(name), body).unwrap();
        }
        dir
    }

    fn entry(pid: u32, cwd: &Path, started_at_ms: u64) -> String {
        serde_json::json!({
            "pid": pid,
            "cwd": cwd,
            "startedAt": started_at_ms,
            "entrypoint": "cli",
            "status": "busy",
            "kind": "interactive",
        })
        .to_string()
    }

    fn always(liveness: Liveness) -> impl Fn(u32, u128) -> Liveness {
        move |_, _| liveness.clone()
    }

    #[test]
    fn a_kind_with_no_detector_is_unknown_not_zero() {
        let reg = registry(&[]);
        let seen = observe_with(Some(reg.path()), &always(Liveness::Alive));
        let facet = attribute(&seen, &["/repo".into()]);
        let codex = facet.kinds.iter().find(|k| k.kind == "codex").unwrap();
        assert!(!codex.ok, "{facet:?}");
        assert!(!codex.error.is_empty());
        let claude = facet.kinds.iter().find(|k| k.kind == "claude").unwrap();
        assert!(claude.ok && claude.sessions == 0, "{facet:?}");
        // One kind unseen makes the facet as a whole not-ok, so `sessions: 0`
        // can never be read as "nobody is running".
        assert!(!facet.ok);
        assert_eq!(facet.sessions, 0);
    }

    #[test]
    fn sessions_are_attributed_to_the_deepest_containing_worktree() {
        let repo = tempfile::TempDir::new().unwrap();
        let main = repo.path().to_path_buf();
        let linked = main.join(".claude/worktrees/lane");
        let nested_cwd = linked.join("src/deep");
        fs::create_dir_all(&nested_cwd).unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        let reg = registry(&[
            ("1.json", entry(101, &main, 1)),
            ("2.json", entry(102, &nested_cwd, 1)),
            ("3.json", entry(103, outside.path(), 1)),
        ]);
        let seen = observe_with(Some(reg.path()), &always(Liveness::Alive));
        let listing = vec![
            main.to_string_lossy().into_owned(),
            linked.to_string_lossy().into_owned(),
        ];
        let facet = attribute(&seen, &listing);
        assert_eq!(facet.sessions, 2, "{facet:?}");
        let row = |p: &Path| {
            facet
                .worktrees
                .iter()
                .find(|w| Path::new(&w.path) == p)
                .unwrap_or_else(|| panic!("no row for {}: {facet:?}", p.display()))
        };
        assert_eq!(
            row(&main)
                .sessions
                .iter()
                .map(|s| s.pid)
                .collect::<Vec<_>>(),
            [101]
        );
        assert_eq!(
            row(&linked)
                .sessions
                .iter()
                .map(|s| s.pid)
                .collect::<Vec<_>>(),
            [102]
        );
    }

    fn session_at(pid: u32, cwd: &Path) -> LiveSession {
        LiveSession {
            kind: "claude".into(),
            pid,
            entrypoint: "cli".into(),
            status: "busy".into(),
            cwd: cwd.to_string_lossy().into_owned(),
            tree: None,
            run_id: None,
            parent_pid: None,
            session_id: None,
            proc_start: None,
            registry_cwd: None,
            start_us: None,
            is_caller: false,
            ide_hosted: false,
            terminal_session_id: None,
        }
    }

    fn observation_of(session: LiveSession) -> Observation {
        vec![KindObservation {
            kind: "claude".into(),
            ok: true,
            live: vec![session],
            ..KindObservation::default()
        }]
    }

    fn owner_of_pid(facet: &LiveSessionFacet, pid: u32) -> Option<&str> {
        facet
            .worktrees
            .iter()
            .find(|row| row.sessions.iter().any(|session| session.pid == pid))
            .map(|row| row.path.as_str())
    }

    /// The process sits in the main checkout. The lane's lock names that pid
    /// and the same start string, so the session belongs to the lane.
    #[test]
    fn a_locked_lane_owns_the_session_whose_process_cwd_is_the_main_checkout() {
        let root = tempfile::tempdir().unwrap();
        let main = root.path().join("main");
        let lane = root.path().join("lane");
        let admin = root.path().join("admin");
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(&lane).unwrap();
        fs::create_dir_all(&admin).unwrap();
        fs::write(lane.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        let start = "Thu Nov  5 17:58:03 2026";
        fs::write(
            admin.join("locked"),
            format!("claude agent lane-1 (pid 42 start {start})\n"),
        )
        .unwrap();
        let mut session = session_at(42, &main);
        session.proc_start = Some(start.into());
        session.session_id = Some("lane-1".into());
        session.registry_cwd = Some(main.to_string_lossy().into_owned());
        let listing = vec![
            main.to_string_lossy().into_owned(),
            lane.to_string_lossy().into_owned(),
        ];
        // A last-claimed cwd of main disagrees with the lock. The lock wins.
        let claim = super::super::claims::FileClaim {
            source: super::super::claims::ClaimSource::Observed,
            session_id: Some("lane-1".into()),
            run_id: None,
            path: "a.rs".into(),
            worktree: main.to_string_lossy().into_owned(),
            ts_ms: 1,
            cwd: Some(main.to_string_lossy().into_owned()),
        };
        let facet = attribute_with(&observation_of(session.clone()), &listing, &[], &[claim]);
        assert_eq!(
            owner_of_pid(&facet, 42).map(Path::new),
            Some(main.as_path()),
            "without the lock the claim cwd is main: {facet:?}"
        );
        let facet = attribute(&observation_of(session), &listing);
        assert_eq!(
            owner_of_pid(&facet, 42).map(Path::new),
            Some(lane.as_path()),
            "the lock file names the lane: {facet:?}"
        );
    }

    #[test]
    fn a_lock_without_a_start_does_not_steal_a_session() {
        let parsed = parse_lock_reason("claude session abc (pid 42)").unwrap();
        assert_eq!(parsed, (42, None));
        let root = tempfile::tempdir().unwrap();
        let main = root.path().join("main");
        let lane = root.path().join("lane");
        let admin = root.path().join("admin");
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(&lane).unwrap();
        fs::create_dir_all(&admin).unwrap();
        fs::write(lane.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("locked"), "claude agent lane-1 (pid 42)\n").unwrap();
        let mut session = session_at(42, &main);
        session.proc_start = Some("Thu Nov  5 17:58:03 2026".into());
        let listing = vec![
            main.to_string_lossy().into_owned(),
            lane.to_string_lossy().into_owned(),
        ];
        assert!(read_worktree_locks(&listing).is_empty());
        let facet = attribute(&observation_of(session), &listing);
        assert_eq!(
            owner_of_pid(&facet, 42).map(Path::new),
            Some(main.as_path()),
            "{facet:?}"
        );
    }

    /// Process cwd and registry cwd name two different checkouts. The hook's
    /// last-claimed cwd is the worktree the session is attributed to.
    #[test]
    fn a_hook_reported_worktree_wins_when_registry_cwd_differs_from_process_cwd() {
        let repo = crate::test_support::git_repo();
        let main = repo.path().to_path_buf();
        let lane = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        super::super::claims::record_observed(
            &main,
            "enter-worktree",
            "a.rs",
            lane.path().to_str().unwrap(),
            super::super::claims::now_ms(),
        )
        .unwrap();
        let mut session = session_at(7, &main);
        session.session_id = Some("enter-worktree".into());
        session.registry_cwd = Some(elsewhere.path().to_string_lossy().into_owned());
        let listing = vec![
            main.to_string_lossy().into_owned(),
            lane.path().to_string_lossy().into_owned(),
            elsewhere.path().to_string_lossy().into_owned(),
        ];
        let facet = attribute(&observation_of(session), &listing);
        assert_eq!(
            owner_of_pid(&facet, 7).map(Path::new),
            Some(lane.path()),
            "{facet:?}"
        );
    }

    /// One parent CLI started two isolation agents: both locks name its pid and
    /// start. That is no evidence for either lane, so the session stays where
    /// its cwd puts it. Before, the first lock listed took it.
    #[test]
    fn two_locks_naming_one_session_move_it_to_neither_lane() {
        let root = tempfile::tempdir().unwrap();
        let main = root.path().join("main");
        fs::create_dir_all(&main).unwrap();
        let start = "Thu Nov  5 17:58:03 2026";
        let mut listing = vec![main.to_string_lossy().into_owned()];
        for lane in ["lane-a", "lane-b"] {
            let checkout = root.path().join(lane);
            let admin = root.path().join(format!("admin-{lane}"));
            fs::create_dir_all(&checkout).unwrap();
            fs::create_dir_all(&admin).unwrap();
            fs::write(
                checkout.join(".git"),
                format!("gitdir: {}\n", admin.display()),
            )
            .unwrap();
            fs::write(
                admin.join("locked"),
                format!("claude agent {lane} (pid 42 start {start})\n"),
            )
            .unwrap();
            listing.push(checkout.to_string_lossy().into_owned());
        }
        assert_eq!(read_worktree_locks(&listing).len(), 2);
        let mut session = session_at(42, &main);
        session.proc_start = Some(start.into());
        let facet = attribute(&observation_of(session), &listing);
        assert_eq!(
            owner_of_pid(&facet, 42).map(Path::new),
            Some(main.as_path()),
            "{facet:?}"
        );
    }

    /// A claim store the attribution could not read in full is said on the
    /// facet, and `ok` drops: before, `if let Ok` made it an empty claim list.
    #[test]
    fn an_unreadable_claim_store_marks_attribution_degraded() {
        let repo = crate::test_support::git_repo();
        let main = repo.path().to_path_buf();
        let common = crate::engine::git_cli::resolve_git_common_dir(&main).unwrap();
        let store = super::super::claims::store_path(&common);
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::write(&store, b"{\"source\":\"obs").unwrap();
        let listing = vec![main.to_string_lossy().into_owned()];
        let facet = attribute(&observation_of(session_at(7, &main)), &listing);
        assert!(!facet.ok, "{facet:?}");
        assert!(
            facet.attribution_error.contains("1 unreadable claim line"),
            "{facet:?}"
        );
        // The session is still attributed, by what could be read.
        assert_eq!(owner_of_pid(&facet, 7).map(Path::new), Some(main.as_path()));

        let clean = crate::test_support::git_repo();
        let clean_listing = vec![clean.path().to_string_lossy().into_owned()];
        let facet = attribute(&observation_of(session_at(8, clean.path())), &clean_listing);
        assert!(facet.attribution_error.is_empty(), "{facet:?}");
    }

    #[test]
    fn a_gone_process_is_dropped_and_an_unjudged_one_is_unverified() {
        let repo = tempfile::TempDir::new().unwrap();
        let reg = registry(&[
            ("1.json", entry(201, repo.path(), 1)),
            ("2.json", entry(202, repo.path(), 1)),
            ("3.json", "{not json".into()),
        ]);
        let probe = |pid: u32, _: u128| match pid {
            201 => Liveness::Gone,
            _ => Liveness::Unknown("permission denied".into()),
        };
        let seen = observe_with(Some(reg.path()), &probe);
        let facet = attribute(&seen, &[repo.path().to_string_lossy().into_owned()]);
        let claude = facet.kinds.iter().find(|k| k.kind == "claude").unwrap();
        assert_eq!(claude.sessions, 0, "{facet:?}");
        // 202 could not be judged and sits in this repo; the unparseable entry
        // could be anywhere. Both are reported, neither is counted as live.
        assert_eq!(claude.unverified, 2, "{facet:?}");
        assert!(facet.worktrees.is_empty());
    }

    #[test]
    fn a_reused_pid_reads_as_gone_through_the_real_birth_probe() {
        // This process started before now, so a registry entry claiming it
        // registered at the Unix epoch names a process that started *after*
        // the session — a pid reuse.
        let repo = tempfile::TempDir::new().unwrap();
        let me = std::process::id();
        let reg = registry(&[("1.json", entry(me, repo.path(), 0))]);
        let seen = observe_with(Some(reg.path()), &process_birth::running_since);
        let facet = attribute(&seen, &[repo.path().to_string_lossy().into_owned()]);
        assert_eq!(facet.sessions, 0, "{facet:?}");
    }

    #[test]
    fn an_unreadable_registry_is_a_failed_detector() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let seen = observe_with(Some(file.path()), &always(Liveness::Alive));
        let claude = seen.iter().find(|k| k.kind == "claude").unwrap();
        assert!(!claude.ok);
        assert!(!claude.error.is_empty());
        let missing = file.path().with_extension("absent");
        let seen = observe_with(Some(&missing), &always(Liveness::Alive));
        assert!(seen.iter().find(|k| k.kind == "claude").unwrap().ok);
    }

    /// Characterization (host-load governor, Part 0): seven live sessions,
    /// five counted. Claude Code writes its registry under the session's own
    /// `CLAUDE_CONFIG_DIR`, so sessions run under a second account's config
    /// directory register where the registry detector never looks. Measured
    /// on the host on 2026-10-09 as 5 counted of 7 live. The registry is now
    /// only the fallback where there is no process scan; the scan's answer to
    /// the same seven is the next test.
    #[test]
    fn characterization_sessions_registered_under_another_config_dir_go_uncounted() {
        let repo = tempfile::TempDir::new().unwrap();
        let mine: Vec<(String, String)> = (0..5)
            .map(|i| (format!("{i}.json"), entry(300 + i, repo.path(), 1)))
            .collect();
        let theirs: Vec<(String, String)> = (5..7)
            .map(|i| (format!("{i}.json"), entry(300 + i, repo.path(), 1)))
            .collect();
        fn as_refs(rows: &[(String, String)]) -> Vec<(&str, String)> {
            rows.iter().map(|(n, b)| (n.as_str(), b.clone())).collect()
        }
        let read_here = registry(&as_refs(&mine));
        let _other_account = registry(&as_refs(&theirs));
        let seen = observe_with(Some(read_here.path()), &always(Liveness::Alive));
        let facet = attribute(&seen, &[repo.path().to_string_lossy().into_owned()]);
        assert_eq!(facet.sessions, 5, "seven are live; {facet:?}");
    }

    fn scanned(
        kind: crate::sysload::AgentKind,
        pid: i32,
        cwd: Option<&Path>,
    ) -> crate::sysload::AgentSession {
        crate::sysload::AgentSession {
            kind,
            pid,
            start_us: 1_000_000,
            cwd: cwd.map(|c| c.to_string_lossy().into_owned()),
            tree: None,
            run_id: None,
            parent_pid: None,
            cpu_rate: crate::sysload::Reading::Value(0),
            footprint: crate::sysload::Reading::Value(1),
            write_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
            members: 1,
            unreadable_members: 0,
            ide_hosted: false,
            terminal_session_id: None,
        }
    }

    /// The fix for the characterization above: all seven are counted from
    /// the process table, five enriched from the registry that has them, and
    /// Codex is observed rather than unknown.
    #[test]
    fn the_process_scan_counts_every_session_whichever_registry_it_used() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        let rows: Vec<(String, String)> = (0..5)
            .map(|i| (format!("{i}.json"), entry(300 + i, repo.path(), 2_000)))
            .collect();
        let refs: Vec<(&str, String)> = rows.iter().map(|(n, b)| (n.as_str(), b.clone())).collect();
        let reg = registry(&refs);
        let mut sessions: Vec<_> = (0..7)
            .map(|i| scanned(AgentKind::Claude, 300 + i, Some(repo.path())))
            .collect();
        sessions.push(scanned(AgentKind::Codex, 400, Some(repo.path())));
        sessions.push(scanned(AgentKind::Antigravity, 401, Some(repo.path())));
        sessions.push(scanned(AgentKind::DevCouncil, 402, Some(repo.path())));
        sessions.push(scanned(AgentKind::Manvi, 403, Some(repo.path())));
        let facet = attribute(
            &from_scan(&sessions, &[reg.path().to_path_buf()]),
            &[repo.path().to_string_lossy().into_owned()],
        );
        assert_eq!(facet.sessions, 11, "{facet:?}");
        assert!(
            facet.ok,
            "all kinds observed, nothing unverified: {facet:?}"
        );
        let claude = facet.kinds.iter().find(|k| k.kind == "claude").unwrap();
        let codex = facet.kinds.iter().find(|k| k.kind == "codex").unwrap();
        let antigravity = facet
            .kinds
            .iter()
            .find(|k| k.kind == "antigravity")
            .unwrap();
        let devcouncil = facet.kinds.iter().find(|k| k.kind == "devcouncil").unwrap();
        let manvi = facet.kinds.iter().find(|k| k.kind == "manvi").unwrap();
        assert_eq!((claude.sessions, codex.sessions), (7, 1));
        assert_eq!(
            (antigravity.sessions, devcouncil.sessions, manvi.sessions),
            (1, 1, 1)
        );
        let rows = &facet.worktrees[0].sessions;
        let busy = rows.iter().filter(|s| s.status == "busy").count();
        assert_eq!(busy, 5, "the five with registry entries are enriched");
    }

    /// Cursor is a scanned kind: its sessions are counted under `cursor`, the
    /// provider the hook path records, and are not dropped as an unknown kind.
    #[test]
    fn a_scanned_cursor_session_is_observed_under_its_own_kind() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        let sessions = vec![scanned(AgentKind::Cursor, 404, Some(repo.path()))];
        let facet = attribute(
            &from_scan(&sessions, &[]),
            &[repo.path().to_string_lossy().into_owned()],
        );
        assert_eq!(facet.sessions, 1, "{facet:?}");
        let cursor = facet.kinds.iter().find(|k| k.kind == "cursor").unwrap();
        assert_eq!(cursor.sessions, 1);
        assert_eq!(facet.worktrees[0].sessions[0].kind, "cursor");
    }

    /// Enrichment reads every config directory's registry, not only the
    /// default one: a session registered under a second account's directory
    /// is enriched as well as counted.
    #[test]
    fn the_process_scan_is_enriched_from_every_config_dirs_registry() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        let default = registry(&[("1.json", entry(501, repo.path(), 2_000))]);
        let work = registry(&[("2.json", entry(502, repo.path(), 2_000))]);
        let sessions = [
            scanned(AgentKind::Claude, 501, Some(repo.path())),
            scanned(AgentKind::Claude, 502, Some(repo.path())),
        ];
        let seen = from_scan(
            &sessions,
            &[default.path().to_path_buf(), work.path().to_path_buf()],
        );
        let claude = seen.iter().find(|k| k.kind == "claude").unwrap();
        assert_eq!(claude.live.len(), 2);
        assert!(
            claude.live.iter().all(|s| s.status == "busy"),
            "{:?}",
            claude.live
        );
    }

    #[test]
    fn a_registry_entry_never_enriches_a_later_process_on_the_same_pid() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        // The entry was written at 1 s; this process started at 1000 s.
        let reg = registry(&[("1.json", entry(77, repo.path(), 1_000))]);
        let mut later = scanned(AgentKind::Claude, 77, Some(repo.path()));
        later.start_us = 1_000_000_000;
        let seen = from_scan(&[later], &[reg.path().to_path_buf()]);
        let claude = seen.iter().find(|k| k.kind == "claude").unwrap();
        assert_eq!(claude.live.len(), 1);
        assert_eq!(
            claude.live[0].status, "",
            "a reused pid inherited a stale status"
        );
    }

    #[test]
    fn a_scanned_session_with_no_readable_directory_is_unverified() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        let seen = from_scan(&[scanned(AgentKind::Codex, 5, None)], &[]);
        let facet = attribute(&seen, &[repo.path().to_string_lossy().into_owned()]);
        let codex = facet.kinds.iter().find(|k| k.kind == "codex").unwrap();
        assert_eq!((codex.sessions, codex.unverified), (0, 1));
        assert!(!facet.ok);
        let failed = attribute(&failed_scan("denied"), &[]);
        assert!(failed
            .kinds
            .iter()
            .all(|k| !k.ok && k.error.contains("denied")));
    }

    #[test]
    fn a_registry_past_its_cap_is_truncated_not_sampled() {
        let repo = tempfile::TempDir::new().unwrap();
        let reg = tempfile::TempDir::new().unwrap();
        for i in 0..=MAX_REGISTRY_ENTRIES {
            fs::write(
                reg.path().join(format!("{i}.json")),
                entry(1000 + i as u32, repo.path(), 1),
            )
            .unwrap();
        }
        let seen = observe_with(Some(reg.path()), &always(Liveness::Alive));
        let facet = attribute(&seen, &[repo.path().to_string_lossy().into_owned()]);
        let claude = facet.kinds.iter().find(|k| k.kind == "claude").unwrap();
        assert!(claude.truncated);
        assert_eq!(claude.sessions as usize, MAX_REGISTRY_ENTRIES);
        assert!(!facet.ok);
    }

    /// A second account's config directory (`~/.claude-work`) holds live
    /// sessions the default directory never sees; reading one directory
    /// counted 5 of 15 here while reporting ok.
    #[test]
    fn sessions_under_every_config_dir_are_counted() {
        let repo = tempfile::TempDir::new().unwrap();
        let home = tempfile::TempDir::new().unwrap();
        for (dir, pid) in [
            (".claude", 301),
            (".claude-work", 302),
            (".claude-lab", 303),
        ] {
            let sessions = home.path().join(dir).join("sessions");
            fs::create_dir_all(&sessions).unwrap();
            fs::write(
                sessions.join(format!("{pid}.json")),
                entry(pid, repo.path(), 1),
            )
            .unwrap();
        }
        // Not a config dir: no `.claude-` prefix, so it is never read.
        fs::create_dir_all(home.path().join("claude-notes/sessions")).unwrap();
        let configs =
            crate::workbench::conversation::config_dirs_in(None, None, None, Some(home.path()));
        assert!(configs.error.is_none(), "{configs:?}");
        let registries: Vec<PathBuf> = configs.dirs.iter().map(|d| d.join("sessions")).collect();
        let seen = observe_registries(&registries, None, &always(Liveness::Alive));
        let facet = attribute(&seen, &[repo.path().to_string_lossy().into_owned()]);
        let claude = facet.kinds.iter().find(|k| k.kind == "claude").unwrap();
        assert_eq!(claude.sessions, 3, "{facet:?}");
        assert!(claude.ok, "{facet:?}");
    }

    fn child_of(
        mut session: crate::sysload::AgentSession,
        parent: i32,
    ) -> crate::sysload::AgentSession {
        session.parent_pid = Some(parent);
        session
    }

    fn pids(nodes: &[LiveSessionNode]) -> Vec<(u32, Vec<u32>)> {
        nodes
            .iter()
            .map(|n| (n.pid, n.children.iter().map(|c| c.pid).collect()))
            .collect()
    }

    /// The process scan already knew each session's launch and ancestor; the
    /// facet used to drop both on the way in.
    #[test]
    fn the_scan_s_launch_and_ancestor_reach_the_live_session() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        let mut launched = scanned(AgentKind::Claude, 700, Some(repo.path()));
        launched.tree = Some("run:run-3".into());
        launched.run_id = Some("run-3".into());
        let child = child_of(scanned(AgentKind::Codex, 701, Some(repo.path())), 700);
        let seen = from_scan(&[launched, child], &[]);
        let claude = seen.iter().find(|k| k.kind == "claude").unwrap();
        assert_eq!(claude.live[0].tree.as_deref(), Some("run:run-3"));
        assert_eq!(claude.live[0].run_id.as_deref(), Some("run-3"));
        assert_eq!(claude.live[0].parent_pid, None);
        let codex = seen.iter().find(|k| k.kind == "codex").unwrap();
        assert_eq!(codex.live[0].parent_pid, Some(700));
        assert_eq!(codex.live[0].tree, None);
    }

    /// Nesting is a second view of the same sessions: the flat list and every
    /// count are what they were without it.
    #[test]
    fn a_child_nests_under_its_parent_and_no_count_changes() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        let root = repo.path();
        let sessions = [
            scanned(AgentKind::Claude, 800, Some(root)),
            child_of(scanned(AgentKind::Claude, 801, Some(root)), 800),
            child_of(scanned(AgentKind::Codex, 802, Some(root)), 801),
            child_of(scanned(AgentKind::Claude, 803, Some(root)), 800),
            scanned(AgentKind::Claude, 804, Some(root)),
        ];
        let seen = from_scan(&sessions, &[]);
        let facet = attribute(&seen, &[root.to_string_lossy().into_owned()]);
        assert_eq!(facet.sessions, 5, "{facet:?}");
        let row = &facet.worktrees[0];
        assert_eq!(
            row.sessions.iter().map(|s| s.pid).collect::<Vec<_>>(),
            [800, 801, 802, 803, 804]
        );
        assert_eq!(pids(&row.children), [(800, vec![801, 803])]);
        assert_eq!(pids(&row.children[0].children[0].children), [(802, vec![])]);
        assert_eq!(row.children[0].children[0].children[0].kind, "codex");
        assert!(!row.children_truncated);
        let claude = facet.kinds.iter().find(|k| k.kind == "claude").unwrap();
        let codex = facet.kinds.iter().find(|k| k.kind == "codex").unwrap();
        assert_eq!((claude.sessions, codex.sessions), (4, 1));
        assert!(facet.ok);
    }

    /// A parent in another worktree is not a node here, and a child whose
    /// parent was never seen stays a plain session with its `parent_pid`.
    #[test]
    fn a_parent_outside_the_worktree_is_not_nested_here() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        let main = repo.path().to_path_buf();
        let linked = main.join(".claude/worktrees/lane");
        fs::create_dir_all(&linked).unwrap();
        let sessions = [
            scanned(AgentKind::Claude, 810, Some(&main)),
            child_of(scanned(AgentKind::Claude, 811, Some(&linked)), 810),
            child_of(scanned(AgentKind::Claude, 812, Some(&linked)), 9_999),
        ];
        let seen = from_scan(&sessions, &[]);
        let facet = attribute(
            &seen,
            &[
                main.to_string_lossy().into_owned(),
                linked.to_string_lossy().into_owned(),
            ],
        );
        assert_eq!(facet.sessions, 3);
        for row in &facet.worktrees {
            assert!(row.children.is_empty(), "{row:?}");
        }
        let lane = facet
            .worktrees
            .iter()
            .find(|w| Path::new(&w.path) == linked)
            .unwrap();
        let by_pid = |pid| lane.sessions.iter().find(|s| s.pid == pid).unwrap();
        assert_eq!(by_pid(811).parent_pid, Some(810));
        assert_eq!(by_pid(812).parent_pid, Some(9_999));
    }

    /// Lineage that loops, or points at itself, still ends: each session is
    /// placed at most once and nothing recurses without bound.
    #[test]
    fn a_looping_or_self_parent_chain_terminates_with_each_session_once() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        let root = repo.path();
        let sessions = [
            child_of(scanned(AgentKind::Claude, 820, Some(root)), 821),
            child_of(scanned(AgentKind::Claude, 821, Some(root)), 820),
            child_of(scanned(AgentKind::Claude, 822, Some(root)), 822),
        ];
        let seen = from_scan(&sessions, &[]);
        let facet = attribute(&seen, &[root.to_string_lossy().into_owned()]);
        let row = &facet.worktrees[0];
        assert_eq!(facet.sessions, 3);
        assert_eq!(pids(&row.children), [(820, vec![821])]);
    }

    #[test]
    fn nesting_stops_at_its_depth_bound_and_says_so() {
        use crate::sysload::AgentKind;
        let repo = tempfile::TempDir::new().unwrap();
        let root = repo.path();
        let depth = MAX_NEST_DEPTH as i32 + 4;
        let sessions: Vec<_> = (0..depth)
            .map(|n| {
                let session = scanned(AgentKind::Claude, 900 + n, Some(root));
                if n == 0 {
                    session
                } else {
                    child_of(session, 900 + n - 1)
                }
            })
            .collect();
        let seen = from_scan(&sessions, &[]);
        let facet = attribute(&seen, &[root.to_string_lossy().into_owned()]);
        let row = &facet.worktrees[0];
        assert!(row.children_truncated, "{row:?}");
        assert_eq!(row.sessions.len() as i32, depth, "the flat list is whole");
        let mut levels = 0;
        let mut at = &row.children[0];
        loop {
            levels += 1;
            match at.children.first() {
                Some(next) => at = next,
                None => break,
            }
        }
        assert_eq!(levels, MAX_NEST_DEPTH);
    }

    /// A registry knows nothing about lineage, and says nothing rather than
    /// "no parent".
    #[test]
    fn a_registry_session_has_no_lineage() {
        let repo = tempfile::TempDir::new().unwrap();
        let reg = registry(&[("1.json", entry(910, repo.path(), 1))]);
        let seen = observe_with(Some(reg.path()), &always(Liveness::Alive));
        let facet = attribute(&seen, &[repo.path().to_string_lossy().into_owned()]);
        let session = &facet.worktrees[0].sessions[0];
        assert_eq!(
            (&session.tree, &session.run_id, session.parent_pid),
            (&None, &None, None)
        );
        assert!(facet.worktrees[0].children.is_empty());
    }

    /// A config-directory list that could not be completed fails the kind: a
    /// directory that was never looked at must not read as zero sessions.
    #[test]
    fn an_incomplete_config_dir_discovery_fails_the_kind() {
        let repo = tempfile::TempDir::new().unwrap();
        let reg = registry(&[("1.json", entry(401, repo.path(), 1))]);
        let seen = observe_registries(
            &[reg.path().to_path_buf()],
            Some("cannot list /home/x for `.claude-*` config directories"),
            &always(Liveness::Alive),
        );
        let claude = seen.iter().find(|k| k.kind == "claude").unwrap();
        assert!(!claude.ok);
        assert!(
            claude.error.contains("config directories"),
            "{}",
            claude.error
        );
        // What was found is still reported, so a partial answer stays useful.
        assert_eq!(claude.live.len(), 1);
    }

    #[test]
    fn sessions_report_states_sources_caller_task_and_bounding() {
        let repo = tempfile::TempDir::new().unwrap();
        let wt = repo.path().join("wt-main");
        fs::create_dir_all(&wt).unwrap();
        let wt_str = wt.to_string_lossy().into_owned();

        let claude_dir = tempfile::TempDir::new().unwrap();
        let reg_path = claude_dir.path();
        fs::write(
            reg_path.join("102.json"),
            serde_json::json!({
                "pid": 102,
                "cwd": &wt_str,
                "startedAt": 1000,
                "entrypoint": "cli",
                "status": "busy",
                "sessionId": "sid-102"
            })
            .to_string(),
        )
        .unwrap();
        // Corrupt entry for PID 103
        fs::write(reg_path.join("103.json"), "{not-valid-json").unwrap();

        let scan_sessions = vec![
            crate::sysload::AgentSession {
                kind: crate::sysload::AgentKind::Claude,
                pid: 101,
                start_us: 100_000,
                cwd: Some(wt_str.clone()),
                tree: Some("run:run-caller".into()),
                run_id: Some("run-caller".into()),
                parent_pid: None,
                footprint: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                cpu_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                write_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                members: 1,
                unreadable_members: 0,
                ide_hosted: false,
                terminal_session_id: Some("term-101".into()),
            },
            crate::sysload::AgentSession {
                kind: crate::sysload::AgentKind::Claude,
                pid: 102,
                start_us: 200_000,
                cwd: Some(wt_str.clone()),
                tree: None,
                run_id: None,
                parent_pid: None,
                footprint: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                cpu_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                write_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                members: 1,
                unreadable_members: 0,
                ide_hosted: false,
                terminal_session_id: None,
            },
            crate::sysload::AgentSession {
                kind: crate::sysload::AgentKind::Claude,
                pid: 103,
                start_us: 300_000,
                cwd: Some(wt_str.clone()),
                tree: None,
                run_id: None,
                parent_pid: None,
                footprint: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                cpu_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                write_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                members: 1,
                unreadable_members: 0,
                ide_hosted: false,
                terminal_session_id: None,
            },
            crate::sysload::AgentSession {
                kind: crate::sysload::AgentKind::Codex,
                pid: 104,
                start_us: 400_000,
                cwd: Some(wt_str.clone()),
                tree: None,
                run_id: None,
                parent_pid: None,
                footprint: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                cpu_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                write_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
                members: 1,
                unreadable_members: 0,
                ide_hosted: false,
                terminal_session_id: None,
            },
        ];
        let reg_snap = read_claude_registry_snapshot(&[reg_path.to_path_buf()], None);
        let now_ms = 50_000;

        // Case 1: App not running (Unavailable) -> app_state.ok == false, registry answers 102, 101 has state_source="none", 103 corrupt="unknown", 104 codex="unknown"/"none"
        let offline = assemble_sessions_report(
            wt_str.clone(),
            std::slice::from_ref(&wt_str),
            &[],
            &[],
            Vec::new(),
            Ok(crate::sysload::SessionScan {
                sessions: scan_sessions.clone(),
                caller: Some(crate::sysload::CallerIdentity {
                    pid: 102,
                    start_us: 200_000,
                }),
            }),
            &reg_snap,
            HubStateRead::Unavailable("app not running".into()),
            None,
            now_ms,
            &|rid| (rid == "run-caller").then(|| "task-1".into()),
            &|_| None,
        );
        assert!(!offline.app_state.ok);
        assert!(offline.app_state.error.contains("app not running"));
        assert!(!offline.ok); // 103.json corrupt sets claude ok=false
        assert_eq!(offline.total, 4);
        assert_eq!(offline.returned, 4);
        assert!(!offline.truncated);
        // Caller 102 is sorted first!
        assert_eq!(offline.sessions[0].pid, 102);
        assert!(offline.sessions[0].is_caller);
        assert_eq!(offline.sessions[0].state, "working");
        assert_eq!(offline.sessions[0].state_source, "registry");
        assert!(offline.sessions[0].state_age_s.is_some());

        let r101 = offline.sessions.iter().find(|s| s.pid == 101).unwrap();
        assert!(!r101.is_caller);
        assert_eq!(r101.run_id.as_deref(), Some("run-caller"));
        assert_eq!(r101.task_id.as_deref(), Some("task-1"));
        assert_eq!(r101.state, "unknown");
        assert_eq!(r101.state_source, "none");

        let r103 = offline.sessions.iter().find(|s| s.pid == 103).unwrap();
        assert_eq!(r103.state, "unknown");
        assert_eq!(r103.state_source, "unknown");

        let r104 = offline.sessions.iter().find(|s| s.pid == 104).unwrap();
        assert_eq!(r104.kind, "codex");
        assert_eq!(r104.state, "unknown");
        assert_eq!(r104.state_source, "none");

        // Case 2: App running -> hub state overrides 101 by terminal_session_id, 102 by session_id, and cap=2 bounds result while keeping caller first.
        let hub = HubStateSnapshot {
            version: 1,
            writer_pid: std::process::id(),
            writer_start_us: 1,
            updated_ms: now_ms,
            sessions: vec![
                HubSessionState {
                    key: "term-101".into(),
                    provider_session_id: None,
                    place: Some(wt_str.clone()),
                    state: "blocked".into(),
                    event: Some("permission_request".into()),
                    changed_ms: now_ms - 5_000,
                    active_subagents: Vec::new(),
                    fully_idle: None,
                },
                HubSessionState {
                    key: "hook-claude-abc".into(),
                    provider_session_id: Some("sid-102".into()),
                    place: Some(wt_str.clone()),
                    state: "done".into(),
                    event: Some("turn_finished".into()),
                    changed_ms: now_ms - 12_000,
                    active_subagents: Vec::new(),
                    fully_idle: None,
                },
            ],
        };
        let online = assemble_sessions_report(
            wt_str.clone(),
            &[wt_str],
            &[],
            &[],
            Vec::new(),
            Ok(crate::sysload::SessionScan {
                sessions: scan_sessions,
                caller: Some(crate::sysload::CallerIdentity {
                    pid: 102,
                    start_us: 200_000,
                }),
            }),
            &reg_snap,
            HubStateRead::Ok(hub),
            Some(2),
            now_ms,
            &|_| None,
            &|_| None,
        );
        assert!(online.app_state.ok);
        assert_eq!(online.cap, 2);
        assert_eq!(online.total, 4);
        assert_eq!(online.returned, 2);
        assert!(online.truncated);
        assert_eq!(online.sessions[0].pid, 102);
        assert_eq!(online.sessions[0].state, "done");
        assert_eq!(online.sessions[0].state_source, "hub");
        assert_eq!(online.sessions[0].state_age_s, Some(12));
        assert_eq!(online.sessions[1].pid, 101);
        assert_eq!(online.sessions[1].state, "blocked");
        assert_eq!(online.sessions[1].state_source, "hub");
        assert_eq!(online.sessions[1].state_age_s, Some(5));
    }

    #[test]
    fn augment_ide_peers_surfaces_antigravity_from_peers_json_and_presence_lock() {
        let repo = crate::test_support::git_repo();
        let repo_str = repo.path().to_string_lossy().into_owned();
        let common = crate::engine::git_cli::resolve_git_common_dir(repo.path()).unwrap();
        let lanes_dir = common.join("gitpulse").join("lanes");
        std::fs::create_dir_all(&lanes_dir).unwrap();

        let agy_home = tempfile::tempdir().unwrap();
        let presence_dir = agy_home.path().join("presence");
        std::fs::create_dir_all(&presence_dir).unwrap();

        let conv_locked = "aaaaaaaa-1111-4222-8333-444444444444";
        let conv_locked_2 = "cccccccc-1111-4222-8333-444444444444";
        let conv_stale = "bbbbbbbb-1111-4222-8333-444444444444";
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(presence_dir.join(format!("{conv_locked}.lock")))
            .unwrap();
        let lock_file_2 = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(presence_dir.join(format!("{conv_locked_2}.lock")))
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            assert_eq!(
                unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
            assert_eq!(
                unsafe { libc::flock(lock_file_2.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
        }
        std::fs::write(presence_dir.join(format!("{conv_stale}.lock")), b"").unwrap();

        let peers_json = serde_json::json!({
            "peers": [
                {
                    "peer_id": format!("agy:{conv_locked}"),
                    "provider": "antigravity",
                    "surface": "ide",
                    "provider_session_id": conv_locked,
                    "pid": 40908,
                    "worktree_path": repo_str,
                    "turn_state": "idle",
                    "updated_at_ms": 1000
                },
                {
                    "peer_id": format!("agy:{conv_locked_2}"),
                    "provider": "agy",
                    "surface": "ide",
                    "provider_session_id": conv_locked_2,
                    "pid": 40908,
                    "worktree_path": repo_str,
                    "turn_state": "running",
                    "updated_at_ms": 1001
                },
                {
                    "peer_id": format!("agy:{conv_stale}"),
                    "provider": "agy",
                    "surface": "ide",
                    "provider_session_id": conv_stale,
                    "worktree_path": repo_str,
                    "turn_state": "exited",
                    "updated_at_ms": 1000
                }
            ]
        });
        std::fs::write(
            lanes_dir.join("peers.json"),
            serde_json::to_vec_pretty(&peers_json).unwrap(),
        )
        .unwrap();

        let obs = from_scan(&[], &[]);
        let mut facet = attribute_with(&obs, std::slice::from_ref(&repo_str), &[], &[]);
        let homes = vec![agy_home.path().to_path_buf()];
        augment_ide_peers_in(
            std::slice::from_ref(&repo_str),
            &homes,
            &|_, _| Liveness::Gone,
            &mut facet,
        );

        let agy = facet
            .kinds
            .iter()
            .find(|k| k.kind == "antigravity")
            .expect("antigravity kind status");
        if cfg!(unix) {
            assert_eq!(
                agy.sessions, 2,
                "both presence-locked agy IDE sessions sharing pid must be surfaced: {facet:?}"
            );
            assert_eq!(facet.sessions, 2, "{facet:?}");
            assert_eq!(facet.worktrees[0].sessions.len(), 2);
            let sids: Vec<Option<&str>> = facet.worktrees[0]
                .sessions
                .iter()
                .map(|s| s.session_id.as_deref())
                .collect();
            assert!(sids.contains(&Some(conv_locked)), "{sids:?}");
            assert!(sids.contains(&Some(conv_locked_2)), "{sids:?}");
            assert!(facet.worktrees[0].sessions.iter().all(|s| s.ide_hosted));

            // Second augmentation pass must deduplicate without double-counting.
            augment_ide_peers_in(
                std::slice::from_ref(&repo_str),
                &homes,
                &|_, _| Liveness::Gone,
                &mut facet,
            );
            assert_eq!(
                facet
                    .kinds
                    .iter()
                    .find(|k| k.kind == "antigravity")
                    .unwrap()
                    .sessions,
                2
            );
        }
        drop(lock_file);
        drop(lock_file_2);
    }

    /// Every conversation of one IDE window records the IDE's language-server pid, so a live
    /// pid must not surface a conversation nobody has touched for days: only its own
    /// presence lock, or recent activity, does.
    #[test]
    fn augment_ide_peers_skips_a_conversation_that_only_shares_the_live_ide_pid() {
        let repo = crate::test_support::git_repo();
        let repo_str = repo.path().to_string_lossy().into_owned();
        let common = crate::engine::git_cli::resolve_git_common_dir(repo.path()).unwrap();
        let lanes_dir = common.join("gitpulse").join("lanes");
        std::fs::create_dir_all(&lanes_dir).unwrap();
        let agy_home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(agy_home.path().join("presence")).unwrap();

        let (recent, stale) = (
            "aaaaaaaa-2222-4222-8333-444444444444",
            "bbbbbbbb-2222-4222-8333-444444444444",
        );
        let now_ms = crate::engine::agent_bus::now_epoch_ms();
        let record = |sid: &str, updated_at_ms: u64| {
            serde_json::json!({
                "peer_id": format!("agy:{sid}"),
                "provider": "agy",
                "surface": "ide",
                "provider_session_id": sid,
                "pid": 40908,
                "proc_start_ns": 1,
                "worktree_path": repo_str,
                "turn_state": "idle",
                "updated_at_ms": updated_at_ms,
            })
        };
        let fifty_hours_ms = 50 * 60 * 60 * 1000;
        std::fs::write(
            lanes_dir.join("peers.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "peers": [record(recent, now_ms), record(stale, now_ms - fifty_hours_ms)]
            }))
            .unwrap(),
        )
        .unwrap();

        let obs = from_scan(&[], &[]);
        let mut facet = attribute_with(&obs, std::slice::from_ref(&repo_str), &[], &[]);
        augment_ide_peers_in(
            std::slice::from_ref(&repo_str),
            &[agy_home.path().to_path_buf()],
            &|_, _| Liveness::Alive,
            &mut facet,
        );

        let sids: Vec<Option<&str>> = facet
            .worktrees
            .iter()
            .flat_map(|w| w.sessions.iter().map(|s| s.session_id.as_deref()))
            .collect();
        assert_eq!(sids, vec![Some(recent)], "{facet:?}");
    }

    #[test]
    fn procscan_antigravity_matches_workspace_mapping_presence_lock_and_rejects_pid_reuse() {
        use crate::sysload::AgentKind;
        use crate::workbench::conversation::{
            agy_workspace_mapping_path, antigravity_homes_in, discover_antigravity_sessions_in,
        };

        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("home");
        let agy_home = sandbox.path().join("agy-home");
        let cli_home = home.join(".gemini").join("antigravity-cli");
        let waylode_cfg = sandbox.path().join("waylode-cfg");
        let repo_a = crate::test_support::git_repo();
        let repo_b = crate::test_support::git_repo();
        let repo_a_str = repo_a.path().to_string_lossy().into_owned();
        let repo_b_str = repo_b.path().to_string_lossy().into_owned();

        std::fs::create_dir_all(agy_home.join("presence")).unwrap();
        std::fs::create_dir_all(agy_home.join("brain")).unwrap();
        std::fs::create_dir_all(cli_home.join("presence")).unwrap();

        let ide_sid = "11111111-aaaa-4111-8111-111111111111";
        let cli_sid = "22222222-bbbb-4222-8222-222222222222";
        let reused_sid = "33333333-cccc-4333-8333-333333333333";

        let ide_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(agy_home.join("presence").join(format!("{ide_sid}.lock")))
            .unwrap();
        let cli_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(cli_home.join("presence").join(format!("{cli_sid}.lock")))
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            assert_eq!(
                unsafe { libc::flock(ide_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
            assert_eq!(
                unsafe { libc::flock(cli_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
        }

        // Write multi-workspace mapping for IDE PID 5001 (start_us = 2_000_000)
        // and a stale mapping for reused PID 5002 (old proc_start_ns = 1_000_000).
        for (sid, pid, start_ns, ws) in [
            (
                ide_sid,
                5001u32,
                2_000_000_000u64,
                vec![repo_a_str.clone(), repo_b_str.clone()],
            ),
            (reused_sid, 5002u32, 1_000_000u64, vec![repo_a_str.clone()]),
        ] {
            let p = agy_workspace_mapping_path(&waylode_cfg, sid).unwrap();
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(
                p,
                serde_json::json!({
                    "session_id": sid,
                    "workspacePaths": ws,
                    "cwd": repo_a_str,
                    "pid": pid,
                    "proc_start_ns": start_ns,
                    "surface": "ide",
                    "updated_at_ms": 5000
                })
                .to_string(),
            )
            .unwrap();
        }

        let homes = antigravity_homes_in(Some(agy_home.clone()), Some(&home));
        let agy_snap = discover_antigravity_sessions_in(&homes, Some(&waylode_cfg));

        let mut ide_proc = scanned(AgentKind::Antigravity, 5001, Some(repo_a.path()));
        ide_proc.ide_hosted = true;
        ide_proc.start_us = 2_000_000;

        let mut cli_proc = scanned(AgentKind::Antigravity, 5003, Some(repo_b.path()));
        cli_proc.ide_hosted = false;
        cli_proc.start_us = 3_000_000;

        // PID 5002 started much later (100s) than `reused_sid`'s recorded 1ms -> must NOT inherit `reused_sid`.
        let mut reused_proc = scanned(AgentKind::Antigravity, 5002, Some(repo_a.path()));
        reused_proc.ide_hosted = true;
        reused_proc.start_us = 100_000_000;

        let mut proc_roots = HashMap::new();
        proc_roots.insert(
            5001,
            vec![repo_a.path().to_path_buf(), repo_b.path().to_path_buf()],
        );

        let reg = ClaudeRegistrySnapshot::default();
        let obs = from_scan_snapshot_with(
            &[ide_proc, cli_proc, reused_proc],
            None,
            &reg,
            &agy_snap,
            &CodexRegistrySnapshot::default(),
            &CursorRegistrySnapshot::default(),
            &ManviRegistrySnapshot::default(),
            &proc_roots,
        );

        let agy = obs.iter().find(|k| k.kind == "antigravity").unwrap();
        let s_ide = agy.live.iter().find(|s| s.pid == 5001).unwrap();
        assert_eq!(s_ide.session_id.as_deref(), Some(ide_sid));
        assert_eq!(s_ide.entrypoint, "ide");
        assert_eq!(s_ide.start_us, Some(2_000_000));

        let s_reused = agy.live.iter().find(|s| s.pid == 5002).unwrap();
        assert_ne!(
            s_reused.session_id.as_deref(),
            Some(reused_sid),
            "reused PID must never inherit an earlier session's UUID"
        );

        #[cfg(unix)]
        {
            let s_cli = agy.live.iter().find(|s| s.pid == 5003).unwrap();
            assert_eq!(
                s_cli.session_id.as_deref(),
                Some(cli_sid),
                "unmapped agy CLI process must resolve UUID from locked antigravity-cli presence lock"
            );
            assert_eq!(s_cli.entrypoint, "cli");
        }

        // Multi-workspace attribution: IDE PID 5001 (whose primary cwd is repo_a)
        // must ALSO be attributed when querying repo_b!
        let facet_b = attribute_with(&obs, std::slice::from_ref(&repo_b_str), &[], &[]);
        assert!(
            facet_b
                .worktrees
                .iter()
                .flat_map(|w| w.sessions.iter())
                .any(|s| s.pid == 5001 && s.session_id.as_deref() == Some(ide_sid)),
            "multi-workspace Antigravity IDE must be visible in secondary workspace repo_b: {facet_b:?}"
        );

        drop(ide_lock);
        drop(cli_lock);
    }

    #[test]
    fn assemble_sessions_report_wires_augment_ide_peers_alongside_other_agents() {
        use crate::sysload::AgentKind;
        use crate::workbench::conversation::{
            agy_workspace_mapping_path, discover_antigravity_sessions_in,
        };

        let repo = crate::test_support::git_repo();
        let repo_str = repo.path().to_string_lossy().into_owned();
        let common = crate::engine::git_cli::resolve_git_common_dir(repo.path()).unwrap();
        let lanes_dir = common.join("gitpulse").join("lanes");
        std::fs::create_dir_all(&lanes_dir).unwrap();

        let sandbox = tempfile::tempdir().unwrap();
        let agy_home = sandbox.path().join("agy");
        let waylode_cfg = sandbox.path().join("waylode-cfg");
        std::fs::create_dir_all(agy_home.join("presence")).unwrap();

        let conv_peers = "dddddddd-1111-4222-8333-444444444444";
        let conv_ws_only = "eeeeeeee-1111-4222-8333-444444444444";

        let lock1 = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(agy_home.join("presence").join(format!("{conv_peers}.lock")))
            .unwrap();
        let lock2 = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(
                agy_home
                    .join("presence")
                    .join(format!("{conv_ws_only}.lock")),
            )
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            assert_eq!(
                unsafe { libc::flock(lock1.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
            assert_eq!(
                unsafe { libc::flock(lock2.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
        }

        // conv_peers is in peers.json with proc_start_ns; conv_ws_only is only in agy-workspaces.
        std::fs::write(
            lanes_dir.join("peers.json"),
            serde_json::json!({
                "peers": [{
                    "peer_id": format!("agy:{conv_peers}"),
                    "provider": "agy",
                    "surface": "ide",
                    "provider_session_id": conv_peers,
                    "pid": 77100,
                    "proc_start_ns": 9_000_000_000u64,
                    "worktree_path": repo_str,
                    "turn_state": "idle",
                    "updated_at_ms": 1000
                }]
            })
            .to_string(),
        )
        .unwrap();

        let ws_path = agy_workspace_mapping_path(&waylode_cfg, conv_ws_only).unwrap();
        std::fs::create_dir_all(ws_path.parent().unwrap()).unwrap();
        std::fs::write(
            ws_path,
            serde_json::json!({
                "session_id": conv_ws_only,
                "workspacePaths": [repo_str],
                "pid": 77100,
                "proc_start_ns": 9_000_000_000u64,
                "surface": "ide",
                "updated_at_ms": 2000
            })
            .to_string(),
        )
        .unwrap();

        let agy_homes = vec![agy_home];
        let agy_snap = discover_antigravity_sessions_in(&agy_homes, Some(&waylode_cfg));

        let scan_sessions = vec![
            scanned(AgentKind::Claude, 70001, Some(repo.path())),
            scanned(AgentKind::Codex, 70002, Some(repo.path())),
            scanned(AgentKind::Manvi, 70003, Some(repo.path())),
        ];
        let reg = ClaudeRegistrySnapshot::default();
        let report = assemble_sessions_report_with(
            repo_str.clone(),
            std::slice::from_ref(&repo_str),
            &[],
            &[],
            Vec::new(),
            Ok(crate::sysload::SessionScan {
                sessions: scan_sessions,
                caller: None,
            }),
            &HashMap::new(),
            &reg,
            &agy_homes,
            &agy_snap,
            &|_, _| Liveness::Gone,
            HubStateRead::Unavailable("offline".into()),
            None,
            10_000,
            &|_| None,
            &|_| None,
        );

        let kinds_present: Vec<&str> = report.sessions.iter().map(|s| s.kind.as_str()).collect();
        assert!(kinds_present.contains(&"claude"));
        assert!(kinds_present.contains(&"codex"));
        assert!(kinds_present.contains(&"manvi"));

        if cfg!(unix) {
            let agy_rows: Vec<&SessionRow> = report
                .sessions
                .iter()
                .filter(|s| s.kind == "antigravity")
                .collect();
            assert_eq!(
                agy_rows.len(),
                2,
                "both external presence-locked Antigravity IDE sessions must surface in assemble_sessions_report: {:?}",
                report.sessions
            );
            let sids: Vec<Option<&str>> =
                agy_rows.iter().map(|r| r.session_id.as_deref()).collect();
            assert!(sids.contains(&Some(conv_peers)), "{sids:?}");
            assert!(sids.contains(&Some(conv_ws_only)), "{sids:?}");
            assert!(agy_rows.iter().all(|r| r.start_us == Some(9_000_000)));
        }

        drop(lock1);
        drop(lock2);
    }

    #[test]
    fn extra_workspaces_attribute_distinct_repos_but_never_hijack_same_repo_linked_worktree() {
        let repo_a = crate::test_support::git_repo();
        let repo_b = crate::test_support::git_repo();
        crate::test_support::git_in(repo_a.path(), &["commit", "--allow-empty", "-m", "init"]);
        let lane_parent = tempfile::tempdir().unwrap();
        let lane_a = lane_parent.path().join("lane-a");
        let lane_a_str = lane_a.to_string_lossy().into_owned();
        crate::test_support::git_in(
            repo_a.path(),
            &["worktree", "add", "-b", "lane-a", &lane_a_str],
        );

        let repo_a_str = repo_a.path().to_string_lossy().into_owned();
        let repo_b_str = repo_b.path().to_string_lossy().into_owned();

        // Case 1: primary cwd is `repo_a` (`registry_cwd = None`), extra_workspaces has `[repo_a, lane_a, repo_b]`.
        let mut session = session_at(9001, repo_a.path());
        session.kind = "antigravity".into();
        session.ide_hosted = true;
        let obs = vec![KindObservation {
            kind: "antigravity".into(),
            ok: true,
            live: vec![session.clone()],
            workspace_paths_by_pid: HashMap::from([(
                9001,
                vec![repo_a_str.clone(), lane_a_str.clone(), repo_b_str.clone()],
            )]),
            ..KindObservation::default()
        }];

        let facet_lane = attribute_with(&obs, std::slice::from_ref(&lane_a_str), &[], &[]);
        assert_eq!(
            facet_lane.sessions, 0,
            "IDE session standing in main of repo_a must not hijack same-repo linked worktree lane-a: {facet_lane:?}"
        );

        let facet_b = attribute_with(&obs, std::slice::from_ref(&repo_b_str), &[], &[]);
        assert_eq!(
            owner_of_pid(&facet_b, 9001).map(Path::new),
            Some(repo_b.path()),
            "distinct repo_b in extra_workspaces must still attribute cleanly: {facet_b:?}"
        );

        // Case 2: `registry_cwd` points to `repo_a` even when `cwd` is `/`.
        let mut reg_session = session_at(9002, Path::new("/"));
        reg_session.kind = "antigravity".into();
        reg_session.ide_hosted = true;
        reg_session.registry_cwd = Some(repo_a_str);
        let obs_reg = vec![KindObservation {
            kind: "antigravity".into(),
            ok: true,
            live: vec![reg_session],
            workspace_paths_by_pid: HashMap::from([(
                9002,
                vec![lane_a_str.clone(), repo_b_str.clone()],
            )]),
            ..KindObservation::default()
        }];

        let facet_lane_reg = attribute_with(&obs_reg, std::slice::from_ref(&lane_a_str), &[], &[]);
        assert_eq!(
            facet_lane_reg.sessions, 0,
            "IDE session with registry_cwd in repo_a must not hijack same-repo linked worktree lane-a: {facet_lane_reg:?}"
        );
        let facet_b_reg = attribute_with(&obs_reg, std::slice::from_ref(&repo_b_str), &[], &[]);
        assert_eq!(
            owner_of_pid(&facet_b_reg, 9002).map(Path::new),
            Some(repo_b.path()),
            "distinct repo_b must still attribute when registry_cwd is repo_a: {facet_b_reg:?}"
        );
    }
}

/// `peers.json` is read here through its own narrow record. The creation identity written beside
/// the start stamp must reach this reader, or its liveness check silently stays on the stamp.
#[cfg(test)]
mod ide_peer_identity_tests {
    use super::*;

    #[test]
    fn the_creation_identity_is_read_beside_the_start_stamp_and_its_absence_is_fine() {
        let with: IdePeerRecord = serde_json::from_value(serde_json::json!({
            "pid": 7, "proc_start_ns": 9, "proc_identity": "linux:b:7:9"
        }))
        .unwrap();
        assert_eq!(with.proc_identity.as_deref(), Some("linux:b:7:9"));
        let without: IdePeerRecord =
            serde_json::from_value(serde_json::json!({ "pid": 7, "proc_start_ns": 9 })).unwrap();
        assert_eq!(without.proc_identity, None);
    }
}

#[cfg(test)]
mod fixture_tests {
    use super::fixture_observation;

    /// A fixture that cannot be read or parsed must not read as a quiet host:
    /// every kind is a failed scan that says which file it was.
    #[test]
    fn a_session_fixture_that_cannot_be_parsed_is_a_failed_scan_not_a_quiet_host() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("sessions.json");
        std::fs::write(&path, br#"[{"kind":"manvi","ok":true,"extra":1}]"#).expect("write");
        for seen in [
            fixture_observation(&path),
            fixture_observation(&dir.path().join("absent.json")),
        ] {
            assert!(
                !seen.is_empty()
                    && seen
                        .iter()
                        .all(|kind| !kind.ok && kind.error.contains("session fixture")),
                "{seen:?}"
            );
        }
        std::fs::write(
            &path,
            br#"[{"kind":"manvi","ok":true,"unverified":[null]}]"#,
        )
        .expect("write");
        let seen = fixture_observation(&path);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].ok && seen[0].kind == "manvi" && seen[0].unverified == vec![None]);
    }
}

#[cfg(test)]
mod provider_registry_tests {
    use super::*;
    use crate::sysload::{AgentKind, AgentSession};

    fn make_scanned(kind: AgentKind, pid: i32, cwd: &Path, start_us: u64) -> AgentSession {
        AgentSession {
            kind,
            pid,
            cwd: Some(cwd.to_string_lossy().into_owned()),
            tree: None,
            run_id: None,
            parent_pid: None,
            start_us,
            cpu_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
            footprint: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
            write_rate: crate::sysload::Reading::Unavailable(crate::sysload::Why::Unsupported),
            members: 1,
            unreadable_members: 0,
            ide_hosted: matches!(kind, AgentKind::Cursor | AgentKind::Antigravity),
            terminal_session_id: None,
        }
    }

    fn write_cursor_vscdb(dir: &Path, composer_json: &str) {
        let db_path = dir.join("state.vscdb");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            ("composer.composerData", composer_json),
        )
        .unwrap();
    }

    #[test]
    fn codex_cursor_manvi_native_registries_populate_session_id_and_reject_pid_reuse() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let worktree_b = tmp.path().join("repo-lane");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&worktree_b).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        let wt_b_str = worktree_b.to_string_lossy().into_owned();

        // 1. Codex rollout index under ~/.codex/sessions/2026/10/12/*.jsonl
        let codex_dir = tmp.path().join("codex-sessions");
        let nested = codex_dir.join("2026/10/12");
        std::fs::create_dir_all(&nested).unwrap();
        let base_ms: u64 = 1_760_000_000_000;
        std::fs::write(
            nested.join("rollout-live.jsonl"),
            format!(
                "{}\n{{\"type\":\"turn\"}}\n",
                serde_json::json!({
                    "timestamp": base_ms,
                    "type": "session_meta",
                    "payload": {
                        "id": "codex-live-sid-1",
                        "cwd": repo_str,
                        "pid": 41001,
                        "startedAt": base_ms
                    }
                })
            ),
        )
        .unwrap();
        // Stale PID reuse entry written well before the new process started.
        std::fs::write(
            nested.join("rollout-stale.jsonl"),
            serde_json::json!({
                "timestamp": base_ms,
                "type": "session_meta",
                "payload": {
                    "id": "codex-stale-sid",
                    "cwd": repo_str,
                    "pid": 41002,
                    "startedAt": base_ms
                }
            })
            .to_string(),
        )
        .unwrap();

        // 2. Cursor workspaceStorage/<hash>/workspace.json + state.vscdb
        let cursor_dir = tmp.path().join("cursor-storage");
        let ws_hash = cursor_dir.join("abc123");
        std::fs::create_dir_all(&ws_hash).unwrap();
        let folder_uri = if cfg!(windows) {
            format!("file:///{}", repo_str.replace('\\', "/"))
        } else {
            format!("file://{repo_str}")
        };
        std::fs::write(
            ws_hash.join("workspace.json"),
            serde_json::json!({ "folder": folder_uri }).to_string(),
        )
        .unwrap();
        write_cursor_vscdb(
            &ws_hash,
            &serde_json::json!({
                "selectedComposerId": "cursor-composer-sid-1",
                "allComposers": [{
                    "composerId": "cursor-composer-sid-1",
                    "lastUpdatedAt": base_ms
                }]
            })
            .to_string(),
        );

        // 3. Manvi Waylode-managed PID registry (<waylode_config>/manvi-sessions/<pid>.json)
        let manvi_dir = tmp.path().join("manvi-sessions");
        std::fs::create_dir_all(&manvi_dir).unwrap();
        let proc_start_ns: u64 = base_ms * 1_000_000;
        std::fs::write(
            manvi_dir.join("43001.json"),
            serde_json::json!({
                "pid": 43001,
                "sessionId": "manvi-live-sid-1",
                "cwd": repo_str,
                "startedAt": base_ms,
                "procStartNs": proc_start_ns,
                "entrypoint": "cli"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            manvi_dir.join("43002.json"),
            serde_json::json!({
                "pid": 43002,
                "sessionId": "manvi-stale-sid",
                "cwd": repo_str,
                "startedAt": base_ms,
                "procStartNs": proc_start_ns,
                "entrypoint": "cli"
            })
            .to_string(),
        )
        .unwrap();

        let live_start_us = base_ms * 1_000;
        // 30 seconds after the registry entry (> BIRTH_CLOCK_SLACK_NANOS = 5s) -> PID reuse.
        let reused_start_us = (base_ms + 30_000) * 1_000;

        let scanned = vec![
            make_scanned(AgentKind::Codex, 41001, &repo, live_start_us),
            make_scanned(AgentKind::Codex, 41002, &repo, reused_start_us),
            make_scanned(AgentKind::Cursor, 42001, &repo, live_start_us),
            make_scanned(AgentKind::Cursor, 42002, &repo, reused_start_us),
            make_scanned(AgentKind::Manvi, 43001, &repo, live_start_us),
            make_scanned(AgentKind::Manvi, 43002, &repo, reused_start_us),
        ];

        let obs = from_scan_with_provider_registries(
            &scanned,
            None,
            &[],
            Some(&codex_dir),
            Some(&cursor_dir),
            Some(&manvi_dir),
        );

        let find_sid = |kind: &str, pid: u32| -> Option<String> {
            obs.iter()
                .find(|k| k.kind == kind)
                .and_then(|k| k.live.iter().find(|s| s.pid == pid))
                .and_then(|s| s.session_id.clone())
        };

        assert_eq!(
            find_sid("codex", 41001).as_deref(),
            Some("codex-live-sid-1")
        );
        assert_eq!(
            find_sid("codex", 41002),
            None,
            "reused Codex PID must not inherit stale session_id"
        );

        assert_eq!(
            find_sid("cursor", 42001).as_deref(),
            Some("cursor-composer-sid-1")
        );
        assert_eq!(
            find_sid("cursor", 42002),
            None,
            "newer Cursor process must not inherit stale state"
        );

        assert_eq!(
            find_sid("manvi", 43001).as_deref(),
            Some("manvi-live-sid-1")
        );
        assert_eq!(
            find_sid("manvi", 43002),
            None,
            "reused Manvi PID must not inherit stale session_id"
        );

        // Verify `owner_of_with_workspaces` attributes all three providers via their
        // native `LiveSession.session_id` without any `lanes/peers.json`.
        let roots = vec![
            (repo_str.clone(), comparable(&repo_str)),
            (wt_b_str.clone(), comparable(&wt_b_str)),
        ];
        let claims = vec![
            super::super::claims::FileClaim {
                source: super::super::claims::ClaimSource::Observed,
                session_id: Some("codex-live-sid-1".into()),
                run_id: None,
                path: "src/a.rs".into(),
                worktree: wt_b_str.clone(),
                ts_ms: base_ms,
                cwd: Some(wt_b_str.clone()),
            },
            super::super::claims::FileClaim {
                source: super::super::claims::ClaimSource::Observed,
                session_id: Some("cursor-composer-sid-1".into()),
                run_id: None,
                path: "src/b.rs".into(),
                worktree: wt_b_str.clone(),
                ts_ms: base_ms,
                cwd: Some(wt_b_str.clone()),
            },
            super::super::claims::FileClaim {
                source: super::super::claims::ClaimSource::Observed,
                session_id: Some("manvi-live-sid-1".into()),
                run_id: None,
                path: "src/c.rs".into(),
                worktree: wt_b_str.clone(),
                ts_ms: base_ms,
                cwd: Some(wt_b_str.clone()),
            },
        ];

        for (kind, pid) in [("codex", 41001), ("cursor", 42001), ("manvi", 43001)] {
            let session = obs
                .iter()
                .find(|k| k.kind == kind)
                .unwrap()
                .live
                .iter()
                .find(|s| s.pid == pid)
                .unwrap();
            assert_eq!(
                owner_of_with_workspaces(session, &roots, &[], &claims, &[]),
                Some(wt_b_str.as_str()),
                "{kind} session must attribute to claimed worktree via native session_id"
            );
        }
    }

    #[test]
    fn fallback_platform_reports_cursor_as_unknown_not_zero_and_reads_provider_registries() {
        assert!(
            UNOBSERVABLE_KINDS.iter().any(|(kind, _)| *kind == "cursor"),
            "UNOBSERVABLE_KINDS must include cursor"
        );

        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude");
        std::fs::create_dir_all(&claude_dir).unwrap();

        let seen = observe_with(Some(&claude_dir), &|_, _| Liveness::Alive);
        let cursor = seen
            .iter()
            .find(|k| k.kind == "cursor")
            .expect("cursor kind present");
        assert!(
            !cursor.ok,
            "cursor must be reported unknown on fallback platforms"
        );
        assert!(
            !cursor.error.is_empty(),
            "cursor must carry an explicit reason"
        );

        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        let base_ms: u64 = 1_760_000_000_000;

        let manvi_dir = tmp.path().join("manvi");
        std::fs::create_dir_all(&manvi_dir).unwrap();
        std::fs::write(
            manvi_dir.join("55001.json"),
            serde_json::json!({
                "pid": 55001,
                "sessionId": "manvi-fallback-sid",
                "cwd": repo_str,
                "startedAt": base_ms,
                "entrypoint": "cli"
            })
            .to_string(),
        )
        .unwrap();

        let obs = observe_registries_with(
            &[claude_dir],
            None,
            None,
            None,
            Some(&manvi_dir),
            &|pid, _| {
                if pid == 55001 {
                    Liveness::Alive
                } else {
                    Liveness::Gone
                }
            },
        );
        let manvi = obs.iter().find(|k| k.kind == "manvi").unwrap();
        assert_eq!(manvi.live.len(), 1);
        assert_eq!(
            manvi.live[0].session_id.as_deref(),
            Some("manvi-fallback-sid")
        );
        let cursor_fb = obs.iter().find(|k| k.kind == "cursor").unwrap();
        assert!(!cursor_fb.ok);
    }
}
