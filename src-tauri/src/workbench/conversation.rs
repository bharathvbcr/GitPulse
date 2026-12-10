//! `runs.conversation`: whether an ended attempt's Claude Code conversation can
//! be picked up again, and with what.
//!
//! A terminal attempt passes its run id to Claude Code as `--session-id`
//! (`terminal_command::arguments`); a managed attempt records the id Claude
//! reported as `provider_thread_id`. Either way GitPulse holds the id, but
//! holding an id is not evidence of a conversation: attempts launched before
//! the id was passed, or ones Claude never got as far as saving, have none.
//! So the answer is decided by looking for the transcript Claude Code writes,
//! and an attempt is offered for resumption only when that file is there.
//!
//! Read-only. Nothing here starts a process; the renderer opens an ordinary
//! Claude Code tab with `--resume <id>` in the attempt's checkout.

use super::{query, terminal_command::is_canonical_uuid, WorkbenchError, WorkbenchState};
use notify::{Event as NotifyEvent, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// How many of Claude Code's per-project directories one answer will look in.
/// One per checkout it has ever run in; a host past this is answered "could
/// not check", never "no conversation".
const MAX_PROJECTS: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id: String,
}

/// What the transcript search found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Transcript {
    Found,
    Absent,
    Unknown(String),
}

/// The decision, with the filesystem injected so every branch is drivable.
pub(super) fn judge(
    run: &Value,
    checkout_exists: bool,
    transcript: impl FnOnce(&str) -> Transcript,
) -> Value {
    let refuse = |reason: &str| json!({"ok":true,"resumable":false,"reason":reason});
    let provider = run["provider"].as_str().unwrap_or_default();
    if provider != "claude" && provider != "agy" {
        return refuse(
            "Only a Claude Code or Antigravity conversation can be resumed from Waylode.",
        );
    }
    let state = run["state"].as_str().unwrap_or_default();
    if matches!(state, "prepared" | "starting" | "running" | "unresolved") {
        return refuse("The attempt has not ended; open its terminal instead.");
    }
    // A managed attempt's start is the thread id below; a terminal attempt's
    // is the process GitPulse recorded.
    if run["kind"] != "managed" && run["started_at"].is_null() && run["process_id"].is_null() {
        return refuse("The agent never started, so there is no conversation.");
    }
    let session = match run["kind"].as_str() {
        Some("managed") => run["provider_thread_id"].as_str(),
        _ => run["provider_thread_id"]
            .as_str()
            .filter(|id| is_canonical_uuid(id))
            .or_else(|| run["id"].as_str()),
    }
    .filter(|id| is_canonical_uuid(id));
    let (found_reason, absent_reason, session_missing_reason) = if provider == "agy" {
        (
            "Antigravity saved this conversation.",
            "Antigravity has no saved conversation for this attempt.",
            "This attempt has no Antigravity session id to resume.",
        )
    } else {
        (
            "Claude Code saved this conversation.",
            "Claude Code has no saved conversation for this attempt.",
            "This attempt has no Claude Code session id to resume.",
        )
    };
    let Some(session) = session else {
        return refuse(session_missing_reason);
    };
    if !checkout_exists {
        return refuse("The checkout this conversation ran in no longer exists.");
    }
    match transcript(session) {
        Transcript::Found => json!({
            "ok": true,
            "resumable": true,
            "session_id": session,
            "provider": provider,
            "cwd": run["cwd"],
            "permission_mode": run["permission_mode"],
            "reason": found_reason,
        }),
        Transcript::Absent => refuse(absent_reason),
        Transcript::Unknown(why) => json!({
            "ok": true,
            "resumable": false,
            "reason": format!("Could not check for a saved conversation: {why}"),
        }),
    }
}

/// Claude Code's default configuration directory (`CLAUDE_CONFIG_DIR`, else
/// `~/.claude`). Production resume checks must use [`claude_config_dirs`] +
/// [`search_claude_configs`] so `.claude-accounts/<seat>` transcripts are found.
#[cfg(test)]
pub(crate) fn claude_home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".claude"))
}

/// Waylode's user configuration directory (`WAYLODE_CONFIG_DIR`, or the
/// hermetic test config dir under `#[cfg(test)]`, else platform default).
pub(crate) fn waylode_config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("WAYLODE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    #[cfg(test)]
    {
        Some(crate::test_support::hermetic_config_dir())
    }
    #[cfg(not(test))]
    {
        crate::tool_config::default_config_dir()
    }
}

/// Directory storing per-session Antigravity multi-workspace mappings written
/// by hooks (`<waylode_config>/agy-workspaces`).
pub(crate) fn agy_workspaces_dir(waylode_config: &Path) -> PathBuf {
    waylode_config.join("agy-workspaces")
}

/// Canonical path `<waylode_config>/agy-workspaces/<uuid>.json` for
/// `session_id`, or `None` when `session_id` is not a canonical UUID.
pub(crate) fn agy_workspace_mapping_path(
    waylode_config: &Path,
    session_id: &str,
) -> Option<PathBuf> {
    let trimmed = session_id.trim();
    if !is_canonical_uuid(trimmed) {
        return None;
    }
    Some(agy_workspaces_dir(waylode_config).join(format!("{}.json", trimmed.to_ascii_lowercase())))
}

/// Per-session Antigravity workspace mapping written by hooks at
/// `<waylode_config>/agy-workspaces/<uuid>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct AgyWorkspaceMapping {
    #[serde(default)]
    pub session_id: String,
    #[serde(default, alias = "workspacePaths")]
    pub workspace_paths: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub proc_start_ns: Option<u64>,
    /// Creation identity of `pid`, recorded with `proc_start_ns` from one observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_identity: Option<String>,
    #[serde(default)]
    pub surface: Option<String>,
    #[serde(default)]
    pub updated_at_ms: Option<u64>,
}

/// Discovered Antigravity session metadata combined from
/// `<agy_home>/presence/*.lock`, `<agy_home>/brain/<uuid>/`,
/// `<agy_home>/conversations/<uuid>.{db,pb}`, and
/// `<waylode_config>/agy-workspaces/<uuid>.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredAntigravitySession {
    pub session_id: String,
    pub agy_home: Option<PathBuf>,
    pub presence_locked: bool,
    pub has_brain_dir: bool,
    pub has_transcript: bool,
    pub is_cli_home: bool,
    pub workspace_paths: Vec<String>,
    pub cwd: Option<String>,
    pub pid: Option<u32>,
    pub proc_start_ns: Option<u64>,
    pub proc_identity: Option<String>,
    pub surface: Option<String>,
    pub lock_mtime_ms: Option<u64>,
    pub updated_at_ms: Option<u64>,
}

/// A `<agy_home>/brain/<uuid>/` directory without an active lock or workspace
/// mapping, used only for unambiguous pre-hook/lockless process matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AntigravityBrainCandidate {
    pub session_id: String,
    pub agy_home: PathBuf,
    pub modified_ms: Option<u64>,
    pub is_cli_home: bool,
}

/// Bounded snapshot of Antigravity presence locks, brain directories, and
/// hook-written workspace mappings.
#[derive(Debug, Clone, Default)]
pub(crate) struct AntigravityDiscoverySnapshot {
    pub sessions: Vec<DiscoveredAntigravitySession>,
    pub brain_candidates: Vec<AntigravityBrainCandidate>,
    pub errors: Vec<String>,
    pub truncated: bool,
}

/// Probes whether a specific `<agy_home>/presence/<uuid>.lock` file is
/// actively `flock`-held by a live Antigravity CLI or IDE process.
pub(crate) fn is_presence_lock_held(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let Ok(file) = std::fs::File::open(path) else {
            return false;
        };
        // SAFETY: `file` is an open descriptor owned by this scope; if we
        // acquire `LOCK_EX | LOCK_NB` we unlock it immediately before closing.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            unsafe {
                let _ = libc::flock(file.as_raw_fd(), libc::LOCK_UN);
            }
            false
        } else {
            let err = std::io::Error::last_os_error();
            err.kind() == std::io::ErrorKind::WouldBlock
                || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

fn system_time_ms(ts: std::time::SystemTime) -> Option<u64> {
    ts.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
}

fn is_agy_cli_home(home: &Path) -> bool {
    home.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("antigravity-cli"))
}

