// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which terminal sessions share a split group in the app's terminal dock, so the agents in those
//! panes can find and message each other on the A2A bus.
//!
//! The app is the only writer: each terminal panel publishes the backend session ids it holds and
//! the split groups among them ([`publish`]). Hooks and `waylode-mcp` read the file without the
//! app and without the bus lock ([`lookup_in_lanes_dir`]): a hook has a 2 s budget and the lock's
//! timeout is 10 s.
//!
//! Membership is the app's claim about its own panes, and each entry is stamped with the writing
//! process. A reader that cannot prove the writer is still running answers
//! [`SplitLookup::Unknown`], never "not in a split": a stale file must not tell an agent it is alone.
//!
//! Split membership is no more private than the `all` broadcast: any trusted peer of the repository
//! can already list and message every other one, and a peer can register against any terminal
//! session id. Peer ids reach another agent's context only through [`is_plain_id`].

use super::{
    lanes_dir_for_repo, lanes_dir_for_repo_git_safe, with_bus_lock, write_ephemeral_atomic,
    ReconciledPeer,
};
use crate::ipc_error::CommandError;
use crate::workbench::process_birth::{self, Liveness};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

/// The file in `<git-common-dir>/gitpulse/lanes/`.
pub const SPLIT_GROUPS_FILE: &str = "split_groups.json";
/// The schema this build writes and the newest it reads.
pub const SPLIT_GROUPS_VERSION: u32 = 1;
/// Most groups one panel may publish.
pub const MAX_GROUPS: usize = 64;
/// Most panes in one group.
pub const MAX_MEMBERS: usize = 16;
/// Most sessions one panel may list.
pub const MAX_SESSIONS: usize = 256;
/// Most publishers kept in the file; a publish past it refuses rather than evicting a live one.
pub const MAX_PUBLISHERS: usize = 32;
/// Longest panel key.
const MAX_KEY_LEN: usize = 64;
/// Longest id [`is_plain_id`] accepts.
const MAX_ID_LEN: usize = 128;
/// Largest file a reader parses.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The selector `waylode_agent_send` and `waylode_agent_peers` take for "my split".
pub const SPLIT_SELECTOR: &str = "split:mine";

/// One split group: the backend terminal session ids of its panes, in pane order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitGroup {
    pub group_id: String,
    pub members: Vec<String>,
}

/// What one terminal panel published, stamped with the process that wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publisher {
    pub pid: u32,
    pub proc_start_ns: u64,
    pub proc_identity: String,
    pub updated_at_ms: u64,
    /// Every session the panel holds, grouped or not: a session listed here and in no group is
    /// known to be alone, which a session listed nowhere is not.
    pub sessions: Vec<String>,
    pub groups: Vec<SplitGroup>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SplitGroupsFile {
    version: u32,
    #[serde(default)]
    publishers: BTreeMap<String, Publisher>,
}

/// Where a terminal session stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitLookup {
    /// A live panel holds the session in a group of at least two panes.
    InSplit {
        group_id: String,
        members: Vec<String>,
    },
    /// A live panel holds the session and it is in no group.
    NotInSplit,
    /// Nobody can say: no file, an unreadable or newer one, or no live panel lists the session.
    Unknown(String),
}

impl SplitLookup {
    /// The wire name of the state.
    pub fn state(&self) -> &'static str {
        match self {
            SplitLookup::InSplit { .. } => "in_split",
            SplitLookup::NotInSplit => "not_in_split",
            SplitLookup::Unknown(_) => "unknown",
        }
    }
}

/// An id safe to place in another agent's context and in a file key: ASCII letters, digits and
/// `. _ : @ -`, 1 to 128 bytes. Peer ids such as `claude:<uuid>` and `remote:<handle>` pass;
/// anything carrying whitespace, quotes or prose does not.
pub fn is_plain_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'@' | b'-'))
}

fn valid_panel_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_KEY_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Whether `target` is the split selector (case-insensitive, trimmed).
pub fn is_split_selector(target: &str) -> bool {
    target.trim().eq_ignore_ascii_case(SPLIT_SELECTOR)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// What a publish kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublishOutcome {
    pub sessions: usize,
    pub groups: usize,
    /// Entries of panels whose process has exited, removed by this write.
    pub pruned_publishers: usize,
}

