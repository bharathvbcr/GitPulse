// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `coordination` and `remote_branches` sections of `waylode_insights`: who
//! else is at work in this repository, and what they pushed.
//!
//! They are added to the document here and not to the snapshot, because part of
//! the answer belongs to the calling agent (its unread mail), whose process
//! this one was started by, while a snapshot may come from the app and be
//! shared by every asker. Both reuse what the snapshot read (its process scan,
//! its worktree listing) and are held to its clock: past it they say so instead
//! of making the answer late.

use super::a2a;
use crate::engine::agent_bus::{self, ReconciledPeer};
use crate::engine::worktree::{self, WorktreeInfo};
use crate::insights::remote_lanes::{self, Lane, RemoteBranches};
use crate::insights::{InsightsSnapshot, WorktreeFacet, SNAPSHOT_DEADLINE};
use crate::ipc_error::CommandError;
use serde_json::{json, Value};
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

/// Most rows one list of the section carries. Its count is always the whole.
const MAX_ROWS: usize = 32;

/// Adds both sections to `document`, the document of `snapshot`, whose pass
/// began at `started`.
pub(super) fn beside(document: Value, snapshot: &InsightsSnapshot, started: Instant) -> Value {
    beside_within(document, snapshot, started, SNAPSHOT_DEADLINE)
}

fn beside_within(
    mut document: Value,
    snapshot: &InsightsSnapshot,
    started: Instant,
    deadline: Duration,
) -> Value {
    let began = Instant::now();
    let late = || started.elapsed() >= deadline;
    // One listing for both sections, made at most once.
    let listed = OnceCell::new();
    let checkouts = |repo: &str| {
        listed
            .get_or_init(|| listed_worktrees(&snapshot.worktrees, repo))
            .clone()
    };
    // Each read of the bus would wait for its lock as long as a write may, one after the other.
    let coordination = agent_bus::waiting_for_bus_until(started + deadline, || {
        coordination(snapshot, &checkouts, &late)
    });
    let remote = if late() {
        RemoteBranches::failed(LATE.to_string())
    } else {
        remote_section(
            &snapshot.repo_path,
            checkouts(&snapshot.repo_path),
            deadline.saturating_sub(started.elapsed()),
        )
    };
    let spent = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    document["coordination"] = coordination;
    document["remote_branches"] = json!(remote);
    document["stages_ms"]["coordination"] = json!(spent);
    document["duration_ms"] = json!(snapshot.duration_ms.saturating_add(spent));
    document
}

/// The branches other clones pushed, beside the checkouts in `listed`. Without
/// every checkout a branch of this clone would read as another's, so a listing
/// that failed is this section's failure too.
fn remote_section(
    repo: &str,
    listed: Result<Vec<WorktreeInfo>, CommandError>,
    within: Duration,
) -> RemoteBranches {
    let checkouts = match listed {
        Ok(checkouts) => checkouts,
        Err(error) => {
            return RemoteBranches::failed(format!(
                "the checkouts here could not be listed, so which branches are another clone's is not known: {}",
                error.message()
            ))
        }
    };
    let lanes: Vec<Lane<'_>> = checkouts.iter().map(Lane::from).collect();
    remote_lanes::remote_branches(
        Path::new(repo),
        &lanes,
        remote_lanes::MAX_REMOTE_BRANCHES,
        within,
    )
}

const LATE: &str = "not read: the snapshot had used all its time";

/// The worktrees the snapshot listed, as the peer reconciliation takes them:
/// paths and branches are all it reads. A listing the snapshot cut or could
/// not make is asked for again, since a peer in a checkout that is not listed
/// is missing, not absent.
fn listed_worktrees(facet: &WorktreeFacet, repo: &str) -> Result<Vec<WorktreeInfo>, CommandError> {
    if !facet.ok || facet.truncated {
        return worktree::list_worktrees_lite(repo);
    }
    Ok(facet
        .items
        .iter()
        .map(|row| WorktreeInfo {
            path: row.path.clone(),
            name: row.name.clone(),
            head: row.head.clone().unwrap_or_default(),
            branch: row.branch.clone(),
            is_bare: row.is_bare,
            is_detached: row.is_detached,
            is_main: row.is_main,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: None,
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: worktree::StatusRead::NotRead,
        })
        .collect())
}