fn read_agy_workspace_mapping(path: &Path) -> Result<AgyWorkspaceMapping, String> {
    use std::io::Read;
    const MAX_MAPPING_BYTES: u64 = 64 * 1024;
    let mut text = String::new();
    std::fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take(MAX_MAPPING_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() as u64 > MAX_MAPPING_BYTES {
        return Err("workspace mapping exceeds size limit".into());
    }
    serde_json::from_str::<AgyWorkspaceMapping>(&text).map_err(|e| e.to_string())
}

/// Discovers active and hook-mapped Antigravity sessions using live
/// [`antigravity_homes`] and [`waylode_config_dir`].
pub(crate) fn discover_antigravity_sessions() -> AntigravityDiscoverySnapshot {
    let homes = antigravity_homes();
    let config = waylode_config_dir();
    discover_antigravity_sessions_in(&homes, config.as_deref())
}

/// Discovers active and hook-mapped Antigravity sessions across explicit
/// `agy_homes` (`ANTIGRAVITY_HOME`, `~/.gemini/antigravity`,
/// `~/.gemini/antigravity-cli`, `~/.gemini/antigravity-ide`) and
/// `waylode_config` (`<waylode_config>/agy-workspaces/<uuid>.json`).
pub(crate) fn discover_antigravity_sessions_in(
    agy_homes: &[PathBuf],
    waylode_config: Option<&Path>,
) -> AntigravityDiscoverySnapshot {
    use std::collections::HashMap;

    const MAX_MAPPING_ENTRIES: usize = 1024;

    let mut out = AntigravityDiscoverySnapshot::default();
    let mut by_sid: HashMap<String, DiscoveredAntigravitySession> = HashMap::new();

    if let Some(cfg) = waylode_config {
        let dir = agy_workspaces_dir(cfg);
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                let mut paths = Vec::new();
                for entry in entries {
                    match entry {
                        Ok(e) => {
                            let p = e.path();
                            if p.extension().is_some_and(|ext| ext == "json") {
                                paths.push(p);
                            }
                        }
                        Err(err) => {
                            out.errors
                                .push(format!("cannot list {}: {err}", dir.display()));
                            break;
                        }
                    }
                }
                paths.sort();
                if paths.len() > MAX_MAPPING_ENTRIES {
                    out.truncated = true;
                    out.errors.push(format!(
                        "{} holds more than {MAX_MAPPING_ENTRIES} agy workspace mappings; truncated",
                        dir.display()
                    ));
                    paths.truncate(MAX_MAPPING_ENTRIES);
                }
                for path in paths {
                    let stem_sid = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(str::trim)
                        .filter(|s| is_canonical_uuid(s))
                        .map(|s| s.to_ascii_lowercase());
                    let Ok(mapping) = read_agy_workspace_mapping(&path) else {
                        continue;
                    };
                    let sid = if is_canonical_uuid(mapping.session_id.trim()) {
                        mapping.session_id.trim().to_ascii_lowercase()
                    } else if let Some(s) = stem_sid {
                        s
                    } else {
                        continue;
                    };
                    let mut workspace_paths = Vec::new();
                    for raw in mapping.workspace_paths {
                        let trimmed = raw.trim();
                        if !trimmed.is_empty()
                            && Path::new(trimmed).is_absolute()
                            && !workspace_paths.iter().any(|existing| existing == trimmed)
                        {
                            workspace_paths.push(trimmed.to_string());
                        }
                    }
                    let cwd = mapping
                        .cwd
                        .as_deref()
                        .map(str::trim)
                        .filter(|c| !c.is_empty() && Path::new(c).is_absolute())
                        .map(str::to_string);
                    if let Some(ref c) = cwd {
                        if !workspace_paths.iter().any(|existing| existing == c) {
                            workspace_paths.insert(0, c.clone());
                        }
                    }
                    let surface = mapping
                        .surface
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let mtime_ms = std::fs::metadata(&path)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(system_time_ms);
                    by_sid.insert(
                        sid.clone(),
                        DiscoveredAntigravitySession {
                            session_id: sid,
                            agy_home: None,
                            presence_locked: false,
                            has_brain_dir: false,
                            has_transcript: false,
                            is_cli_home: surface.as_deref() == Some("external_cli"),
                            workspace_paths,
                            cwd,
                            pid: mapping.pid.filter(|&p| p > 0),
                            proc_start_ns: mapping.proc_start_ns.filter(|&ns| ns > 0),
                            proc_identity: mapping.proc_identity.filter(|id| !id.is_empty()),
                            surface,
                            lock_mtime_ms: None,
                            updated_at_ms: mapping.updated_at_ms.or(mtime_ms),
                        },
                    );
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => out
                .errors
                .push(format!("cannot read {}: {err}", dir.display())),
        }
    }

    for home in agy_homes {
        let cli_home = is_agy_cli_home(home);
        let presence_dir = home.join("presence");
        match std::fs::read_dir(&presence_dir) {
            Ok(entries) => {
                let mut paths = Vec::new();
                for (seen, entry) in entries.enumerate() {
                    if seen >= MAX_PROJECTS {
                        out.truncated = true;
                        out.errors.push(format!(
                            "{} holds more than {MAX_PROJECTS} presence locks; truncated",
                            presence_dir.display()
                        ));
                        break;
                    }
                    let Ok(entry) = entry else { continue };
                    let p = entry.path();
                    if p.extension().is_some_and(|ext| ext == "lock") {
                        paths.push(p);
                    }
                }
                paths.sort();
                for path in paths {
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if !is_canonical_uuid(stem) {
                        continue;
                    }
                    let sid = stem.to_ascii_lowercase();
                    let locked = is_presence_lock_held(&path);
                    if !locked && !by_sid.contains_key(&sid) {
                        continue;
                    }
                    let mtime_ms = std::fs::metadata(&path)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(system_time_ms);
                    let entry =
                        by_sid
                            .entry(sid.clone())
                            .or_insert_with(|| DiscoveredAntigravitySession {
                                session_id: sid,
                                agy_home: Some(home.clone()),
                                presence_locked: false,
                                has_brain_dir: false,
                                has_transcript: false,
                                is_cli_home: cli_home,
                                workspace_paths: Vec::new(),
                                cwd: None,
                                pid: None,
                                proc_start_ns: None,
                                proc_identity: None,
                                surface: None,
                                lock_mtime_ms: None,
                                updated_at_ms: None,
                            });
                    if entry.agy_home.is_none() || (locked && !entry.presence_locked) {
                        entry.agy_home = Some(home.clone());
                        entry.is_cli_home = cli_home;
                    }
                    entry.presence_locked |= locked;
                    if locked && entry.lock_mtime_ms.is_none() {
                        entry.lock_mtime_ms = mtime_ms;
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => out
                .errors
                .push(format!("cannot read {}: {err}", presence_dir.display())),
        }

        let brain_dir = home.join("brain");
        match std::fs::read_dir(&brain_dir) {
            Ok(entries) => {
                for (seen, entry) in entries.enumerate() {
                    if seen >= MAX_PROJECTS {
                        out.truncated = true;
                        break;
                    }
                    let Ok(entry) = entry else { continue };
                    let Ok(ft) = entry.file_type() else { continue };
                    if !ft.is_dir() {
                        continue;
                    }
                    let name = entry.file_name();
                    let Some(name_str) = name.to_str() else {
                        continue;
                    };
                    if !is_canonical_uuid(name_str) {
                        continue;
                    }
                    let sid = name_str.to_ascii_lowercase();
                    if let Some(existing) = by_sid.get_mut(&sid) {
                        existing.has_brain_dir = true;
                        if existing.agy_home.is_none() {
                            existing.agy_home = Some(home.clone());
                            existing.is_cli_home = cli_home;
                        }
                    } else {
                        let modified_ms = entry
                            .metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(system_time_ms);
                        out.brain_candidates.push(AntigravityBrainCandidate {
                            session_id: sid,
                            agy_home: home.clone(),
                            modified_ms,
                            is_cli_home: cli_home,
                        });
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => out
                .errors
                .push(format!("cannot read {}: {err}", brain_dir.display())),
        }
    }

    for session in by_sid.values_mut() {
        if let Some(ref home) = session.agy_home {
            if !session.has_brain_dir && home.join("brain").join(&session.session_id).is_dir() {
                session.has_brain_dir = true;
            }
            if matches!(
                search_antigravity(home, &session.session_id),
                Transcript::Found
            ) {
                session.has_transcript = true;
            }
        } else {
            for home in agy_homes {
                if home.join("brain").join(&session.session_id).is_dir() {
                    session.has_brain_dir = true;
                    session.agy_home = Some(home.clone());
                    session.is_cli_home = is_agy_cli_home(home);
                }
                if matches!(
                    search_antigravity(home, &session.session_id),
                    Transcript::Found
                ) {
                    session.has_transcript = true;
                    if session.agy_home.is_none() {
                        session.agy_home = Some(home.clone());
                        session.is_cli_home = is_agy_cli_home(home);
                    }
                }
                if session.has_brain_dir && session.has_transcript {
                    break;
                }
            }
        }
    }

    let mut sessions: Vec<DiscoveredAntigravitySession> = by_sid.into_values().collect();
    sessions.sort_by(|a, b| {
        b.presence_locked
            .cmp(&a.presence_locked)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| b.lock_mtime_ms.cmp(&a.lock_mtime_ms))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    out.brain_candidates.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    out.sessions = sessions;
    out
}

/// Antigravity configuration directories: `ANTIGRAVITY_HOME`, plus both the
/// IDE (`~/.gemini/antigravity`) and standalone CLI (`~/.gemini/antigravity-cli`)
/// homes under `HOME` / `USERPROFILE`.
pub(crate) fn antigravity_homes() -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let home = var("HOME")
        .or_else(|| var("USERPROFILE"))
        .map(PathBuf::from);
    antigravity_homes_in(var("ANTIGRAVITY_HOME").map(PathBuf::from), home.as_deref())
}

pub(crate) fn antigravity_homes_in(agy_home: Option<PathBuf>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = agy_home {
        candidates.push(explicit);
    }
    if let Some(home) = home {
        let gemini = home.join(".gemini");
        candidates.push(gemini.join("antigravity"));
        candidates.push(gemini.join("antigravity-cli"));
        candidates.push(gemini.join("antigravity-ide"));
    }
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for dir in candidates {
        let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !seen.contains(&key) {
            seen.push(key);
            out.push(dir);
        }
    }
    out
}

/// Every Claude Code configuration directory this account may be running
/// sessions under, and whether the list is known to be complete.
///
/// `CLAUDE_CONFIG_DIR` points one launch at one directory, and people with
/// several accounts keep one per account (`~/.claude-work`, `~/.claude-lab`,
/// or seat mappings in `~/.claude-accounts`). A reader that looked only at the
/// current process's directory counted 5 of 15 live sessions on a real machine
/// while reporting itself healthy, so the candidates are: `CLAUDE_CONFIG_DIR`,
/// `GITPULSE_CLAUDE_CONFIG_DIRS` (a PATH-style list for directories outside the
/// conventions), `~/.claude`, the XDG `claude` directory, every `~/.claude-*`
/// directory, and every seat target declared in `~/.claude-accounts`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClaudeConfigDirs {
    pub dirs: Vec<PathBuf>,
    /// Set when the home directory could not be listed for `~/.claude-*`:
    /// directories may exist that are not in `dirs`, so the list is not
    /// evidence of absence.
    pub error: Option<String>,
}

pub(crate) fn claude_config_dirs() -> ClaudeConfigDirs {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let home = var("HOME")
        .or_else(|| var("USERPROFILE"))
        .map(PathBuf::from);
    config_dirs_in(
        var("CLAUDE_CONFIG_DIR").map(PathBuf::from),
        var("GITPULSE_CLAUDE_CONFIG_DIRS"),
        var("XDG_CONFIG_HOME").map(PathBuf::from),
        home.as_deref(),
    )
}

/// [`claude_config_dirs`] with the environment as arguments.
pub(crate) fn config_dirs_in(
    config_dir: Option<PathBuf>,
    extra: Option<std::ffi::OsString>,
    xdg_config_home: Option<PathBuf>,
    home: Option<&Path>,
) -> ClaudeConfigDirs {
    /// More sibling directories than any person keeps; past it the list is
    /// reported incomplete rather than read without bound.
    const MAX_HOME_ENTRIES: usize = 4096;
    let mut out = ClaudeConfigDirs::default();
    let mut candidates: Vec<PathBuf> = Vec::new();
    candidates.extend(config_dir);
    if let Some(extra) = extra {
        candidates.extend(std::env::split_paths(&extra).filter(|p| !p.as_os_str().is_empty()));
    }
    if let Some(home) = home {
        candidates.push(home.join(".claude"));
        candidates.push(
            xdg_config_home
                .clone()
                .unwrap_or_else(|| home.join(".config"))
                .join("claude"),
        );
        match std::fs::read_dir(home) {
            Ok(entries) => {
                let mut siblings: Vec<PathBuf> = Vec::new();
                for (seen, entry) in entries.enumerate() {
                    if seen >= MAX_HOME_ENTRIES {
                        out.error = Some(format!(
                            "{} holds more than {MAX_HOME_ENTRIES} entries; some `.claude-*` directories may not be listed",
                            home.display()
                        ));
                        break;
                    }
                    let Ok(entry) = entry else { continue };
                    let name = entry.file_name();
                    if name.to_string_lossy().starts_with(".claude-")
                        && entry.file_type().is_ok_and(|t| t.is_dir())
                    {
                        siblings.push(entry.path());
                    }
                }
                siblings.sort();
                candidates.extend(siblings);
            }
            Err(error) => {
                out.error = Some(format!(
                    "cannot list {} for `.claude-*` config directories: {error}",
                    home.display()
                ));
            }
        }
        let accounts_path = home.join(".claude-accounts");
        if let Ok(contents) = std::fs::read_to_string(&accounts_path) {
            for raw_line in contents.lines().take(256) {
                let line = raw_line.split('#').next().unwrap_or("").trim();
                if line.is_empty() {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let Some(_seat) = parts.next() else { continue };
                let rest = parts.collect::<Vec<_>>().join(" ");
                let raw_dir = rest.trim().trim_matches('"').trim_matches('\'');
                if raw_dir.is_empty() {
                    continue;
                }
                let expanded = if let Some(stripped) = raw_dir.strip_prefix("~/") {
                    home.join(stripped)
                } else {
                    PathBuf::from(raw_dir)
                };
                if expanded.is_absolute() {
                    candidates.push(expanded);
                }
            }
        }
    } else if let Some(xdg) = xdg_config_home {
        candidates.push(xdg.join("claude"));
    }
    let mut seen: Vec<PathBuf> = Vec::new();
    for dir in candidates {
        let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !seen.contains(&key) {
            seen.push(key);
            out.dirs.push(dir);
        }
    }
    out
}

/// Outcome of locating a Claude Code conversation transcript (`<uuid>.jsonl`)
/// across [`ClaudeConfigDirs`], distinguishing whether it resides in `checkout`'s
/// own project directory or another checkout's project directory (relevant for
/// cross-worktree `--fork-session`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClaudeTranscriptLocation {
    Found {
        path: PathBuf,
        in_checkout_project: bool,
    },
    Absent,
    Unknown(String),
}

fn checkout_project_names(checkout: Option<&Path>) -> Vec<String> {
    let Some(co) = checkout else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let canon = co.canonicalize().unwrap_or_else(|_| co.to_path_buf());
    for candidate in [&canon, &co.to_path_buf()] {
        let encoded = claude_project_dir_name(candidate);
        if !encoded.is_empty() && !names.contains(&encoded) {
            names.push(encoded);
        }
    }
    names
}

/// Locates `<config_dir>/projects/<project>/<session>.jsonl` across `configs`.
/// When `checkout` is `Some`, prefers a transcript inside that checkout's
/// encoded project directory (`in_checkout_project: true`), falling back to
/// any sibling checkout's project directory (`in_checkout_project: false`) and
/// preserving `Unknown` if any store could not be read and no match was found.
pub(crate) fn locate_claude_transcript_in(
    configs: &ClaudeConfigDirs,
    session: &str,
    checkout: Option<&Path>,
) -> ClaudeTranscriptLocation {
    let want_projects = checkout_project_names(checkout);
    let name = format!("{session}.jsonl");
    let mut first_cross_checkout: Option<PathBuf> = None;
    let mut first_unknown: Option<String> = None;

    for dir in &configs.dirs {
        let projects = dir.join("projects");
        let entries = match std::fs::read_dir(&projects) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                if first_unknown.is_none() {
                    first_unknown = Some(error.to_string());
                }
                continue;
            }
        };
        for (seen, entry) in entries.enumerate() {
            if seen >= MAX_PROJECTS {
                if first_unknown.is_none() {
                    first_unknown = Some(format!(
                        "more than {MAX_PROJECTS} Claude Code project directories"
                    ));
                }
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    if first_unknown.is_none() {
                        first_unknown = Some(error.to_string());
                    }
                    break;
                }
            };
            let candidate = entry.path().join(&name);
            if candidate.is_file() {
                let in_checkout = checkout.is_none()
                    || entry
                        .file_name()
                        .to_str()
                        .is_some_and(|dir_name| want_projects.iter().any(|w| w == dir_name));
                if in_checkout {
                    return ClaudeTranscriptLocation::Found {
                        path: candidate,
                        in_checkout_project: true,
                    };
                }
                if first_cross_checkout.is_none() {
                    first_cross_checkout = Some(candidate);
                }
            }
        }
    }

    if let Some(path) = first_cross_checkout {
        return ClaudeTranscriptLocation::Found {
            path,
            in_checkout_project: false,
        };
    }
    if let Some(why) = first_unknown {
        return ClaudeTranscriptLocation::Unknown(why);
    }
    if let Some(err) = &configs.error {
        return ClaudeTranscriptLocation::Unknown(err.clone());
    }
    if configs.dirs.is_empty() {
        return ClaudeTranscriptLocation::Unknown(
            "no home directory to find Claude Code's in".into(),
        );
    }
    ClaudeTranscriptLocation::Absent
}

/// Looks for `<home>/projects/<any>/<session>.jsonl`.
#[cfg(test)]
pub(super) fn search(home: &Path, session: &str) -> Transcript {
    let single = ClaudeConfigDirs {
        dirs: vec![home.to_path_buf()],
        error: None,
    };
    match locate_claude_transcript_in(&single, session, None) {
        ClaudeTranscriptLocation::Found { .. } => Transcript::Found,
        ClaudeTranscriptLocation::Absent => Transcript::Absent,
        ClaudeTranscriptLocation::Unknown(why) => Transcript::Unknown(why),
    }
}

/// Looks for `<home>/conversations/<session>.db` or `<session>.pb` (standalone CLI).
pub(super) fn search_antigravity(home: &Path, session: &str) -> Transcript {
    let conv_dir = home.join("conversations");
    let mut first_unknown: Option<String> = None;
    for ext in ["db", "pb"] {
        let candidate = conv_dir.join(format!("{session}.{ext}"));
        match std::fs::metadata(&candidate) {
            Ok(meta) if meta.is_file() => {
                if meta.len() == 0 {
                    continue;
                }
                match std::fs::File::open(&candidate) {
                    Ok(_) => return Transcript::Found,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        if first_unknown.is_none() {
                            first_unknown = Some(err.to_string());
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                if first_unknown.is_none() {
                    first_unknown = Some(err.to_string());
                }
            }
        }
    }
    if let Some(why) = first_unknown {
        Transcript::Unknown(why)
    } else {
        Transcript::Absent
    }
}

pub(crate) fn search_antigravity_homes(homes: &[PathBuf], session: &str) -> Transcript {
    if homes.is_empty() {
        return Transcript::Unknown("no home directory to find Antigravity's in".into());
    }
    let mut first_unknown: Option<String> = None;
    for home in homes {
        match search_antigravity(home, session) {
            Transcript::Found => return Transcript::Found,
            Transcript::Absent => {}
            Transcript::Unknown(why) => {
                if first_unknown.is_none() {
                    first_unknown = Some(why);
                }
            }
        }
    }
    if let Some(why) = first_unknown {
        Transcript::Unknown(why)
    } else {
        Transcript::Absent
    }
}

/// Most ids one [`transcripts`] call answers: an incident's whole list
/// (`MAX_INCIDENT_SESSIONS` in the renderer's `incident.ts`).
pub(crate) const MAX_TRANSCRIPT_QUERIES: usize = 512;

/// Whether Claude Code saved one hosted conversation, as
/// `cmd_terminal_conversations` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConversationTranscript {
    pub session_id: String,
    /// `found`, `absent` or `unknown`: a plain word rather than a serialized
    /// enum, because the renderer branches on it and holds it to its own union.
    pub transcript: String,
    /// Why it could not be checked, for `unknown`; `None` otherwise.
    pub reason: Option<String>,
}

/// Whether Claude Code saved each of these conversations: the same evidence
/// an attempt's "Resume conversation" is decided on (`search` in
/// `claude_home`), for the plain Claude tabs GitPulse hosts. Holding an id is
/// not evidence of a conversation: a session killed before its first message
/// has none. Read-only.
///
/// Every id must be a canonical session id; anything else is refused whole,
/// because it can only come from a caller that is not the renderer's own.
/// Searches every Claude Code configuration directory in `configs` (`~/.claude`,
/// `~/.config/claude`, `~/.claude-*`, `~/.claude-accounts`, `CLAUDE_CONFIG_DIR`,
/// `GITPULSE_CLAUDE_CONFIG_DIRS`), preserving `Transcript::Unknown` whenever a
/// directory could not be read or the config-directory list itself is incomplete or empty.
pub(crate) fn search_claude_configs(configs: &ClaudeConfigDirs, session: &str) -> Transcript {
    match locate_claude_transcript_in(configs, session, None) {
        ClaudeTranscriptLocation::Found { .. } => Transcript::Found,
        ClaudeTranscriptLocation::Absent => Transcript::Absent,
        ClaudeTranscriptLocation::Unknown(why) => Transcript::Unknown(why),
    }
}

pub(crate) fn transcripts(session_ids: &[String]) -> Result<Vec<ConversationTranscript>, String> {
    if session_ids.len() > MAX_TRANSCRIPT_QUERIES {
        return Err(format!(
            "At most {MAX_TRANSCRIPT_QUERIES} conversations can be checked at once."
        ));
    }
    if let Some(bad) = session_ids.iter().find(|id| !is_canonical_uuid(id)) {
        let shown: String = bad.chars().take(64).collect();
        return Err(format!("{shown:?} is not a valid session id."));
    }
    if session_ids.is_empty() {
        return Ok(Vec::new());
    }
    transcripts_with_index(global_transcript_index(), session_ids)
}

/// Resolves transcript presence for `session_ids` using `index` without
/// scanning project directories when `index`'s filesystem watcher is healthy.
pub(crate) fn transcripts_with_index(
    index: &TranscriptIndex,
    session_ids: &[String],
) -> Result<Vec<ConversationTranscript>, String> {
    if session_ids.len() > MAX_TRANSCRIPT_QUERIES {
        return Err(format!(
            "At most {MAX_TRANSCRIPT_QUERIES} conversations can be checked at once."
        ));
    }
    if let Some(bad) = session_ids.iter().find(|id| !is_canonical_uuid(id)) {
        let shown: String = bad.chars().take(64).collect();
        return Err(format!("{shown:?} is not a valid session id."));
    }
    if session_ids.is_empty() {
        return Ok(Vec::new());
    }
    let snap = index.snapshot();
    if !snap.degraded {
        return Ok(session_ids
            .iter()
            .map(|session| {
                let claude_res = snap.lookup_claude_transcript(session);
                let found = match claude_res {
                    Transcript::Found => Transcript::Found,
                    _ if !snap.has_antigravity_homes => claude_res,
                    _ => match snap.lookup_antigravity(session) {
                        Transcript::Found => Transcript::Found,
                        Transcript::Absent => claude_res,
                        agy_unknown @ Transcript::Unknown(_) => {
                            if matches!(claude_res, Transcript::Absent) {
                                agy_unknown
                            } else {
                                claude_res
                            }
                        }
                    },
                };
                answer(session, found)
            })
            .collect());
    }
    // Degraded watcher fallback: probe directories on demand, preserving
    // `Transcript::Unknown` whenever a watched store cannot be read.
    let configs = (index.inner.roots.claude_dirs)();
    let agy_homes = (index.inner.roots.antigravity_homes)();
    Ok(session_ids
        .iter()
        .map(|session| {
            let claude_res = locate_claude_transcript_in_counted(
                &configs,
                session,
                None,
                &index.inner.read_dir_count,
            );
            let claude_res = match claude_res {
                ClaudeTranscriptLocation::Found { .. } => Transcript::Found,
                ClaudeTranscriptLocation::Absent => Transcript::Absent,
                ClaudeTranscriptLocation::Unknown(why) => Transcript::Unknown(why),
            };
            let found = match claude_res {
                Transcript::Found => Transcript::Found,
                _ if agy_homes.is_empty() => claude_res,
                _ => match search_antigravity_homes(&agy_homes, session) {
                    Transcript::Found => Transcript::Found,
                    Transcript::Absent => claude_res,
                    agy_unknown @ Transcript::Unknown(_) => {
                        if matches!(claude_res, Transcript::Absent) {
                            agy_unknown
                        } else {
                            claude_res
                        }
                    }
                },
            };
            answer(session, found)
        })
        .collect())
}

/// Upper bound on top-level filesystem watch registrations held by one
/// [`TranscriptIndex`]. Exceeding it degrades cleanly to on-demand probing
/// rather than exhausting OS watch descriptors.
const MAX_WATCH_ROOTS: usize = 128;

/// Quiet window before running a full resync after watcher queue overflow or
/// `$HOME/.claude-accounts` changes.
const RESYNC_DEBOUNCE: Duration = Duration::from_millis(150);

/// Immutable point-in-time snapshot of all indexed Claude Code and Antigravity
/// transcripts. Served lock-free on terminal lifecycle hot paths.
#[derive(Debug, Clone, Default)]
pub(crate) struct TranscriptIndexSnapshot {
    /// Canonical lowercase session UUID -> `(project_dir_name, file_path)`.
    claude: HashMap<String, Vec<(String, PathBuf)>>,
    /// Canonical lowercase session UUID -> non-empty readable `.db`/`.pb` paths.
    antigravity: HashMap<String, Vec<PathBuf>>,
    /// Error from Claude config dir discovery or `projects` scan (including
    /// `> MAX_PROJECTS`). Returned as `Transcript::Unknown` on cache miss.
    claude_error: Option<String>,
    /// Whether at least one Claude config directory was discovered.
    has_claude_dirs: bool,
    /// Error from Antigravity `conversations` scan. Returned as
    /// `Transcript::Unknown` on cache miss.
    antigravity_error: Option<String>,
    /// Whether at least one Antigravity home directory was discovered.
    has_antigravity_homes: bool,
    /// Monotonic generation bumped whenever the indexed transcript set changes.
    pub(crate) generation: u64,
    /// True when the OS filesystem watcher could not be initialized, hit watch
    /// limits, or reported an unrecoverable watch error. Callers fall back to
    /// on-demand probing while degraded.
    pub(crate) degraded: bool,
    /// Diagnostic reason when `degraded` is true.
    pub(crate) degraded_reason: Option<String>,
}

impl TranscriptIndexSnapshot {
    pub(crate) fn lookup_claude(
        &self,
        session: &str,
        checkout: Option<&Path>,
    ) -> ClaudeTranscriptLocation {
        let key = session.trim().to_ascii_lowercase();
        if let Some(entries) = self.claude.get(&key) {
            if !entries.is_empty() {
                if checkout.is_none() {
                    return ClaudeTranscriptLocation::Found {
                        path: entries[0].1.clone(),
                        in_checkout_project: true,
                    };
                }
                let want_projects = checkout_project_names(checkout);
                if let Some((_, path)) = entries
                    .iter()
                    .find(|(dir_name, _)| want_projects.iter().any(|w| w == dir_name))
                {
                    return ClaudeTranscriptLocation::Found {
                        path: path.clone(),
                        in_checkout_project: true,
                    };
                }
                return ClaudeTranscriptLocation::Found {
                    path: entries[0].1.clone(),
                    in_checkout_project: false,
                };
            }
        }
        if let Some(err) = &self.claude_error {
            return ClaudeTranscriptLocation::Unknown(err.clone());
        }
        if !self.has_claude_dirs {
            return ClaudeTranscriptLocation::Unknown(
                "no home directory to find Claude Code's in".into(),
            );
        }
        ClaudeTranscriptLocation::Absent
    }

    pub(crate) fn lookup_claude_transcript(&self, session: &str) -> Transcript {
        match self.lookup_claude(session, None) {
            ClaudeTranscriptLocation::Found { .. } => Transcript::Found,
            ClaudeTranscriptLocation::Absent => Transcript::Absent,
            ClaudeTranscriptLocation::Unknown(why) => Transcript::Unknown(why),
        }
    }

    pub(crate) fn lookup_antigravity(&self, session: &str) -> Transcript {
        let key = session.trim().to_ascii_lowercase();
        if self
            .antigravity
            .get(&key)
            .is_some_and(|paths| !paths.is_empty())
        {
            return Transcript::Found;
        }
        if let Some(err) = &self.antigravity_error {
            return Transcript::Unknown(err.clone());
        }
        if !self.has_antigravity_homes {
            return Transcript::Unknown("no home directory to find Antigravity's in".into());
        }
        Transcript::Absent
    }

    pub(crate) fn lookup_provider(&self, provider: &str, session: &str) -> Transcript {
        if provider == "agy" || provider == "antigravity" {
            self.lookup_antigravity(session)
        } else {
            self.lookup_claude_transcript(session)
        }
    }
}

/// Directory discovery callbacks for [`TranscriptIndex`], injected in tests and
/// bound to process environment in production.
pub(crate) struct TranscriptIndexRoots {
    pub(crate) claude_dirs: Arc<dyn Fn() -> ClaudeConfigDirs + Send + Sync>,
    pub(crate) antigravity_homes: Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>,
    pub(crate) home_dir: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
}

impl TranscriptIndexRoots {
    pub(crate) fn system() -> Self {
        Self {
            claude_dirs: Arc::new(claude_config_dirs),
            antigravity_homes: Arc::new(antigravity_homes),
            home_dir: Arc::new(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
                    .map(PathBuf::from)
            }),
        }
    }
}

#[derive(Debug, Default, Clone)]
struct WatchedRoots {
    /// Both raw and canonicalized `<config_dir>/projects` directories.
    claude_projects: Vec<PathBuf>,
    /// Both raw and canonicalized `<config_dir>` directories.
    claude_configs: Vec<PathBuf>,
    /// Both raw and canonicalized `<agy_home>/conversations` directories.
    agy_conversations: Vec<PathBuf>,
    /// Both raw and canonicalized `<agy_home>` directories.
    agy_homes: Vec<PathBuf>,
    /// Both raw and canonicalized `$HOME` directories (for `.claude-accounts` / `.claude-*`).
    home_dirs: Vec<PathBuf>,
}

impl WatchedRoots {
    fn from_discovery(
        configs: &ClaudeConfigDirs,
        agy_homes: &[PathBuf],
        home: Option<&Path>,
    ) -> Self {
        let mut out = Self::default();
        for dir in &configs.dirs {
            push_raw_and_canon(&mut out.claude_configs, dir);
            push_raw_and_canon(&mut out.claude_projects, &dir.join("projects"));
        }
        for home_dir in agy_homes {
            push_raw_and_canon(&mut out.agy_homes, home_dir);
            push_raw_and_canon(&mut out.agy_conversations, &home_dir.join("conversations"));
        }
        if let Some(h) = home {
            push_raw_and_canon(&mut out.home_dirs, h);
        }
        out
    }
}

fn push_raw_and_canon(list: &mut Vec<PathBuf>, path: &Path) {
    if !list.iter().any(|p| p == path) {
        list.push(path.to_path_buf());
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        if !list.iter().any(|p| p == &canon) {
            list.push(canon);
        }
    }
}

enum WatcherMsg {
    Event(notify::Result<NotifyEvent>),
    Shutdown,
}

struct TranscriptIndexInner {
    snapshot: RwLock<Arc<TranscriptIndexSnapshot>>,
    watched_roots: RwLock<WatchedRoots>,
    listeners: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
    roots: TranscriptIndexRoots,
    read_dir_count: AtomicUsize,
    resync_count: AtomicUsize,
}

impl TranscriptIndexInner {
    fn notify_listeners(&self) {
        let listeners = {
            let guard = self
                .listeners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.clone()
        };
        for listener in listeners {
            listener();
        }
    }
}

/// Notify-driven in-memory index of Claude Code and Antigravity conversation
/// transcripts.
///
/// Performs one bounded initial scan of Claude Code config directories and
/// Antigravity homes, then keeps the in-memory map updated incrementally via
/// OS filesystem events (`notify`). When the watcher cannot be initialized,
/// hits OS watch limits, or watches an unsupported filesystem, the index marks
/// itself degraded and falls back to on-demand disk probing while preserving
/// `Transcript::Unknown` error semantics.
pub(crate) struct TranscriptIndex {
    inner: Arc<TranscriptIndexInner>,
    watcher: Arc<Mutex<Option<RecommendedWatcher>>>,
    msg_tx: mpsc::Sender<WatcherMsg>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl TranscriptIndex {
    /// Starts a live [`TranscriptIndex`] watching the process environment's
    /// Claude Code config directories and Antigravity homes.
    pub(crate) fn start() -> Self {
        Self::start_with(TranscriptIndexRoots::system(), true, RESYNC_DEBOUNCE)
    }

    /// Starts a [`TranscriptIndex`] with injected directory resolvers and
    /// configurable watcher initialization (used by tests to verify real
    /// filesystem events, simulated overflows, and watcher-failure degradation).
    pub(crate) fn start_with(
        roots: TranscriptIndexRoots,
        enable_watcher: bool,
        resync_debounce: Duration,
    ) -> Self {
        let read_dir_count = AtomicUsize::new(0);
        let (initial_snap, initial_watched, configs, agy_homes, home) =
            scan_all_roots(&roots, &read_dir_count, 1, false, None);

        let inner = Arc::new(TranscriptIndexInner {
            snapshot: RwLock::new(Arc::new(initial_snap)),
            watched_roots: RwLock::new(initial_watched),
            listeners: Mutex::new(Vec::new()),
            roots,
            read_dir_count,
            resync_count: AtomicUsize::new(1),
        });

        let (msg_tx, msg_rx) = mpsc::channel::<WatcherMsg>();
        let mut watch_degraded: Option<String> = None;
        let watcher = if enable_watcher {
            let tx_cb = msg_tx.clone();
            match notify::recommended_watcher(move |res| {
                let _ = tx_cb.send(WatcherMsg::Event(res));
            }) {
                Ok(mut w) => {
                    if let Err(err) =
                        register_watches(&mut w, &configs, &agy_homes, home.as_deref())
                    {
                        log::warn!(
                            target: "terminal",
                            "transcript index watcher degraded to on-demand probing: {err}"
                        );
                        watch_degraded = Some(err);
                        None
                    } else {
                        Some(w)
                    }
                }
                Err(err) => {
                    let msg = format!("transcript watcher init failed: {err}");
                    log::warn!(target: "terminal", "{msg}");
                    watch_degraded = Some(msg);
                    None
                }
            }
        } else {
            watch_degraded = Some("transcript watcher disabled".into());
            None
        };

        if let Some(reason) = watch_degraded {
            let mut snap_guard = inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut updated = (**snap_guard).clone();
            updated.degraded = true;
            updated.degraded_reason = Some(reason);
            *snap_guard = Arc::new(updated);
        }

        let watcher_holder = Arc::new(Mutex::new(watcher));
        let worker_inner = Arc::clone(&inner);
        let worker_watcher = Arc::clone(&watcher_holder);
        let worker = crate::supervisor::spawn_one_of_many(
            "transcript-index-watcher",
            "transcript index watcher",
            move || {
                run_transcript_index_loop(&worker_inner, &worker_watcher, msg_rx, resync_debounce);
            },
        )
        .ok();

        Self {
            inner,
            watcher: watcher_holder,
            msg_tx,
            worker: Mutex::new(worker),
        }
    }

    /// Returns the latest immutable index snapshot.
    pub(crate) fn snapshot(&self) -> Arc<TranscriptIndexSnapshot> {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether the filesystem watcher is degraded and callers should fall back
    /// to on-demand disk probing.
    #[cfg(test)]
    pub(crate) fn is_degraded(&self) -> bool {
        self.snapshot().degraded
    }

    /// Total `std::fs::read_dir` calls performed by this index (initial scan,
    /// resyncs, and any degraded on-demand fallback probes).
    #[cfg(test)]
    pub(crate) fn read_dir_count(&self) -> usize {
        self.inner.read_dir_count.load(Ordering::Acquire)
    }

    /// Total full scans/resyncs performed by this index.
    #[cfg(test)]
    pub(crate) fn resync_count(&self) -> usize {
        self.inner.resync_count.load(Ordering::Acquire)
    }

    /// Registers a non-blocking callback invoked whenever the indexed
    /// transcript set changes (e.g. to notify `SessionLedger`'s view dispatcher).
    pub(crate) fn subscribe(&self, listener: Arc<dyn Fn() + Send + Sync>) {
        let mut guard = self
            .inner
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push(listener);
    }

    /// Looks up a Claude Code transcript in memory when healthy, falling back
    /// to on-demand disk probing when degraded.
    #[cfg(test)]
    pub(crate) fn lookup_claude(
        &self,
        session: &str,
        checkout: Option<&Path>,
    ) -> ClaudeTranscriptLocation {
        let snap = self.snapshot();
        if !snap.degraded {
            return snap.lookup_claude(session, checkout);
        }
        let configs = (self.inner.roots.claude_dirs)();
        locate_claude_transcript_in_counted(&configs, session, checkout, &self.inner.read_dir_count)
    }

    /// Looks up an Antigravity transcript in memory when healthy, falling back
    /// to on-demand disk probing when degraded.
    #[cfg(test)]
    pub(crate) fn lookup_antigravity(&self, session: &str) -> Transcript {
        let snap = self.snapshot();
        if !snap.degraded {
            return snap.lookup_antigravity(session);
        }
        let homes = (self.inner.roots.antigravity_homes)();
        search_antigravity_homes(&homes, session)
    }

    /// Looks up a transcript for `provider` (`claude`, `agy`, `antigravity`)
    /// from the in-memory index when healthy, or on-demand when degraded.
    #[cfg(test)]
    pub(crate) fn lookup_provider(&self, provider: &str, session: &str) -> Transcript {
        if provider == "agy" || provider == "antigravity" {
            self.lookup_antigravity(session)
        } else {
            match self.lookup_claude(session, None) {
                ClaudeTranscriptLocation::Found { .. } => Transcript::Found,
                ClaudeTranscriptLocation::Absent => Transcript::Absent,
                ClaudeTranscriptLocation::Unknown(why) => Transcript::Unknown(why),
            }
        }
    }

    /// Explicit on-demand disk probe bypassing the cached snapshot (used by
    /// `check_reopen` when the watcher reports degraded state).
    pub(crate) fn probe_on_demand(&self, provider: &str, session: &str) -> Transcript {
        if provider == "agy" || provider == "antigravity" {
            let homes = (self.inner.roots.antigravity_homes)();
            search_antigravity_homes(&homes, session)
        } else {
            let configs = (self.inner.roots.claude_dirs)();
            match locate_claude_transcript_in_counted(
                &configs,
                session,
                None,
                &self.inner.read_dir_count,
            ) {
                ClaudeTranscriptLocation::Found { .. } => Transcript::Found,
                ClaudeTranscriptLocation::Absent => Transcript::Absent,
                ClaudeTranscriptLocation::Unknown(why) => Transcript::Unknown(why),
            }
        }
    }

    /// Simulates a watcher queue overflow error (tests).
    #[cfg(test)]
    pub(crate) fn inject_overflow(&self) {
        let _ = self
            .msg_tx
            .send(WatcherMsg::Event(Err(notify::Error::generic(
                "simulated watcher queue overflow",
            ))));
    }
}

impl Drop for TranscriptIndex {
    fn drop(&mut self) {
        if let Ok(mut w) = self.watcher.lock() {
            let _ = w.take();
        }
        let _ = self.msg_tx.send(WatcherMsg::Shutdown);
        if let Ok(mut handle) = self.worker.lock() {
            if let Some(h) = handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// Process-wide [`TranscriptIndex`] singleton shared by `SessionLedger::view`
/// and `conversation::transcripts`.
pub(crate) fn global_transcript_index() -> &'static Arc<TranscriptIndex> {
    static GLOBAL: OnceLock<Arc<TranscriptIndex>> = OnceLock::new();
    GLOBAL.get_or_init(|| Arc::new(TranscriptIndex::start()))
}

fn locate_claude_transcript_in_counted(
    configs: &ClaudeConfigDirs,
    session: &str,
    checkout: Option<&Path>,
    read_dir_count: &AtomicUsize,
) -> ClaudeTranscriptLocation {
    for dir in &configs.dirs {
        let projects = dir.join("projects");
        if projects.exists() {
            read_dir_count.fetch_add(1, Ordering::Relaxed);
        }
    }
    locate_claude_transcript_in(configs, session, checkout)
}

fn scan_all_roots(
    roots: &TranscriptIndexRoots,
    read_dir_count: &AtomicUsize,
    generation: u64,
    degraded: bool,
    degraded_reason: Option<String>,
) -> (
    TranscriptIndexSnapshot,
    WatchedRoots,
    ClaudeConfigDirs,
    Vec<PathBuf>,
    Option<PathBuf>,
) {
    let configs = (roots.claude_dirs)();
    let agy_homes = (roots.antigravity_homes)();
    let home = (roots.home_dir)();
    let watched = WatchedRoots::from_discovery(&configs, &agy_homes, home.as_deref());

    let mut claude: HashMap<String, Vec<(String, PathBuf)>> = HashMap::new();
    let mut claude_error = configs.error.clone();

    for dir in &configs.dirs {
        let projects = dir.join("projects");
        read_dir_count.fetch_add(1, Ordering::Relaxed);
        let entries = match std::fs::read_dir(&projects) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                if claude_error.is_none() {
                    claude_error = Some(error.to_string());
                }
                continue;
            }
        };
        for (seen, entry) in entries.enumerate() {
            if seen >= MAX_PROJECTS {
                if claude_error.is_none() {
                    claude_error = Some(format!(
                        "more than {MAX_PROJECTS} Claude Code project directories"
                    ));
                }
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    if claude_error.is_none() {
                        claude_error = Some(error.to_string());
                    }
                    break;
                }
            };
            let proj_path = entry.path();
            let Some(proj_name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            read_dir_count.fetch_add(1, Ordering::Relaxed);
            match std::fs::read_dir(&proj_path) {
                Ok(files) => {
                    for file in files {
                        let Ok(file) = file else { continue };
                        let fpath = file.path();
                        if let Some(sid) = claude_session_id_from_path(&fpath) {
                            if fpath.is_file() {
                                let list = claude.entry(sid).or_default();
                                if !list.iter().any(|(_, existing)| existing == &fpath) {
                                    list.push((proj_name.clone(), fpath));
                                }
                            }
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    if claude_error.is_none() {
                        claude_error = Some(error.to_string());
                    }
                }
            }
        }
    }

    let mut antigravity: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut antigravity_error: Option<String> = None;
    for agy_home in &agy_homes {
        let conv_dir = agy_home.join("conversations");
        read_dir_count.fetch_add(1, Ordering::Relaxed);
        let entries = match std::fs::read_dir(&conv_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                if antigravity_error.is_none() {
                    antigravity_error = Some(error.to_string());
                }
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    if antigravity_error.is_none() {
                        antigravity_error = Some(error.to_string());
                    }
                    continue;
                }
            };
            let fpath = entry.path();
            let Some(sid) = antigravity_session_id_from_path(&fpath) else {
                continue;
            };
            match check_antigravity_file(&fpath) {
                Ok(true) => {
                    let list = antigravity.entry(sid).or_default();
                    if !list.iter().any(|existing| existing == &fpath) {
                        list.push(fpath);
                    }
                }
                Ok(false) => {}
                Err(why) => {
                    if antigravity_error.is_none() {
                        antigravity_error = Some(why);
                    }
                }
            }
        }
    }

    let snap = TranscriptIndexSnapshot {
        claude,
        antigravity,
        claude_error,
        has_claude_dirs: !configs.dirs.is_empty(),
        antigravity_error,
        has_antigravity_homes: !agy_homes.is_empty(),
        generation,
        degraded,
        degraded_reason,
    };
    (snap, watched, configs, agy_homes, home)
}

fn claude_session_id_from_path(path: &Path) -> Option<String> {
    if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
        return None;
    }
    let stem = path.file_stem().and_then(|s| s.to_str())?;
    is_canonical_uuid(stem).then(|| stem.to_ascii_lowercase())
}

fn antigravity_session_id_from_path(path: &Path) -> Option<String> {
    let ext = path.extension().and_then(|e| e.to_str())?;
    if ext != "db" && ext != "pb" {
        return None;
    }
    let stem = path.file_stem().and_then(|s| s.to_str())?;
    is_canonical_uuid(stem).then(|| stem.to_ascii_lowercase())
}

fn check_antigravity_file(path: &Path) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {
            if meta.len() == 0 {
                return Ok(false);
            }
            match std::fs::File::open(path) {
                Ok(_) => Ok(true),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(err) => Err(err.to_string()),
            }
        }
        Ok(_) => Ok(false),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.to_string()),
    }
}

fn register_watches(
    watcher: &mut RecommendedWatcher,
    configs: &ClaudeConfigDirs,
    agy_homes: &[PathBuf],
    home: Option<&Path>,
) -> Result<(), String> {
    let mut watched_paths: HashSet<PathBuf> = HashSet::new();
    let mut add_watch = |path: &Path, mode: RecursiveMode| -> Result<(), String> {
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if !watched_paths.insert(key) {
            return Ok(());
        }
        if watched_paths.len() > MAX_WATCH_ROOTS {
            return Err(format!(
                "exceeded maximum transcript watch registrations ({MAX_WATCH_ROOTS})"
            ));
        }
        watcher
            .watch(path, mode)
            .map_err(|e| format!("watch {} failed: {e}", path.display()))
    };

    if let Some(h) = home {
        if h.is_dir() {
            add_watch(h, RecursiveMode::NonRecursive)?;
        }
    }
    for dir in &configs.dirs {
        let projects = dir.join("projects");
        if projects.is_dir() {
            add_watch(&projects, RecursiveMode::Recursive)?;
        } else if dir.is_dir() {
            add_watch(dir, RecursiveMode::NonRecursive)?;
        }
    }
    for agy_home in agy_homes {
        let conv = agy_home.join("conversations");
        if conv.is_dir() {
            add_watch(&conv, RecursiveMode::NonRecursive)?;
        } else if agy_home.is_dir() {
            add_watch(agy_home, RecursiveMode::NonRecursive)?;
        }
    }
    Ok(())
}

enum EventAction {
    NoChange,
    Updated,
    ScheduleResync,
}

fn run_transcript_index_loop(
    inner: &Arc<TranscriptIndexInner>,
    watcher_holder: &Arc<Mutex<Option<RecommendedWatcher>>>,
    rx: mpsc::Receiver<WatcherMsg>,
    resync_debounce: Duration,
) {
    let mut resync_deadline: Option<Instant> = None;
    loop {
        let msg = match resync_deadline {
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(m) => Some(m),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
        };

        match msg {
            Some(WatcherMsg::Shutdown) => break,
            Some(WatcherMsg::Event(Err(err))) => {
                log::warn!(
                    target: "terminal",
                    "transcript index watcher error (scheduling resync): {err}"
                );
                resync_deadline = Some(Instant::now() + resync_debounce);
            }
            Some(WatcherMsg::Event(Ok(event))) => {
                if event.need_rescan() {
                    resync_deadline = Some(Instant::now() + resync_debounce);
                    continue;
                }
                match apply_fs_event(inner, &event) {
                    EventAction::NoChange => {}
                    EventAction::Updated => inner.notify_listeners(),
                    EventAction::ScheduleResync => {
                        resync_deadline = Some(Instant::now() + resync_debounce);
                    }
                }
            }
            None => {
                // Debounce window elapsed: run full resync now.
                resync_deadline = None;
                perform_resync(inner, watcher_holder);
            }
        }
    }
}

fn perform_resync(
    inner: &Arc<TranscriptIndexInner>,
    watcher_holder: &Arc<Mutex<Option<RecommendedWatcher>>>,
) {
    let prev = inner
        .snapshot
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let (mut next_snap, next_watched, configs, agy_homes, home) = scan_all_roots(
        &inner.roots,
        &inner.read_dir_count,
        prev.generation.saturating_add(1),
        prev.degraded,
        prev.degraded_reason.clone(),
    );
    inner.resync_count.fetch_add(1, Ordering::AcqRel);

    if let Ok(mut w_guard) = watcher_holder.lock() {
        if let Some(ref mut w) = *w_guard {
            if let Err(err) = register_watches(w, &configs, &agy_homes, home.as_deref()) {
                log::warn!(
                    target: "terminal",
                    "transcript index watcher degraded during resync: {err}"
                );
                next_snap.degraded = true;
                next_snap.degraded_reason = Some(err);
                *w_guard = None;
            }
        }
    }

    let changed = prev.claude != next_snap.claude
        || prev.antigravity != next_snap.antigravity
        || prev.claude_error != next_snap.claude_error
        || prev.antigravity_error != next_snap.antigravity_error
        || prev.degraded != next_snap.degraded;
    if !changed {
        next_snap.generation = prev.generation;
    }

    *inner
        .watched_roots
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = next_watched;
    *inner
        .snapshot
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(next_snap);

    if changed {
        inner.notify_listeners();
    }
}

fn apply_fs_event(inner: &TranscriptIndexInner, event: &NotifyEvent) -> EventAction {
    if !matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_) | EventKind::Any
    ) {
        return EventAction::NoChange;
    }

    let watched = inner
        .watched_roots
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    // Check whether any path affects config-dir discovery or watched roots.
    for path in &event.paths {
        if is_resync_trigger_path(path, &watched) {
            return EventAction::ScheduleResync;
        }
    }

    let prev = inner
        .snapshot
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut next = (*prev).clone();
    let mut changed = false;

    for path in &event.paths {
        if let Some((proj_dir, sid)) = match_claude_transcript_path(path, &watched) {
            let exists = path.is_file();
            changed |= update_claude_entry(&mut next.claude, &sid, &proj_dir, path, exists);
            continue;
        }
        if is_claude_project_dir_path(path, &watched) {
            // A project subdirectory was removed or renamed.
            if !path.is_dir() {
                changed |= remove_claude_prefix(&mut next.claude, path);
            } else if matches!(event.kind, EventKind::Modify(_) | EventKind::Create(_)) {
                return EventAction::ScheduleResync;
            }
            continue;
        }
        if let Some(sid) = match_antigravity_transcript_path(path, &watched) {
            let exists = check_antigravity_file(path).unwrap_or(false);
            changed |= update_antigravity_entry(&mut next.antigravity, &sid, path, exists);
        }
    }

    if !changed {
        return EventAction::NoChange;
    }
    next.generation = prev.generation.saturating_add(1);
    *inner
        .snapshot
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(next);
    EventAction::Updated
}