/// Normalizes one panel's claim: sessions deduplicated, each group cut to members the panel lists,
/// deduplicated, and dropped when fewer than two panes remain; a session in two groups stays in
/// the first. Fails on a malformed id or a cap, never truncating silently.
fn normalize(
    sessions: Vec<String>,
    groups: Vec<SplitGroup>,
) -> Result<(Vec<String>, Vec<SplitGroup>), String> {
    let mut seen = BTreeSet::new();
    let mut kept_sessions = Vec::new();
    for session in sessions {
        let session = session.trim().to_string();
        if !is_plain_id(&session) {
            return Err(format!("invalid terminal session id {session:?}"));
        }
        if seen.insert(session.clone()) {
            kept_sessions.push(session);
        }
    }
    if kept_sessions.len() > MAX_SESSIONS {
        return Err(format!(
            "{} sessions exceed the cap of {MAX_SESSIONS}",
            kept_sessions.len()
        ));
    }
    if groups.len() > MAX_GROUPS {
        return Err(format!(
            "{} groups exceed the cap of {MAX_GROUPS}",
            groups.len()
        ));
    }
    let mut grouped = BTreeSet::new();
    let mut group_ids = BTreeSet::new();
    let mut kept_groups = Vec::new();
    for group in groups {
        let group_id = group.group_id.trim().to_string();
        if !is_plain_id(&group_id) {
            return Err(format!("invalid split group id {group_id:?}"));
        }
        if group.members.len() > MAX_MEMBERS {
            return Err(format!(
                "group {group_id} has {} panes, over the cap of {MAX_MEMBERS}",
                group.members.len()
            ));
        }
        let mut members = Vec::new();
        for member in group.members {
            let member = member.trim().to_string();
            if seen.contains(&member) && !grouped.contains(&member) && !members.contains(&member) {
                members.push(member);
            }
        }
        if members.len() >= 2 && group_ids.insert(group_id.clone()) {
            grouped.extend(members.iter().cloned());
            kept_groups.push(SplitGroup { group_id, members });
        }
    }
    Ok((kept_sessions, kept_groups))
}

/// Why the file could not be used. Only a newer schema stops a write: anything else unreadable
/// is replaced by the next publish, so one corrupt file cannot silence every panel for good.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReadError {
    Newer(String),
    Unreadable(String),
}

impl ReadError {
    fn into_message(self) -> String {
        match self {
            ReadError::Newer(m) | ReadError::Unreadable(m) => m,
        }
    }
}

fn read_file(path: &Path) -> Result<Option<SplitGroupsFile>, ReadError> {
    read_file_inner(path).map_err(|(newer, message)| {
        if newer {
            ReadError::Newer(message)
        } else {
            ReadError::Unreadable(message)
        }
    })
}

fn read_file_inner(path: &Path) -> Result<Option<SplitGroupsFile>, (bool, String)> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err((false, format!("could not open {}: {e}", path.display()))),
    };
    let mut buf = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| (false, format!("could not read {}: {e}", path.display())))?;
    if buf.len() as u64 > MAX_FILE_BYTES {
        return Err((
            false,
            format!("{} is over {MAX_FILE_BYTES} bytes", path.display()),
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&buf)
        .map_err(|e| (false, format!("{} is not valid JSON: {e}", path.display())))?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| (false, format!("{} has no schema version", path.display())))?;
    if version > u64::from(SPLIT_GROUPS_VERSION) {
        return Err((true, format!(
            "{} uses schema version {version}, newer than this build reads ({SPLIT_GROUPS_VERSION}); update Waylode",
            path.display()
        )));
    }
    serde_json::from_value(value).map(Some).map_err(|e| {
        (
            false,
            format!("{} does not match schema {version}: {e}", path.display()),
        )
    })
}

fn publisher_liveness(publisher: &Publisher) -> Liveness {
    process_birth::recorded_liveness(
        publisher.pid,
        publisher.proc_start_ns,
        Some(publisher.proc_identity.as_str()),
        &process_birth::running_since,
    )
}

/// Replaces this process's entry for `panel_key` with `sessions` and `groups`, pruning the
/// entries of panels whose process has exited. An empty `sessions` removes the entry.
pub fn publish(
    repo_path: &str,
    panel_key: &str,
    sessions: Vec<String>,
    groups: Vec<SplitGroup>,
) -> Result<PublishOutcome, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let pid = std::process::id();
    let stamp = process_birth::stamp(pid)
        .ok_or_else(|| CommandError::from("could not read this process's own start".to_string()))?;
    publish_in(
        &lanes_dir,
        panel_key,
        sessions,
        groups,
        pid,
        stamp,
        &publisher_liveness,
    )
}