/// Each part that could not be read is `null` and named in `error`: an empty
/// list is only ever "looked, and there is none".
fn coordination(
    snapshot: &InsightsSnapshot,
    checkouts: &dyn Fn(&str) -> Result<Vec<WorktreeInfo>, CommandError>,
    late: &dyn Fn() -> bool,
) -> Value {
    let repo = snapshot.repo_path.as_str();
    let mut section = json!({
        "peers": null, "jobs": null, "open_handoffs": null, "unread": null, "remote_peers": null,
    });
    let mut problems: Vec<String> = Vec::new();

    let observed;
    let observation = match &snapshot.observation {
        Some(observation) => observation,
        None if late() => return finished(section, vec![LATE.to_string()]),
        None => {
            observed = crate::insights::live_sessions::observe();
            &observed
        }
    };
    if late() {
        return finished(section, vec![LATE.to_string()]);
    }
    let listing = agent_bus::list_reconciled_peers_beside(repo, observation, checkouts);
    let peers = match listing {
        Ok(listing) => {
            let completeness = a2a::peer_completeness(&listing);
            if let Some(error) = completeness["error"].as_str() {
                problems.push(error.to_string());
            }
            // A kind nobody could look for is the `agents` section's failure to
            // report; here it is why some peers are `unknown`.
            if let Some(error) = &listing.scan_error {
                section["scan_error"] = json!(error);
            }
            listing.peers
        }
        Err(error) => {
            // The registry is the first thing the rest is read by.
            return finished(section, vec![format!("peers: {}", error.message())]);
        }
    };
    let mut visible = peers.clone();
    let hidden = a2a::retain_default_visible_peers(&mut visible, agent_bus::now_epoch_ms());
    let live = visible.iter().filter(|p| p.liveness == "live").count();
    let unknown = visible.iter().filter(|p| p.liveness == "unknown").count();
    // The ones at work first, so a cut list keeps them.
    visible.sort_by_key(|p| match p.liveness.as_str() {
        "live" => 0,
        "unknown" => 1,
        _ => 2,
    });
    section["peers"] = json!({
        "live": live,
        "unknown": unknown,
        "total": visible.len(),
        "hidden": hidden,
        "items": visible.iter().take(MAX_ROWS).map(peer_row).collect::<Vec<_>>(),
    });

    // Mail, handoffs and what other hosts sent are read only for a repository a
    // person approved. An inert one is still a whole answer about the rest. No
    // repository is inert on Windows, where the peers above were refused already.
    if crate::repository_trust::require(Path::new(repo)).is_err() {
        section["needs_approval"] = json!(
            "handoffs, unread mail and remote peers are read only in a repository a person approved"
        );
        section["jobs"] = jobs(&visible, &[]);
        return finished(section, problems);
    }
    if late() {
        problems.push(format!("handoffs, unread mail and remote peers: {LATE}"));
        return finished(section, problems);
    }

    let open = agent_bus::open_handoff_ids(repo).and_then(|ids| {
        let mut rows = agent_bus::list_work_handoffs(repo, None, None)?;
        rows.retain(|h| h.status.is_open());
        Ok((ids.len(), rows))
    });
    match open {
        Ok((total, rows)) => {
            section["jobs"] = jobs(&visible, &rows);
            section["open_handoffs"] = json!({
                // Counts a record of another build that this one cannot list.
                "total": total,
                "items": rows.iter().take(MAX_ROWS).map(handoff_row).collect::<Vec<_>>(),
            });
        }
        Err(error) => problems.push(format!("open handoffs: {}", error.message())),
    }

    match a2a::caller_among(&peers) {
        Some((reader, known_by)) => match a2a::unread_on_the_bus(repo, reader) {
            Ok(messages) => {
                section["unread"] = json!({
                    "for_peer": reader.peer_id,
                    "known_by": known_by,
                    "messages": messages,
                });
            }
            Err(error) => problems.push(format!("unread mail: {}", error.message())),
        },
        None => {
            section["unread_note"] = json!(
                "the calling agent is not a registered peer; waylode_agent_register makes it one"
            );
        }
    }

    match agent_bus::remote::remote_registry(repo) {
        Ok((hosts, elsewhere)) => {
            let now = agent_bus::now_epoch_ms();
            section["remote_peers"] = json!({
                "hosts": hosts.len(),
                "total": elsewhere.len(),
                "items": elsewhere.iter().take(MAX_ROWS).map(|p| json!({
                    "peer_id": p.peer_id,
                    "address": p.address,
                    "provider": p.provider,
                    "role": p.role,
                    "job_id": p.job_id,
                    "branch": p.branch,
                    "stale": p.stale,
                    "age_ms": now.saturating_sub(p.last_seen_ms),
                })).collect::<Vec<_>>(),
            });
        }
        Err(error) => problems.push(format!("remote peers: {}", error.message())),
    }
    finished(section, problems)
}

fn finished(mut section: Value, problems: Vec<String>) -> Value {
    section["ok"] = json!(problems.is_empty());
    section["error"] = json!(problems.join("; "));
    section
}

fn peer_row(peer: &ReconciledPeer) -> Value {
    let record = &peer.record;
    json!({
        "peer_id": record.peer_id,
        "callsign": record.callsign,
        "role": record.role,
        "provider": record.provider,
        "job_id": agent_bus::identity::job_of(record),
        "branch": record.branch,
        "worktree_path": record.worktree_path,
        "turn_state": peer.turn_state(),
        "liveness": peer.liveness,
    })
}

fn handoff_row(handoff: &agent_bus::AgentWorkHandoff) -> Value {
    json!({
        "handoff_id": handoff.handoff_id,
        "title": handoff.title,
        "from_peer": handoff.from_peer,
        "to_peer": handoff.to_peer,
        "status": handoff.status,
        "lapsed": handoff.lapsed,
        "job_id": handoff.job(),
        "branch": handoff.branch,
        "updated_at_ms": handoff.updated_at_ms,
    })
}

/// Every job a visible peer or an open handoff names, with who is on it, and how
/// many there are.
fn jobs(peers: &[ReconciledPeer], handoffs: &[agent_bus::AgentWorkHandoff]) -> Value {
    let mut jobs: BTreeMap<String, (Vec<&str>, usize)> = BTreeMap::new();
    for peer in peers {
        if let Some(job) = agent_bus::identity::job_of(&peer.record) {
            jobs.entry(job).or_default().0.push(&peer.record.peer_id);
        }
    }
    for handoff in handoffs {
        if let Some(job) = handoff.job() {
            jobs.entry(job).or_default().1 += 1;
        }
    }
    let total = jobs.len();
    let rows = jobs.into_iter().take(MAX_ROWS).map(|(job_id, (peers, open))| {
        json!({ "job_id": job_id, "peers": peers, "open_handoffs": open })
    });
    json!({ "total": total, "items": rows.collect::<Vec<_>>() })
}

#[cfg(test)]
#[path = "coordination_tests.rs"]
mod tests;