fn is_resync_trigger_path(path: &Path, watched: &WatchedRoots) -> bool {
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) {
        if watched.home_dirs.iter().any(|h| h == parent)
            && (name == ".claude-accounts" || name == ".claude" || name.starts_with(".claude-"))
        {
            return true;
        }
        if name == "projects" && watched.claude_configs.iter().any(|c| c == parent) {
            return true;
        }
        if name == "conversations" && watched.agy_homes.iter().any(|h| h == parent) {
            return true;
        }
    }
    watched.claude_projects.iter().any(|p| p == path)
        || watched.agy_conversations.iter().any(|c| c == path)
}

fn match_claude_transcript_path(path: &Path, watched: &WatchedRoots) -> Option<(String, String)> {
    let sid = claude_session_id_from_path(path)?;
    for projects_root in &watched.claude_projects {
        if let Ok(rel) = path.strip_prefix(projects_root) {
            let mut comps = rel.components();
            let proj = comps.next()?.as_os_str().to_str()?.to_owned();
            let _file = comps.next()?;
            if comps.next().is_none() {
                return Some((proj, sid));
            }
        }
    }
    None
}

fn is_claude_project_dir_path(path: &Path, watched: &WatchedRoots) -> bool {
    for projects_root in &watched.claude_projects {
        if let Ok(rel) = path.strip_prefix(projects_root) {
            let mut comps = rel.components();
            if comps.next().is_some() && comps.next().is_none() {
                return true;
            }
        }
    }
    false
}