pub(crate) fn publish_in(
    lanes_dir: &Path,
    panel_key: &str,
    sessions: Vec<String>,
    groups: Vec<SplitGroup>,
    pid: u32,
    stamp: process_birth::Stamp,
    liveness: &dyn Fn(&Publisher) -> Liveness,
) -> Result<PublishOutcome, CommandError> {
    if !valid_panel_key(panel_key) {
        return Err(CommandError::from(format!(
            "invalid panel key {panel_key:?}"
        )));
    }
    let (sessions, groups) = normalize(sessions, groups).map_err(CommandError::from)?;
    let key = format!("{pid}:{panel_key}");
    let path = lanes_dir.join(SPLIT_GROUPS_FILE);
    with_bus_lock(lanes_dir, true, || {
        let mut file = match read_file(&path) {
            Ok(file) => file.unwrap_or_default(),
            Err(ReadError::Newer(why)) => {
                return Err(CommandError::from(format!("{why}; not overwriting it")))
            }
            Err(ReadError::Unreadable(why)) => {
                log::warn!(target: "agent_bus", "split groups: replacing an unreadable file: {why}");
                SplitGroupsFile::default()
            }
        };
        let before = file.publishers.len();
        file.publishers
            .retain(|k, p| k == &key || !matches!(liveness(p), Liveness::Gone));
        let pruned_publishers = before - file.publishers.len();
        // A session belongs to the panel that showed it last (a reloaded page, a session moved to
        // another window): the latest claim wins, and a panel left with nothing is dropped.
        let claimed: BTreeSet<&String> = sessions.iter().collect();
        for (other_key, other) in file.publishers.iter_mut() {
            if other_key == &key {
                continue;
            }
            other.sessions.retain(|s| !claimed.contains(s));
            for group in &mut other.groups {
                group.members.retain(|m| !claimed.contains(m));
            }
            other.groups.retain(|g| g.members.len() >= 2);
        }
        file.publishers
            .retain(|k, p| k == &key || !p.sessions.is_empty());
        let outcome = PublishOutcome {
            sessions: sessions.len(),
            groups: groups.len(),
            pruned_publishers,
        };
        if sessions.is_empty() {
            file.publishers.remove(&key);
        } else {
            if !file.publishers.contains_key(&key) && file.publishers.len() >= MAX_PUBLISHERS {
                return Err(CommandError::from(format!(
                    "{MAX_PUBLISHERS} live terminal panels already publish split groups for this repository"
                )));
            }
            file.publishers.insert(
                key.clone(),
                Publisher {
                    pid,
                    proc_start_ns: stamp.start_ns,
                    proc_identity: stamp.identity.clone(),
                    updated_at_ms: now_ms(),
                    sessions,
                    groups,
                },
            );
        }
        file.version = SPLIT_GROUPS_VERSION;
        let bytes = serde_json::to_vec_pretty(&file)
            .map_err(|e| CommandError::from(format!("could not encode split groups: {e}")))?;
        write_ephemeral_atomic(&path, &bytes)
            .map_err(|e| CommandError::from(format!("could not write {}: {e}", path.display())))?;
        Ok(outcome)
    })
}

/// [`lookup_in_lanes_dir`] for a repository path (an inert repository is admitted: this only reads).
pub fn lookup(repo_path: &str, terminal_session_id: &str) -> SplitLookup {
    match lanes_dir_for_repo_git_safe(repo_path) {
        Ok((_repo, lanes_dir)) => lookup_in_lanes_dir(&lanes_dir, terminal_session_id),
        Err(e) => SplitLookup::Unknown(format!(
            "the repository's bus could not be found: {}",
            e.into_message()
        )),
    }
}

/// Where `terminal_session_id` stands, read lock-free from `lanes_dir`.
pub fn lookup_in_lanes_dir(lanes_dir: &Path, terminal_session_id: &str) -> SplitLookup {
    lookup_with(lanes_dir, terminal_session_id, &publisher_liveness)
}

pub(crate) fn lookup_with(
    lanes_dir: &Path,
    terminal_session_id: &str,
    liveness: &dyn Fn(&Publisher) -> Liveness,
) -> SplitLookup {
    let tid = terminal_session_id.trim();
    if !is_plain_id(tid) {
        return SplitLookup::Unknown("this caller has no usable terminal session id".to_string());
    }
    let file = match read_file(&lanes_dir.join(SPLIT_GROUPS_FILE)) {
        Ok(Some(file)) => file,
        Ok(None) => {
            return SplitLookup::Unknown("no terminal panel has published split groups".to_string())
        }
        Err(e) => return SplitLookup::Unknown(e.into_message()),
    };
    let mut alone = false;
    let mut undecided: Option<String> = None;
    for publisher in file.publishers.values() {
        if !publisher.sessions.iter().any(|s| s == tid) {
            continue;
        }
        match liveness(publisher) {
            Liveness::Alive => {}
            Liveness::Gone => continue,
            Liveness::Unknown(why) => {
                undecided.get_or_insert(why);
                continue;
            }
        }
        if let Some(group) = publisher
            .groups
            .iter()
            .find(|g| g.members.iter().any(|m| m == tid))
        {
            return SplitLookup::InSplit {
                group_id: group.group_id.clone(),
                members: group.members.clone(),
            };
        }
        alone = true;
    }
    if alone {
        return SplitLookup::NotInSplit;
    }
    SplitLookup::Unknown(match undecided {
        Some(why) => format!("the panel that lists this session could not be checked: {why}"),
        None => "no running terminal panel lists this session".to_string(),
    })
}