fn match_antigravity_transcript_path(path: &Path, watched: &WatchedRoots) -> Option<String> {
    let sid = antigravity_session_id_from_path(path)?;
    let parent = path.parent()?;
    if watched.agy_conversations.iter().any(|c| c == parent) {
        Some(sid)
    } else {
        None
    }
}

fn update_claude_entry(
    map: &mut HashMap<String, Vec<(String, PathBuf)>>,
    sid: &str,
    proj_dir: &str,
    path: &Path,
    exists: bool,
) -> bool {
    let canon = std::fs::canonicalize(path).ok();
    if exists {
        let list = map.entry(sid.to_owned()).or_default();
        let already = list.iter().any(|(_, existing)| {
            existing == path
                || canon
                    .as_ref()
                    .is_some_and(|c| std::fs::canonicalize(existing).ok().as_ref() == Some(c))
        });
        if already {
            return false;
        }
        list.push((proj_dir.to_owned(), path.to_path_buf()));
        true
    } else if let Some(list) = map.get_mut(sid) {
        let before = list.len();
        list.retain(|(pdir, existing)| {
            !(existing == path || (pdir == proj_dir && existing.file_name() == path.file_name()))
        });
        let removed = list.len() != before;
        if list.is_empty() {
            map.remove(sid);
        }
        removed
    } else {
        false
    }
}