/// The sessions a publish may name: those the app's terminal host lists as running (not ending)
/// for the same repository as `want` (compared by git common directory, so every worktree of it
/// counts). `listed` is `(id, repo, ending)`; `common_of` resolves a repository's common directory
/// and is asked once per distinct repository.
pub fn owned_sessions<'a>(
    listed: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
    want: &Path,
    common_of: &mut dyn FnMut(&str) -> Option<std::path::PathBuf>,
) -> BTreeSet<String> {
    let mut by_repo: BTreeMap<String, Option<std::path::PathBuf>> = BTreeMap::new();
    let mut owned = BTreeSet::new();
    for (id, repo, ending) in listed {
        if ending {
            continue;
        }
        let common = by_repo
            .entry(repo.to_string())
            .or_insert_with(|| common_of(repo));
        if common.as_deref() == Some(want) {
            owned.insert(id.to_string());
        }
    }
    owned
}

/// One pane of the caller's split and the live peers registered from it (several records can name
/// one pane: the join is one-to-many).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SplitMember {
    pub terminal_session_id: String,
    /// The caller's own pane.
    #[serde(rename = "self")]
    pub is_self: bool,
    pub peers: Vec<SplitMemberPeer>,
}

/// A live peer registered from one pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SplitMemberPeer {
    pub peer_id: String,
    pub provider: String,
}

/// Joins `members` to the live peers whose recorded terminal session is that pane. A peer whose id
/// is not [`is_plain_id`] is left out, so the pane reads as having no reachable agent.
pub fn join_members(
    members: &[String],
    caller_tid: &str,
    peers: &[ReconciledPeer],
) -> Vec<SplitMember> {
    members
        .iter()
        .map(|member| SplitMember {
            terminal_session_id: member.clone(),
            is_self: member == caller_tid,
            peers: peers
                .iter()
                .filter(|p| {
                    p.liveness == "live"
                        && p.record.terminal_session_id.as_deref() == Some(member.as_str())
                        && is_plain_id(&p.record.peer_id)
                })
                .map(|p| SplitMemberPeer {
                    peer_id: p.record.peer_id.clone(),
                    provider: super::canonical_provider(&p.record.provider),
                })
                .collect(),
        })
        .collect()
}

/// The live peers a `split:mine` send reaches: every registered peer in another pane of the
/// caller's group, never one in the caller's own pane and never `from_peer` itself. Fails closed
/// with a code a caller can read: `split_unknown`, `not_in_split`, `no_live_split_peers`, or
/// `too_many_targets`.
pub fn resolve_split_targets(
    lookup: &SplitLookup,
    caller_tid: &str,
    from_peer: &str,
    peers: &[ReconciledPeer],
) -> Result<Vec<ReconciledPeer>, String> {
    let members = match lookup {
        SplitLookup::InSplit { members, .. } => members,
        SplitLookup::NotInSplit => {
            return Err("not_in_split: this pane is not in a split group".to_string())
        }
        SplitLookup::Unknown(why) => return Err(format!("split_unknown: {why}")),
    };
    let from = from_peer.trim();
    let chosen: Vec<ReconciledPeer> = peers
        .iter()
        .filter(|p| {
            p.liveness == "live"
                && p.record.peer_id != from
                && p.record.role.as_deref() != Some(from)
                && p.record
                    .terminal_session_id
                    .as_deref()
                    .is_some_and(|t| t != caller_tid && members.iter().any(|m| m == t))
        })
        .cloned()
        .collect();
    if chosen.is_empty() {
        return Err(format!(
            "no_live_split_peers: none of the {} other pane(s) in this split runs a registered, live agent",
            members.len().saturating_sub(1)
        ));
    }
    if chosen.len() > super::MAX_FANOUT_TARGETS {
        return Err(format!(
            "too_many_targets: {SPLIT_SELECTOR} matched {} peers, over the cap of {}",
            chosen.len(),
            super::MAX_FANOUT_TARGETS
        ));
    }
    Ok(chosen)
}

/// A stable 64-bit FNV-1a hash of `parts`, never 0 (0 is "nothing announced"), so a signature
/// written by one build reads the same in the next.
pub fn signature(parts: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(0u8)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash.max(1)
}

#[cfg(test)]
#[path = "split_groups_tests.rs"]
mod tests;