fn remove_claude_prefix(
    map: &mut HashMap<String, Vec<(String, PathBuf)>>,
    dir_path: &Path,
) -> bool {
    let dir_name = dir_path.file_name().and_then(|n| n.to_str());
    let mut changed = false;
    map.retain(|_, list| {
        let before = list.len();
        list.retain(|(pdir, existing)| {
            !(existing.starts_with(dir_path) || dir_name.is_some_and(|name| pdir == name))
        });
        if list.len() != before {
            changed = true;
        }
        !list.is_empty()
    });
    changed
}

fn update_antigravity_entry(
    map: &mut HashMap<String, Vec<PathBuf>>,
    sid: &str,
    path: &Path,
    exists: bool,
) -> bool {
    if exists {
        let list = map.entry(sid.to_owned()).or_default();
        if list.iter().any(|existing| existing == path) {
            return false;
        }
        list.push(path.to_path_buf());
        true
    } else if let Some(list) = map.get_mut(sid) {
        let before = list.len();
        list.retain(|existing| !(existing == path || existing.file_name() == path.file_name()));
        let removed = list.len() != before;
        if list.is_empty() {
            map.remove(sid);
        }
        removed
    } else {
        false
    }
}

fn answer(session: &str, found: Transcript) -> ConversationTranscript {
    let (transcript, reason) = match found {
        Transcript::Found => ("found", None),
        Transcript::Absent => ("absent", None),
        Transcript::Unknown(why) => ("unknown", Some(why)),
    };
    ConversationTranscript {
        session_id: session.to_owned(),
        transcript: transcript.into(),
        reason,
    }
}

/// Checks whether `provider` exposes an on-disk transcript locator that can
/// prove a conversation exists before offering or running `--resume`.
pub fn has_transcript_locator(provider: &str) -> bool {
    matches!(provider.trim(), "claude" | "agy" | "antigravity")
}

/// Result of verifying whether a recorded session can be resumed right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderResumability {
    pub resumable: bool,
    pub reason: Option<String>,
}

/// Checks whether a session for `provider` (`claude`, `agy`, `codex`, `grok`,
/// `manvi`, `shell`, ...) with optional `session_id` and working directory
/// `cwd` can be resumed, using `probe` to inspect transcripts on disk.
pub(crate) fn check_session_resumability_with(
    provider: &str,
    session_id: Option<&str>,
    cwd: &Path,
    probe: impl FnOnce(&str, &str) -> Transcript,
) -> ProviderResumability {
    let provider = provider.trim();
    if provider.is_empty() || provider == "shell" {
        return ProviderResumability {
            resumable: false,
            reason: Some("not restorable".into()),
        };
    }
    if !has_transcript_locator(provider) {
        return ProviderResumability {
            resumable: false,
            reason: Some(format!(
                "Provider {provider} has no transcript locator; sessions cannot be resumed."
            )),
        };
    }
    let sid = session_id.map(str::trim).filter(|s| !s.is_empty());
    let Some(sid) = sid else {
        return ProviderResumability {
            resumable: false,
            reason: Some(format!(
                "No {provider} session id was recorded for this tab."
            )),
        };
    };
    if provider == "agy" && sid == super::terminal_command::AGY_CONTINUE_SENTINEL {
        if !cwd.is_dir() {
            return ProviderResumability {
                resumable: false,
                reason: Some(format!(
                    "Working directory no longer exists: {}",
                    cwd.display()
                )),
            };
        }
        return ProviderResumability {
            resumable: true,
            reason: None,
        };
    }
    if !is_canonical_uuid(sid) {
        return ProviderResumability {
            resumable: false,
            reason: Some(format!(
                "Recorded {provider} session id is not a canonical UUID."
            )),
        };
    }
    if !cwd.is_dir() {
        return ProviderResumability {
            resumable: false,
            reason: Some(format!(
                "Working directory no longer exists: {}",
                cwd.display()
            )),
        };
    }
    match probe(provider, sid) {
        Transcript::Found => ProviderResumability {
            resumable: true,
            reason: None,
        },
        Transcript::Absent => ProviderResumability {
            resumable: false,
            reason: Some(format!(
                "No saved {provider} transcript was found for session {sid}."
            )),
        },
        Transcript::Unknown(why) => ProviderResumability {
            resumable: false,
            reason: Some(format!("Could not verify saved conversation: {why}")),
        },
    }
}

/// Checks whether a recorded session is resumable using live transcript
/// discovery for `provider` (`claude` or `agy`).
pub fn check_session_resumability(
    provider: &str,
    session_id: Option<&str>,
    cwd: &Path,
) -> ProviderResumability {
    check_session_resumability_with(provider, session_id, cwd, |prov, sid| {
        if prov == "agy" || prov == "antigravity" {
            let homes = antigravity_homes();
            search_antigravity_homes(&homes, sid)
        } else {
            let configs = claude_config_dirs();
            search_claude_configs(&configs, sid)
        }
    })
}

/// Checks whether a saved transcript exists for `provider` and canonical UUID `session`.
pub(crate) fn has_saved_transcript(provider: &str, session: &str) -> bool {
    if !is_canonical_uuid(session) {
        return false;
    }
    if provider == "agy" || provider == "antigravity" {
        let homes = antigravity_homes();
        matches!(search_antigravity_homes(&homes, session), Transcript::Found)
    } else if provider == "claude" {
        let configs = claude_config_dirs();
        matches!(search_claude_configs(&configs, session), Transcript::Found)
    } else {
        false
    }
}

/// Claude Code's project directory name for `checkout`: every non-alphanumeric
/// character becomes `-` (so `/Users/a/repo_1` maps to `-Users-a-repo-1`).
pub fn claude_project_dir_name(checkout: &Path) -> String {
    checkout
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Finds the newest non-empty Claude Code transcript (`<uuid>.jsonl`) stored
/// for `checkout` across `dirs`. Returns `None` when none exists or is readable.
pub(crate) fn latest_claude_session_in(dirs: &ClaudeConfigDirs, checkout: &Path) -> Option<String> {
    let mut project_names = Vec::new();
    let canon = checkout
        .canonicalize()
        .unwrap_or_else(|_| checkout.to_path_buf());
    for path in [&canon, &checkout.to_path_buf()] {
        let encoded = claude_project_dir_name(path);
        if !encoded.is_empty() && !project_names.contains(&encoded) {
            project_names.push(encoded);
        }
    }

    let mut newest: Option<(std::time::SystemTime, String)> = None;
    for config_dir in &dirs.dirs {
        let projects_root = config_dir.join("projects");
        for name in &project_names {
            let dir = projects_root.join(name);
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for (seen, entry) in entries.enumerate() {
                if seen >= MAX_PROJECTS {
                    break;
                }
                let Ok(entry) = entry else { continue };
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !is_canonical_uuid(stem) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() || meta.len() == 0 {
                    continue;
                }
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                let sid = stem.to_ascii_lowercase();
                let replace = match &newest {
                    None => true,
                    Some((prev_time, prev_sid)) => {
                        modified > *prev_time || (modified == *prev_time && sid > *prev_sid)
                    }
                };
                if replace {
                    newest = Some((modified, sid));
                }
            }
        }
    }
    newest.map(|(_, sid)| sid)
}

/// Finds the newest saved Claude Code session id for `checkout` in the default
/// Claude config directories (`CLAUDE_CONFIG_DIR` / `~/.claude`).
pub fn latest_claude_session_for_checkout(checkout: &Path) -> Option<String> {
    let dirs = claude_config_dirs();
    latest_claude_session_in(&dirs, checkout)
}

/// Verifies `session_id` does not already have a saved Claude Code transcript
/// in `dirs`. Forking into an existing `--session-id` fails in Claude Code 2.1.325
/// with `"Session ID ... is already in use."`, so callers fail closed here.
pub(crate) fn verify_unused_claude_session_in(
    dirs: &ClaudeConfigDirs,
    session_id: &str,
) -> Result<(), String> {
    if !is_canonical_uuid(session_id) {
        return Err(format!(
            "Claude Code session_id must be a canonical UUID, got {session_id:?}."
        ));
    }
    match search_claude_configs(dirs, session_id) {
        Transcript::Absent => Ok(()),
        Transcript::Found => Err(format!(
            "Session ID {session_id} already has a saved Claude Code transcript and cannot be used for a forked session."
        )),
        Transcript::Unknown(why) => Err(format!(
            "Could not verify that session ID {session_id} is unused: {why}"
        )),
    }
}

/// Live-config wrapper around [`verify_unused_claude_session_in`].
pub fn verify_unused_claude_session(session_id: &str) -> Result<(), String> {
    let dirs = claude_config_dirs();
    verify_unused_claude_session_in(&dirs, session_id)
}

pub(super) fn find(state: &WorkbenchState, input: &str) -> Result<Value, WorkbenchError> {
    if input.len() > 1024 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "A conversation request exceeds 1 KiB.",
        ));
    }
    let request: Request = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    if request.id.is_empty() || request.id.len() > 128 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Select a saved attempt.",
        ));
    }
    let response = state
        .with_store(|store| query(store, "runs.get", &json!({"id": request.id}).to_string()))?;
    let mut run = response["item"].clone();
    let checkout_exists = run["cwd"]
        .as_str()
        .is_some_and(|cwd| Path::new(cwd).is_dir());
    let provider = run["provider"].as_str().unwrap_or("claude").to_owned();
    if run["provider_thread_id"].as_str().is_none() && checkout_exists {
        if let Some(cwd) = run["cwd"].as_str() {
            if let Some(peer_sid) =
                crate::engine::agent_bus::peer_session_id_for_run(cwd, &request.id)
            {
                run["provider_thread_id"] = json!(peer_sid);
            }
        }
    }
    Ok(judge(&run, checkout_exists, |session| {
        if provider == "agy" {
            let homes = antigravity_homes();
            search_antigravity_homes(&homes, session)
        } else {
            let configs = claude_config_dirs();
            search_claude_configs(&configs, session)
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        answer, antigravity_homes_in, config_dirs_in, judge, search, transcripts,
        transcripts_with_index, Transcript, TranscriptIndex, TranscriptIndexRoots,
        MAX_TRANSCRIPT_QUERIES,
    };
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const ID: &str = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";
    const THREAD: &str = "0b7d4e2a-91c3-4f6e-8a2d-5c4b3a291e70";

    fn ended() -> serde_json::Value {
        json!({
            "id": ID, "kind": "external_terminal", "provider": "claude",
            "state": "exited", "cwd": "/checkout", "permission_mode": "inspect",
            "started_at": 1, "process_id": 42,
        })
    }

    #[test]
    fn an_ended_claude_attempt_with_a_saved_transcript_resumes_in_its_own_mode() {
        let mut asked = None;
        let answer = judge(&ended(), true, |session| {
            asked = Some(session.to_owned());
            Transcript::Found
        });
        assert_eq!(asked.as_deref(), Some(ID));
        assert_eq!(answer["resumable"], true);
        assert_eq!(answer["session_id"], ID);
        assert_eq!(answer["cwd"], "/checkout");
        // An inspect-only attempt must not come back with more authority.
        assert_eq!(answer["permission_mode"], "inspect");
    }

    #[test]
    fn a_managed_attempt_resumes_by_the_thread_claude_reported_not_the_run_id() {
        let mut run = ended();
        run["kind"] = json!("managed");
        run["provider_thread_id"] = json!(THREAD);
        let answer = judge(&run, true, |session| {
            assert_eq!(session, THREAD);
            Transcript::Found
        });
        assert_eq!(answer["session_id"], THREAD);
    }

    #[test]
    fn nothing_is_offered_without_evidence_of_a_conversation() {
        let never = |_: &str| -> Transcript { panic!("must not look") };
        let cases: Vec<(serde_json::Value, bool)> = vec![
            (json!({"provider": "codex"}), true),
            (json!({"state": "running"}), true),
            (json!({"state": "unresolved"}), true),
            (json!({"started_at": null, "process_id": null}), true),
            (json!({"id": "run-1"}), true),
            (json!({}), false),
        ];
        for (patch, exists) in cases {
            let mut run = ended();
            for (key, value) in patch.as_object().unwrap() {
                run[key] = value.clone();
            }
            let answer = judge(&run, exists, never);
            assert_eq!(answer["resumable"], false, "{patch}");
            assert!(answer["reason"].as_str().unwrap().len() > 10, "{patch}");
            assert!(answer.get("session_id").is_none(), "{patch}");
        }
        // A managed attempt with no thread id is not resumed by its run id.
        let mut managed = ended();
        managed["kind"] = json!("managed");
        assert_eq!(judge(&managed, true, never)["resumable"], false);

        assert_eq!(
            judge(&ended(), true, |_| Transcript::Absent)["resumable"],
            false
        );
        // A search that could not run says so; it is not "no conversation".
        let unknown = judge(&ended(), true, |_| Transcript::Unknown("denied".into()));
        assert_eq!(unknown["resumable"], false);
        assert!(unknown["reason"]
            .as_str()
            .unwrap()
            .starts_with("Could not check"));
    }

    #[test]
    fn the_transcript_is_found_in_whichever_project_directory_holds_it() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(search(home.path(), ID), Transcript::Absent);
        let projects = home.path().join("projects");
        for project in ["-Users-a-one", "-Users-a-two"] {
            std::fs::create_dir_all(projects.join(project)).unwrap();
        }
        std::fs::write(
            projects
                .join("-Users-a-one")
                .join(format!("{THREAD}.jsonl")),
            "{}",
        )
        .unwrap();
        assert_eq!(search(home.path(), ID), Transcript::Absent);
        std::fs::write(
            projects.join("-Users-a-two").join(format!("{ID}.jsonl")),
            "{}",
        )
        .unwrap();
        assert_eq!(search(home.path(), ID), Transcript::Found);
        // A directory of that name is not a transcript.
        std::fs::create_dir_all(
            projects
                .join("-Users-a-one")
                .join(format!("{THREAD}x.jsonl")),
        )
        .unwrap();
        assert_eq!(
            search(home.path(), &format!("{THREAD}x")),
            Transcript::Absent
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_store_is_unknown_not_absent() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let projects = home.path().join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::set_permissions(&projects, std::fs::Permissions::from_mode(0o000)).unwrap();
        let found = search(home.path(), ID);
        std::fs::set_permissions(&projects, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(found, Transcript::Unknown(_)), "{found:?}");
    }

    /// The hosted-tab answer is the attempt's evidence in three words, and
    /// only a canonical id, in a bounded list, is ever looked for.
    #[test]
    fn a_hosted_conversation_is_answered_found_absent_or_unknown_and_bad_ids_are_refused() {
        assert_eq!(
            answer(ID, Transcript::Found),
            super::ConversationTranscript {
                session_id: ID.into(),
                transcript: "found".into(),
                reason: None
            }
        );
        assert_eq!(answer(ID, Transcript::Absent).transcript, "absent");
        let unknown = answer(ID, Transcript::Unknown("denied".into()));
        assert_eq!(unknown.transcript, "unknown");
        assert_eq!(unknown.reason.as_deref(), Some("denied"));

        for bad in [
            "",
            "../../etc/passwd",
            "6F1C2A7E-0D4B-4C1E-9A55-3B0E8F2D9C11x",
            "not-a-uuid",
        ] {
            assert!(transcripts(&[ID.into(), bad.into()]).is_err(), "{bad:?}");
        }
        assert!(transcripts(&vec![ID.to_string(); MAX_TRANSCRIPT_QUERIES + 1]).is_err());
        assert!(transcripts(&[]).unwrap().is_empty());
    }

    #[test]
    fn an_ended_agy_attempt_with_a_saved_transcript_resumes_in_its_own_mode() {
        let mut run = ended();
        run["provider"] = json!("agy");
        let mut asked = None;
        let answer = judge(&run, true, |session| {
            asked = Some(session.to_owned());
            Transcript::Found
        });
        assert_eq!(asked.as_deref(), Some(ID));
        assert_eq!(answer["resumable"], true);
        assert_eq!(answer["session_id"], ID);
        assert_eq!(answer["provider"], "agy");
        assert_eq!(answer["cwd"], "/checkout");
        assert_eq!(answer["permission_mode"], "inspect");
        assert_eq!(answer["reason"], "Antigravity saved this conversation.");
    }

    #[test]
    fn antigravity_transcript_is_found_when_db_file_exists() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            super::search_antigravity(home.path(), ID),
            Transcript::Absent
        );
        let conv_dir = home.path().join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();
        assert_eq!(
            super::search_antigravity(home.path(), ID),
            Transcript::Absent
        );

        // 0-byte file must be treated as Absent
        let db_file = conv_dir.join(format!("{ID}.db"));
        std::fs::write(&db_file, b"").unwrap();
        assert_eq!(
            super::search_antigravity(home.path(), ID),
            Transcript::Absent
        );

        // Valid non-empty file is Found
        std::fs::write(&db_file, b"SQLite format 3\0").unwrap();
        assert_eq!(
            super::search_antigravity(home.path(), ID),
            Transcript::Found
        );

        // Unreadable file reports Unknown error
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&db_file, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert!(matches!(
                super::search_antigravity(home.path(), ID),
                Transcript::Unknown(_)
            ));
            std::fs::set_permissions(&db_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
    }

    #[test]
    fn multi_account_claude_config_dirs_finds_transcripts_in_sibling_profiles_and_preserves_unknown(
    ) {
        let home = tempfile::tempdir().unwrap();
        let sibling = home.path().join(".claude-work");
        let proj = sibling.join("projects").join("-Users-a-repo");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join(format!("{ID}.jsonl")), b"{}\n").unwrap();

        let configs = super::config_dirs_in(None, None, None, Some(home.path()));
        assert_eq!(
            super::search_claude_configs(&configs, ID),
            Transcript::Found
        );
        assert_eq!(
            super::search_claude_configs(&configs, THREAD),
            Transcript::Absent
        );

        // Empty config directory set (no HOME/USERPROFILE) reports Unknown, never Absent.
        let empty = super::ClaudeConfigDirs::default();
        assert!(matches!(
            super::search_claude_configs(&empty, ID),
            Transcript::Unknown(_)
        ));

        // Partial home listing error reports Unknown when absent from listed dirs,
        // while still returning Found when a listed dir holds the transcript.
        let mut partial = configs.clone();
        partial.error = Some("home truncated".into());
        assert_eq!(
            super::search_claude_configs(&partial, ID),
            Transcript::Found
        );
        assert_eq!(
            super::search_claude_configs(&partial, THREAD),
            Transcript::Unknown("home truncated".into())
        );
    }

    #[test]
    fn claude_accounts_file_and_standalone_agy_cli_pb_transcripts_are_discovered() {
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("home");
        let external_seat = sandbox.path().join("seats").join("enterprise-seat");
        let proj = external_seat.join("projects").join("-Users-a-repo");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(proj.join(format!("{ID}.jsonl")), b"{}\n").unwrap();
        std::fs::write(
            home.join(".claude-accounts"),
            format!(
                "# seat mapping\nenterprise {}\nrelative ~/custom-seat\n",
                external_seat.display()
            ),
        )
        .unwrap();

        let configs = super::config_dirs_in(None, None, None, Some(&home));
        assert_eq!(
            super::search_claude_configs(&configs, ID),
            Transcript::Found
        );
        assert!(configs.dirs.contains(&home.join("custom-seat")));

        // Standalone Antigravity CLI stores `.pb` transcripts under `~/.gemini/antigravity-cli/conversations/`.
        let agy_cli_conv = home
            .join(".gemini")
            .join("antigravity-cli")
            .join("conversations");
        std::fs::create_dir_all(&agy_cli_conv).unwrap();
        let pb_file = agy_cli_conv.join(format!("{THREAD}.pb"));
        std::fs::write(&pb_file, b"").unwrap();
        let agy_homes = super::antigravity_homes_in(None, Some(&home));
        assert_eq!(
            super::search_antigravity_homes(&agy_homes, THREAD),
            Transcript::Absent
        );

        std::fs::write(&pb_file, b"\x0a\x04turn").unwrap();
        assert_eq!(
            super::search_antigravity_homes(&agy_homes, THREAD),
            Transcript::Found
        );
        assert!(agy_homes.contains(&home.join(".gemini").join("antigravity-ide")));

        // An external_terminal `agy` attempt bound via `runs.bind_thread` resumes by
        // its bound `provider_thread_id` rather than its run id.
        let mut agy_term = ended();
        agy_term["id"] = json!("run-agy-ext-1");
        agy_term["provider"] = json!("agy");
        agy_term["provider_thread_id"] = json!(THREAD);
        let resumed = judge(&agy_term, true, |session| {
            assert_eq!(session, THREAD);
            Transcript::Found
        });
        assert_eq!(resumed["resumable"], true);
        assert_eq!(resumed["session_id"], THREAD);
        assert_eq!(resumed["provider"], "agy");
    }

    #[test]
    fn provider_without_transcript_locator_and_shells_are_not_resumable_with_reasons() {
        let cwd = tempfile::tempdir().unwrap();
        for provider in ["codex", "grok", "manvi"] {
            let status =
                super::check_session_resumability_with(provider, Some(ID), cwd.path(), |_, _| {
                    unreachable!("locator should not be called")
                });
            assert!(!status.resumable, "{provider} must not be resumable");
            assert!(
                status
                    .reason
                    .as_deref()
                    .is_some_and(|r| r.contains("no transcript locator")),
                "{provider}: {:?}",
                status.reason
            );
        }

        let shell = super::check_session_resumability_with("shell", None, cwd.path(), |_, _| {
            unreachable!("shell should not query transcript")
        });
        assert!(!shell.resumable);
        assert_eq!(shell.reason.as_deref(), Some("not restorable"));

        let missing_dir = cwd.path().join("gone");
        let gone =
            super::check_session_resumability_with("claude", Some(ID), &missing_dir, |_, _| {
                Transcript::Found
            });
        assert!(!gone.resumable);
        assert!(gone
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("no longer exists")));

        let found =
            super::check_session_resumability_with("claude", Some(ID), cwd.path(), |prov, sid| {
                assert_eq!(prov, "claude");
                assert_eq!(sid, ID);
                Transcript::Found
            });
        assert!(found.resumable);
        assert_eq!(found.reason, None);
    }

    #[test]
    fn latest_claude_session_and_unused_session_check_work_against_project_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let config_dir = tmp.path().join("claude-cfg");
        let checkout = tmp.path().join("repo_wt");
        std::fs::create_dir_all(&checkout).unwrap();
        let canon = checkout.canonicalize().unwrap();
        let proj = config_dir
            .join("projects")
            .join(super::claude_project_dir_name(&canon));
        std::fs::create_dir_all(&proj).unwrap();

        let older = "11111111-1111-4111-8111-111111111111";
        let newer = "22222222-2222-4222-8222-222222222222";
        let empty = "33333333-3333-4333-8333-333333333333";
        let unused = "44444444-4444-4444-8444-444444444444";

        let older_path = proj.join(format!("{older}.jsonl"));
        let newer_path = proj.join(format!("{newer}.jsonl"));
        std::fs::write(&older_path, "{\"type\":\"user\"}\n").unwrap();
        std::fs::write(&newer_path, "{\"type\":\"user\"}\n").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&older_path)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
            .unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&newer_path)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2_000))
            .unwrap();
        std::fs::write(proj.join(format!("{empty}.jsonl")), "").unwrap();
        std::fs::write(proj.join("not-a-uuid.jsonl"), "{}").unwrap();

        let dirs = super::ClaudeConfigDirs {
            dirs: vec![config_dir],
            error: None,
        };
        assert_eq!(
            super::latest_claude_session_in(&dirs, &checkout).as_deref(),
            Some(newer)
        );
        assert!(super::verify_unused_claude_session_in(&dirs, unused).is_ok());
        assert!(super::verify_unused_claude_session_in(&dirs, older).is_err());

        let unreadable = super::ClaudeConfigDirs {
            dirs: vec![],
            error: Some("HOME missing".to_string()),
        };
        assert!(super::verify_unused_claude_session_in(&unreadable, unused).is_err());
    }

    #[test]
    fn locate_claude_transcript_distinguishes_same_checkout_from_cross_checkout_and_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_first = tmp.path().join("cfg-first");
        let dir_second = tmp.path().join("cfg-second");
        let src_wt = tmp.path().join("wt-src");
        let fork_wt = tmp.path().join("wt-fork");
        std::fs::create_dir_all(&src_wt).unwrap();
        std::fs::create_dir_all(&fork_wt).unwrap();
        let src_canon = src_wt.canonicalize().unwrap();
        let fork_canon = fork_wt.canonicalize().unwrap();

        let src_proj = dir_first
            .join("projects")
            .join(super::claude_project_dir_name(&src_canon));
        let fork_proj = dir_second
            .join("projects")
            .join(super::claude_project_dir_name(&fork_canon));
        std::fs::create_dir_all(&src_proj).unwrap();
        std::fs::create_dir_all(&fork_proj).unwrap();

        let src_transcript = src_proj.join(format!("{ID}.jsonl"));
        std::fs::write(&src_transcript, "{\"type\":\"user\"}\n").unwrap();

        let dirs = super::ClaudeConfigDirs {
            dirs: vec![dir_first, dir_second],
            error: None,
        };
        assert_eq!(
            super::locate_claude_transcript_in(&dirs, ID, Some(&src_wt)),
            super::ClaudeTranscriptLocation::Found {
                path: src_transcript.clone(),
                in_checkout_project: true,
            }
        );
        assert_eq!(
            super::locate_claude_transcript_in(&dirs, ID, Some(&fork_wt)),
            super::ClaudeTranscriptLocation::Found {
                path: src_transcript,
                in_checkout_project: false,
            }
        );
        assert_eq!(
            super::locate_claude_transcript_in(&dirs, THREAD, Some(&fork_wt)),
            super::ClaudeTranscriptLocation::Absent
        );

        // If a transcript also exists under fork_wt's own project dir later in `dirs`,
        // same-checkout wins over an earlier cross-checkout match.
        let fork_transcript = fork_proj.join(format!("{ID}.jsonl"));
        std::fs::write(&fork_transcript, "{\"type\":\"user\"}\n").unwrap();
        assert_eq!(
            super::locate_claude_transcript_in(&dirs, ID, Some(&fork_wt)),
            super::ClaudeTranscriptLocation::Found {
                path: fork_transcript,
                in_checkout_project: true,
            }
        );

        let empty = super::ClaudeConfigDirs::default();
        assert!(matches!(
            super::locate_claude_transcript_in(&empty, ID, Some(&fork_wt)),
            super::ClaudeTranscriptLocation::Unknown(_)
        ));
    }

    #[test]
    fn antigravity_discovery_enumerates_presence_locks_brain_dirs_and_workspace_mappings() {
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("home");
        let explicit_agy = sandbox.path().join("custom-agy");
        let waylode_cfg = sandbox.path().join("waylode-cfg");
        let cli_home = home.join(".gemini").join("antigravity-cli");

        std::fs::create_dir_all(explicit_agy.join("presence")).unwrap();
        std::fs::create_dir_all(explicit_agy.join("brain").join(ID)).unwrap();
        std::fs::create_dir_all(explicit_agy.join("conversations")).unwrap();
        std::fs::write(
            explicit_agy.join("conversations").join(format!("{ID}.pb")),
            b"proto",
        )
        .unwrap();

        let locked_cli = "99999999-1111-4222-8333-444444444444";
        let unlocked_stale = "88888888-1111-4222-8333-444444444444";
        let brain_only = "77777777-1111-4222-8333-444444444444";
        std::fs::create_dir_all(cli_home.join("presence")).unwrap();
        std::fs::create_dir_all(explicit_agy.join("brain").join(brain_only)).unwrap();

        let ide_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(explicit_agy.join("presence").join(format!("{ID}.lock")))
            .unwrap();
        let cli_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(cli_home.join("presence").join(format!("{locked_cli}.lock")))
            .unwrap();
        std::fs::write(
            explicit_agy
                .join("presence")
                .join(format!("{unlocked_stale}.lock")),
            b"",
        )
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

        let repo_a = sandbox.path().join("repo-a");
        let repo_b = sandbox.path().join("repo-b");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();

        let mapping_path = super::agy_workspace_mapping_path(&waylode_cfg, ID).unwrap();
        std::fs::create_dir_all(mapping_path.parent().unwrap()).unwrap();
        std::fs::write(
            &mapping_path,
            serde_json::json!({
                "session_id": ID,
                "workspacePaths": [repo_a.to_string_lossy(), repo_b.to_string_lossy()],
                "cwd": repo_a.to_string_lossy(),
                "pid": 55123,
                "proc_start_ns": 123_456_789_000u64,
                "proc_identity": "linux:b:55123:9",
                "surface": "ide",
                "updated_at_ms": 9_000_000
            })
            .to_string(),
        )
        .unwrap();
        // Invalid UUID and oversized JSON must be ignored gracefully.
        std::fs::write(
            super::agy_workspaces_dir(&waylode_cfg).join("not-a-uuid.json"),
            b"{}",
        )
        .unwrap();

        let homes = super::antigravity_homes_in(Some(explicit_agy.clone()), Some(&home));
        assert_eq!(homes[0], explicit_agy);
        let snap = super::discover_antigravity_sessions_in(&homes, Some(&waylode_cfg));
        assert!(snap.errors.is_empty(), "{:?}", snap.errors);

        let ide_sess = snap
            .sessions
            .iter()
            .find(|s| s.session_id == ID)
            .expect("IDE session discovered");
        assert!(ide_sess.has_brain_dir);
        assert!(ide_sess.has_transcript);
        assert!(!ide_sess.is_cli_home);
        assert_eq!(ide_sess.pid, Some(55123));
        assert_eq!(ide_sess.proc_start_ns, Some(123_456_789_000));
        assert_eq!(ide_sess.proc_identity.as_deref(), Some("linux:b:55123:9"));
        assert_eq!(
            ide_sess.workspace_paths,
            vec![
                repo_a.to_string_lossy().into_owned(),
                repo_b.to_string_lossy().into_owned()
            ]
        );
        #[cfg(unix)]
        {
            assert!(ide_sess.presence_locked);
            let cli_sess = snap
                .sessions
                .iter()
                .find(|s| s.session_id == locked_cli)
                .expect("locked agy CLI session discovered without agy-workspaces mapping");
            assert!(cli_sess.presence_locked);
            assert!(cli_sess.is_cli_home);
        }
        assert!(
            !snap.sessions.iter().any(|s| s.session_id == unlocked_stale),
            "unlocked stale lock without mapping must not be listed as active"
        );
        assert!(snap
            .brain_candidates
            .iter()
            .any(|b| b.session_id == brain_only));

        drop(ide_lock);
        drop(cli_lock);
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        pred()
    }

    fn test_roots_for(home: PathBuf) -> TranscriptIndexRoots {
        let h1 = home.clone();
        let h2 = home.clone();
        let h3 = home;
        TranscriptIndexRoots {
            claude_dirs: Arc::new(move || config_dirs_in(None, None, None, Some(&h1))),
            antigravity_homes: Arc::new(move || antigravity_homes_in(None, Some(&h2))),
            home_dir: Arc::new(move || Some(h3.clone())),
        }
    }

    #[test]
    fn transcript_index_tracks_create_delete_rename_and_performs_zero_read_dir_after_warmup() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let proj = home.join(".claude").join("projects").join("-repo-a");
        let agy_conv = home
            .join(".gemini")
            .join("antigravity")
            .join("conversations");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&agy_conv).unwrap();

        let id_initial = "11111111-1111-4111-8111-111111111111";
        let id_created = "22222222-2222-4222-8222-222222222222";
        let id_renamed = "33333333-3333-4333-8333-333333333333";
        let id_agy = "44444444-4444-4444-8444-444444444444";

        std::fs::write(proj.join(format!("{id_initial}.jsonl")), "{}\n").unwrap();

        let index =
            TranscriptIndex::start_with(test_roots_for(home), true, Duration::from_millis(30));
        assert!(
            !index.is_degraded(),
            "watcher should initialize cleanly on local tempdir"
        );
        let notifications = Arc::new(AtomicUsize::new(0));
        let n_clone = Arc::clone(&notifications);
        index.subscribe(Arc::new(move || {
            n_clone.fetch_add(1, Ordering::AcqRel);
        }));

        let warm_read_dirs = index.read_dir_count();
        assert!(
            warm_read_dirs > 0,
            "initial scan should read directories once"
        );

        // Repeated lookups via transcripts_with_index must perform zero read_dir calls.
        for _ in 0..5 {
            let res =
                transcripts_with_index(&index, &[id_initial.to_string(), id_created.to_string()])
                    .unwrap();
            assert_eq!(res[0].transcript, "found");
            assert_eq!(res[1].transcript, "absent");
        }
        assert_eq!(
            index.read_dir_count(),
            warm_read_dirs,
            "healthy TranscriptIndex must perform zero read_dir calls on hot lookups"
        );

        // Create a Claude transcript file and wait for the watcher to index it.
        let created_path = proj.join(format!("{id_created}.jsonl"));
        std::fs::write(&created_path, "{\"role\":\"user\"}\n").unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || {
                index.lookup_provider("claude", id_created) == Transcript::Found
            }),
            "watcher should index newly created Claude transcript"
        );
        assert!(notifications.load(Ordering::Acquire) >= 1);

        // Rename the transcript file to a new session UUID.
        let renamed_path = proj.join(format!("{id_renamed}.jsonl"));
        std::fs::rename(&created_path, &renamed_path).unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || {
                index.lookup_provider("claude", id_created) == Transcript::Absent
                    && index.lookup_provider("claude", id_renamed) == Transcript::Found
            }),
            "watcher should reflect transcript rename"
        );

        // Delete the renamed transcript file.
        std::fs::remove_file(&renamed_path).unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || {
                index.lookup_provider("claude", id_renamed) == Transcript::Absent
            }),
            "watcher should reflect transcript deletion"
        );

        // Create and delete an Antigravity transcript (.db).
        let agy_path = agy_conv.join(format!("{id_agy}.db"));
        std::fs::write(&agy_path, b"sqlite-bytes").unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || {
                index.lookup_provider("agy", id_agy) == Transcript::Found
            }),
            "watcher should index newly created Antigravity transcript"
        );
        std::fs::remove_file(&agy_path).unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || {
                index.lookup_provider("agy", id_agy) == Transcript::Absent
            }),
            "watcher should reflect Antigravity transcript deletion"
        );

        // Even after incremental create/rename/delete events, no full read_dir scan ran.
        assert_eq!(
            index.read_dir_count(),
            warm_read_dirs,
            "incremental file events must not trigger full directory scans"
        );
    }

    #[test]
    fn transcript_index_recovers_from_simulated_overflow_and_claude_accounts_change() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let proj = home.join(".claude").join("projects").join("-repo-a");
        std::fs::create_dir_all(&proj).unwrap();

        let index = TranscriptIndex::start_with(
            test_roots_for(home.clone()),
            true,
            Duration::from_millis(25),
        );
        assert!(!index.is_degraded());
        let initial_resyncs = index.resync_count();

        // Simulate an event lost to watcher overflow by writing a file in an
        // unwatched external account config dir and injecting an overflow error.
        let extra_cfg = tmp.path().join("extra-claude-seat");
        let extra_proj = extra_cfg.join("projects").join("-repo-b");
        std::fs::create_dir_all(&extra_proj).unwrap();
        let seat_id = "55555555-5555-4555-8555-555555555555";
        std::fs::write(extra_proj.join(format!("{seat_id}.jsonl")), "{}\n").unwrap();

        // Point $HOME/.claude-accounts at the extra seat config directory.
        let accounts_file = home.join(".claude-accounts");
        std::fs::write(&accounts_file, format!("work {}\n", extra_cfg.display())).unwrap();
        index.inject_overflow();

        assert!(
            wait_until(Duration::from_secs(3), || {
                index.resync_count() > initial_resyncs
                    && index.lookup_provider("claude", seat_id) == Transcript::Found
            }),
            "simulated watcher overflow and .claude-accounts update should trigger debounced resync"
        );
    }

    #[test]
    fn transcript_index_watcher_init_failure_degrades_gracefully_and_preserves_unknown() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let claude_dir = home.join(".claude");
        let projects = claude_dir.join("projects");
        let proj = projects.join("-repo-a");
        std::fs::create_dir_all(&proj).unwrap();

        let sid_present = "66666666-6666-4666-8666-666666666666";
        let sid_missing = "77777777-7777-4777-8777-777777777777";

        // `enable_watcher = false` simulates watcher initialization failure.
        let index =
            TranscriptIndex::start_with(test_roots_for(home), false, Duration::from_millis(25));
        assert!(index.is_degraded());

        // Writing a file after startup must still be discovered via on-demand probing.
        std::fs::write(proj.join(format!("{sid_present}.jsonl")), "{}\n").unwrap();
        let res =
            transcripts_with_index(&index, &[sid_present.to_string(), sid_missing.to_string()])
                .unwrap();
        assert_eq!(res[0].transcript, "found");
        assert_eq!(res[1].transcript, "absent");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let orig = std::fs::metadata(&projects).unwrap().permissions();
            std::fs::set_permissions(&projects, std::fs::Permissions::from_mode(0o000)).unwrap();
            let probe = transcripts_with_index(&index, &[sid_missing.to_string()]).unwrap();
            std::fs::set_permissions(&projects, orig).unwrap();
            assert_eq!(
                probe[0].transcript, "unknown",
                "unreadable projects directory must preserve Transcript::Unknown"
            );
            assert!(probe[0].reason.is_some());
        }
    }
}
