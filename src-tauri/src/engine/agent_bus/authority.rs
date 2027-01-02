// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The limits a handoff may carry: which files its receiver may edit, and until when.
//!
//! - A limit, never a grant: nothing here lets an agent do what its own host refuses.
//! - Whether a limit holds is worked out on every look and never stored: the handoff is open, its
//!   time has not passed, and the actor is the session that accepted it. So a build that knows
//!   nothing of limits ends one by closing the handoff, like any other.
//! - A blocked handoff still limits its session and allows no edit until it resumes.
//! - A session under several limited handoffs may make an edit that **any** of them allows, and no
//!   other. Each was accepted for its own work, and refusing what one of them asks for because
//!   another does not mention it would stop both. A session under none is not limited.
//! - What a limited session hands on fits inside one limit it works under, and a path that cannot
//!   be shown to fit does not ([`narrows`]).

use super::identity::peer_of_its_own_name;
use super::{
    extras, find_peer_for_selector, is_sender, lane_matches_peer, peer_has_ended,
    read_json_bounded, restack_hold, write_durable_atomic_0600, AgentLaneClaim, AgentWorkHandoff,
    ClaimsState, HandoffStatus, HandoffsState, PeerRecord, PeersState, CLAIMS_FILE, HANDOFFS_FILE,
    LANES_SUBDIR, LANE_CLAIM_TTL_MS, MAX_CLAIMED_ITEMS, PEERS_FILE, STATE_FILE_CAP,
};
use crate::grants::capability::{glob_match, is_protected_path};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Most path patterns one limit names.
pub const MAX_PATHS: usize = 16;
/// Longest path pattern, in bytes.
pub const MAX_PATH_BYTES: usize = 256;
/// Most bytes the patterns take as JSON. With everything else a handoff row gained they stay
/// under what an older build carries through a rewrite ([`extras`]).
const MAX_PATHS_JSON_BYTES: usize = 600;
/// Deepest file a limit on paths is held against. A deeper one is refused.
const MAX_TARGET_NAMES: usize = 512;
/// How long a limit holds when the offer names no time.
pub const DEFAULT_TTL_MINUTES: u64 = 24 * 60;
/// The longest a limit holds.
pub const MAX_TTL_MINUTES: u64 = 7 * 24 * 60;
/// Most finished handoffs one write gives the claims back of. The rest wait for the next one.
const MAX_RETURNS_PER_WRITE: usize = 8;

/// What a handoff limits its receiver to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffAuthority {
    /// Repository-relative patterns of the files the receiver may edit. A path without `*` or `?`
    /// stands for that file or everything in that folder. Empty is no limit on paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// No edits at all, whatever `paths` says.
    #[serde(default)]
    pub read_only: bool,
    /// The limit holds before this moment and not at it.
    #[serde(default)]
    pub expires_at_ms: u64,
    #[serde(default)]
    pub granted_by: String,
    /// The limited handoff its offerer worked under, which this one is no wider than.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_handoff: Option<String>,
}

/// What an offer asks for. What is left out comes from the limit the offerer works under, if any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthorityRequest {
    pub paths: Option<Vec<String>>,
    pub read_only: Option<bool>,
    pub ttl_minutes: Option<u64>,
}

/// Who moves a handoff, and what is known of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HandoffActor {
    pub peer_id: String,
    /// The provider session the caller provably holds, whichever name it gave.
    pub session_id: Option<String>,
    /// Whether the caller's own process shows it to be `peer_id`.
    pub proven: bool,
}

impl HandoffActor {
    /// Somebody of whom only the name they gave is known.
    #[must_use]
    pub fn named(peer_id: &str) -> Self {
        Self {
            peer_id: peer_id.to_string(),
            ..Self::default()
        }
    }
}

/// One limit a session works under now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Limit {
    pub handoff_id: String,
    pub authority: HandoffAuthority,
    /// The handoff is blocked: the limit holds and allows nothing until it resumes.
    pub suspended: bool,
}

fn has_wildcard(pattern: &str) -> bool {
    pattern.contains(['*', '?'])
}

/// `raw` in the one spelling a limit keeps, or why it cannot be one. Pure: what the path is on
/// disk is looked at by [`AuthorityRequest::checked`] and by the edit guard.
fn clean_path(raw: &str) -> Result<String, String> {
    let refuse = |why: &str| Err(format!("authority_invalid: path {raw:?} {why}"));
    let text = raw.trim();
    if text.is_empty() {
        return refuse("is empty");
    }
    if text.len() > MAX_PATH_BYTES {
        return Err(format!(
            "authority_invalid: a path is longer than {MAX_PATH_BYTES} bytes"
        ));
    }
    if super::identity::has_unseen_character(text) {
        return refuse("has a hidden or control character");
    }
    if text.contains('\\') {
        return refuse("has a backslash; write '/' between folders");
    }
    let drive = text.as_bytes().get(1) == Some(&b':') && text.as_bytes()[0].is_ascii_alphabetic();
    if text.starts_with(['/', '~']) || drive {
        return refuse("is not relative to the repository's root");
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." => return refuse("has '..' in it"),
            part if part != part.trim() => return refuse("has a name with a space at its end"),
            "**" if parts.last() == Some(&"**") => {}
            part => parts.push(part),
        }
    }
    // `src*/` names folders, so what is in them.
    let folders = text.ends_with('/')
        && parts
            .last()
            .is_some_and(|name| has_wildcard(name) && *name != "**");
    if parts.is_empty() || folders {
        parts.push("**");
    }
    Ok(parts.join("/"))
}

fn clean_paths(raw: &[String]) -> Result<Vec<String>, String> {
    let mut paths: Vec<String> = Vec::new();
    for path in raw {
        let path = clean_path(path)?;
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    if paths.len() > MAX_PATHS {
        return Err(format!(
            "authority_invalid: a limit names at most {MAX_PATHS} paths"
        ));
    }
    let bytes = serde_json::to_string(&paths).map_or(usize::MAX, |json| json.len());
    if bytes > MAX_PATHS_JSON_BYTES {
        return Err(format!(
            "authority_invalid: the paths of a limit take {bytes} bytes and may take {MAX_PATHS_JSON_BYTES}; name folders instead of files"
        ));
    }
    Ok(paths)
}

impl AuthorityRequest {
    fn is_empty(&self) -> bool {
        self.paths.as_ref().is_none_or(Vec::is_empty)
            && self.read_only.is_none()
            && self.ttl_minutes.is_none()
    }

    /// This request with its paths cleaned. Refuses a path that is protected from agents or leads
    /// out of the repository, which the receiver could never edit. Looks at the disk, so call it
    /// before the bus lock is taken.
    pub(super) fn checked(&self, repo: &Path) -> Result<Self, String> {
        let paths = self.paths.as_deref().map(clean_paths).transpose()?;
        if let Some(path) = paths
            .iter()
            .flatten()
            .find(|path| is_protected_path(repo, path))
        {
            return Err(format!(
                "authority_invalid: path {path:?} is protected from agents or leads out of the repository"
            ));
        }
        if let Some(minutes) = self.ttl_minutes {
            if !(1..=MAX_TTL_MINUTES).contains(&minutes) {
                return Err(format!(
                    "authority_invalid: a limit holds for 1 to {MAX_TTL_MINUTES} minutes"
                ));
            }
        }
        Ok(Self {
            paths,
            ..self.clone()
        })
    }
}

/// The names of a cleaned pattern. One without wildcards also covers what is under it.
fn names_of(pattern: &str) -> Vec<&str> {
    let mut names: Vec<&str> = pattern.split('/').collect();
    if !has_wildcard(pattern) {
        names.push("**");
    }
    names
}

/// Whether every path `child` matches is one `parent` matches, both as the names between their
/// slashes. Only what can be shown name by name counts, so a `false` may be a pattern this cannot
/// follow. The work is bounded by the product of the two lengths.
fn covers(parent: &[&str], child: &[&str]) -> bool {
    let one = |name: &str, under: &str| {
        name == under || name == "*" || (!has_wildcard(under) && glob_match(name, under))
    };
    let end = child.len();
    // Whether the names of `parent` looked at so far, from its end, cover `child` from each place.
    let mut covered = vec![false; end + 1];
    covered[end] = true;
    for name in parent.iter().rev() {
        let mut next = vec![false; end + 1];
        for at in (0..=end).rev() {
            next[at] = if *name == "**" {
                covered[at] || (at < end && next[at + 1])
            } else {
                at < end && child[at] != "**" && one(name, child[at]) && covered[at + 1]
            };
        }
        covered = next;
    }
    covered[0]
}

/// Whether the repository-relative file `target` is one of `paths`. A pattern that is not in the
/// spelling [`clean_path`] gives was not written by this build and matches nothing.
fn allows_path(paths: &[String], target: &str) -> bool {
    let names: Vec<&str> = target.split('/').collect();
    let plain = names.len() <= MAX_TARGET_NAMES
        && !target.contains('\\')
        && names
            .iter()
            .all(|name| !matches!(*name, "" | "." | "..") && *name == name.trim());
    plain
        && paths.iter().take(MAX_PATHS).any(|pattern| {
            clean_path(pattern).as_deref() == Ok(pattern) && covers(&names_of(pattern), &names)
        })
}

/// Checks that `child` allows nothing `parent` does not, and for no longer. The `Err` is why not.
pub(crate) fn narrows(parent: &HandoffAuthority, child: &HandoffAuthority) -> Result<(), String> {
    if child.expires_at_ms > parent.expires_at_ms {
        return Err("it would hold longer than your own limit".into());
    }
    if child.read_only {
        return Ok(());
    }
    if parent.read_only {
        return Err("your own limit is read-only".into());
    }
    if parent.paths.is_empty() {
        return Ok(());
    }
    if child.paths.is_empty() {
        return Err("it would name no paths, and your own limit does".into());
    }
    let outside = child.paths.iter().find(|path| {
        !parent
            .paths
            .iter()
            .any(|own| covers(&names_of(own), &names_of(path)))
    });
    match outside {
        Some(path) => Err(format!(
            "{path:?} could not be shown to lie inside {}",
            parent.paths.join(", ")
        )),
        None => Ok(()),
    }
}

/// The limit an offer carries: what was asked for, held inside `limits`, which are those its
/// offerer works under. `Ok(None)` when nothing was asked and nothing limits the offerer.
pub(super) fn settle(
    asked: Option<&AuthorityRequest>,
    limits: &[Limit],
    offerer: &str,
    now: u64,
) -> Result<Option<HandoffAuthority>, String> {
    let asked = asked.filter(|asked| !asked.is_empty());
    let until = |minutes: u64| now.saturating_add(minutes.saturating_mul(60_000));
    let paths = asked
        .and_then(|asked| asked.paths.as_deref())
        .map(clean_paths)
        .transpose()?
        .unwrap_or_default();
    if limits.is_empty() {
        let Some(asked) = asked else {
            return Ok(None);
        };
        let read_only = asked.read_only.unwrap_or(false);
        if paths.is_empty() && !read_only {
            return Err(
                "authority_invalid: name authority_paths or set authority_read_only; an end time alone limits nothing"
                    .into(),
            );
        }
        return Ok(Some(HandoffAuthority {
            paths,
            read_only,
            expires_at_ms: until(asked.ttl_minutes.unwrap_or(DEFAULT_TTL_MINUTES)),
            granted_by: offerer.to_string(),
            parent_handoff: None,
        }));
    }

    let usable: Vec<&Limit> = limits.iter().filter(|limit| !limit.suspended).collect();
    let named = |limits: &[&Limit]| -> String {
        let ids: Vec<&str> = limits.iter().map(|l| l.handoff_id.as_str()).collect();
        ids.join(", ")
    };
    if usable.is_empty() {
        return Err(format!(
            "authority_refused: you work under the limited handoff {}, which is blocked; resume it with waylode_agent_handoff action 'progress' before you hand work on",
            named(&limits.iter().collect::<Vec<_>>())
        ));
    }
    if asked.is_none() && usable.len() > 1 {
        return Err(format!(
            "authority_refused: you work under several limited handoffs ({}); pass authority_paths or authority_read_only so that the offer fits inside one of them",
            named(&usable)
        ));
    }
    let mut refusals: Vec<String> = Vec::new();
    for limit in usable {
        let own = &limit.authority;
        let child = HandoffAuthority {
            paths: if paths.is_empty() {
                own.paths.clone()
            } else {
                paths.clone()
            },
            read_only: asked.and_then(|a| a.read_only).unwrap_or(own.read_only),
            expires_at_ms: match asked {
                None => own.expires_at_ms,
                Some(AuthorityRequest {
                    ttl_minutes: Some(minutes),
                    ..
                }) => until(*minutes),
                Some(_) => until(DEFAULT_TTL_MINUTES).min(own.expires_at_ms),
            },
            granted_by: offerer.to_string(),
            parent_handoff: Some(limit.handoff_id.clone()),
        };
        match narrows(own, &child) {
            Ok(()) => return Ok(Some(child)),
            Err(why) => refusals.push(format!("under handoff {}, {why}", limit.handoff_id)),
        }
    }
    Err(format!(
        "authority_refused: you may only hand on less than you were given: {}",
        refusals.join("; ")
    ))
}

/// The peer an accept by `actor` binds its handoff to. None for a word that is only a role: several
/// peers may hold it, and nothing showed which of them said it.
pub(super) fn accepter_named(peers: &[PeerRecord], actor: &str) -> Option<String> {
    match peer_of_its_own_name(peers, actor) {
        Some(peer) => Some(peer.peer_id.clone()),
        None => peers
            .iter()
            .all(|p| p.role.as_deref() != Some(actor))
            .then(|| actor.to_string()),
    }
}

/// Whether `handoff` was accepted by the session `session`, or by the peer `peer_id`, which a new
/// session of the same agent keeps (Claude Code's `/clear`).
fn taken_by(
    handoff: &AgentWorkHandoff,
    peers: &[PeerRecord],
    session: Option<&str>,
    peer_id: Option<&str>,
) -> bool {
    let same_session = match (handoff.accepted_session.as_deref(), session) {
        (Some(accepted), Some(session)) => accepted.eq_ignore_ascii_case(session),
        _ => false,
    };
    same_session
        || handoff
            .accepted_by
            .as_deref()
            .zip(peer_id)
            .is_some_and(|(accepted, peer)| is_sender(peers, accepted, peer))
}

/// Whether `actor` is who accepted `handoff`.
pub(crate) fn is_accepter(
    handoff: &AgentWorkHandoff,
    peers: &[PeerRecord],
    actor: &HandoffActor,
) -> bool {
    taken_by(
        handoff,
        peers,
        actor.session_id.as_deref().filter(|_| actor.proven),
        Some(&actor.peer_id),
    )
}

/// The limits that hold at `now` for the session `session`, or for the peer `peer_id`.
pub(super) fn authority_for_session(
    handoffs: &[AgentWorkHandoff],
    peers: &[PeerRecord],
    session: Option<&str>,
    peer_id: Option<&str>,
    now: u64,
) -> Vec<Limit> {
    let open = handoffs.iter().filter(|h| {
        matches!(
            h.status,
            HandoffStatus::Accepted | HandoffStatus::InProgress | HandoffStatus::Blocked
        )
    });
    open.filter_map(|handoff| {
        let authority = handoff.authority.as_ref()?;
        (now < authority.expires_at_ms && taken_by(handoff, peers, session, peer_id)).then(|| {
            Limit {
                handoff_id: handoff.handoff_id.clone(),
                authority: authority.clone(),
                suspended: handoff.status == HandoffStatus::Blocked,
            }
        })
    })
    .collect()
}

/// Refuses an `actor` nothing but its own word shows to be who it says, for a limited handoff.
pub(super) fn refuse_unproven(
    handoff: &AgentWorkHandoff,
    actor: &HandoffActor,
) -> Result<(), CommandError> {
    if handoff.authority.is_none() || actor.proven {
        return Ok(());
    }
    Err(CommandError::from(format!(
        "handoff_unproven: handoff '{}' carries limits, so who moves it has to be shown by its own process, and this caller's does not show it to be {}; register the session with waylode_agent_register, or ask a person to end the handoff in Waylode",
        handoff.handoff_id, actor.peer_id
    )))
}

/// Why `actor` may not move `handoff` to `next`, where who it was addressed to would allow it.
pub(super) fn refuse_unbound(
    handoff: &AgentWorkHandoff,
    peers: &[PeerRecord],
    actor: &HandoffActor,
    next: HandoffStatus,
) -> Result<(), CommandError> {
    let limited = handoff.authority.is_some();
    refuse_unproven(handoff, actor)?;
    if limited && next == HandoffStatus::Accepted && actor.session_id.is_none() {
        return Err(CommandError::from(format!(
            "handoff_unproven: handoff '{}' carries limits and is accepted by a session; register yours with waylode_agent_register and its provider_session_id first",
            handoff.handoff_id
        )));
    }
    if handoff.accepted_by.is_some() {
        if is_accepter(handoff, peers, actor) {
            return Ok(());
        }
        return Err(CommandError::from(format!(
            "handoff_accepted_by_another: {} accepted handoff '{}', so only the addressee that did may move it to {}",
            handoff.accepted_by.as_deref().unwrap_or("another peer"),
            handoff.handoff_id,
            next.as_str()
        )));
    }
    let unaccepted = handoff.status == HandoffStatus::Offered || handoff.ended_by_clock();
    if limited
        && unaccepted
        && matches!(
            next,
            HandoffStatus::InProgress | HandoffStatus::Blocked | HandoffStatus::Completed
        )
    {
        return Err(CommandError::from(format!(
            "handoff_not_accepted: handoff '{}' carries limits that hold from its acceptance; accept it before you work on it",
            handoff.handoff_id
        )));
    }
    Ok(())
}

// ── the edit guard ───────────────────────────────────────────────────────────────────

/// Whether any handoff of the repository whose Git folder is `common_dir` carries limits, so that
/// whoever asks about a caller need not find out who that is first.
pub(crate) fn has_limits(common_dir: &Path) -> bool {
    let path = common_dir.join(LANES_SUBDIR).join(HANDOFFS_FILE);
    read_json_bounded::<HandoffsState>(&path, STATE_FILE_CAP)
        .is_ok_and(|state| state.handoffs.iter().any(|h| h.authority.is_some()))
}

/// The limits on `session` in the repository whose Git folder is `common_dir`, read without the
/// bus lock: a writer replaces a file whole. The `Err` is why they are not known.
pub(crate) fn limits_on_session(
    common_dir: &Path,
    session: &str,
    now: u64,
) -> Result<Vec<Limit>, String> {
    let lanes = common_dir.join(LANES_SUBDIR);
    let state: HandoffsState = read_json_bounded(&lanes.join(HANDOFFS_FILE), STATE_FILE_CAP)
        .map_err(CommandError::into_message)?;
    let is_session = |value: &serde_json::Value| {
        value["authority"].is_object()
            && value["accepted_session"]
                .as_str()
                .is_some_and(|accepted| accepted.eq_ignore_ascii_case(session))
    };
    if let Some(id) = state
        .unread
        .iter()
        .find(|row| is_session(row))
        .and_then(super::unread_handoff_id)
    {
        return Err(format!(
            "handoff '{id}' was recorded by a newer Waylode in a form this build cannot read"
        ));
    }
    if state.handoffs.iter().all(|h| h.authority.is_none()) {
        return Ok(Vec::new());
    }
    if session.is_empty() {
        return Err("the call names no session".into());
    }
    let peers = read_json_bounded::<PeersState>(&lanes.join(PEERS_FILE), STATE_FILE_CAP)
        .map_err(CommandError::into_message);
    let known = peers.as_ref().map_or(&[][..], |state| &state.peers);
    let peer = known
        .iter()
        .find(|p| {
            p.provider_session_id
                .as_deref()
                .is_some_and(|sid| sid.eq_ignore_ascii_case(session))
        })
        .map(|p| p.peer_id.as_str());
    let limits = authority_for_session(&state.handoffs, known, Some(session), peer, now);
    match peers {
        // Its own session is on no record, and whether its peer is on one cannot be told.
        Err(why) if limits.is_empty() => Err(why),
        _ => Ok(limits),
    }
}

/// Whether one of `limits` allows an edit of `target`, a path relative to their repository;
/// `None` is a file outside it.
pub(crate) fn allows_edit(limits: &[Limit], target: Option<&str>) -> bool {
    limits.iter().any(|limit| {
        let authority = &limit.authority;
        !limit.suspended
            && !authority.read_only
            && (authority.paths.is_empty()
                || target.is_some_and(|target| allows_path(&authority.paths, target)))
    })
}

/// What an edit that [`allows_edit`] did not allow is refused with.
pub(crate) fn refusal(limits: &[Limit], shown: &str) -> String {
    let each: Vec<String> = limits
        .iter()
        .map(|limit| {
            let until = crate::grants::capability::epoch_secs_to_iso8601(
                limit.authority.expires_at_ms / 1000,
            );
            let allowed = if limit.suspended {
                "is blocked, so no edit is allowed until you resume it with action 'progress'"
                    .to_string()
            } else if limit.authority.read_only {
                "is read-only".to_string()
            } else {
                format!("allows edits only in {}", limit.authority.paths.join(", "))
            };
            format!("handoff {} {allowed} (until {until})", limit.handoff_id)
        })
        .collect();
    format!(
        "Waylode refused this edit of {shown}, because of work this session accepted: {}. Work inside that limit, or end the \
         handoff with waylode_agent_handoff: action 'complete' when the work is done, 'fail' when it \
         cannot be done inside the limit ('decline' turns down one you have not accepted). Its \
         offerer can make a new offer with other authority_paths.",
        each.join("; ")
    )
}

// ── claims that come back ────────────────────────────────────────────────────────────

/// Files whose lane claims [`return_moved_claims`] took from a receiver. The file-claims log
/// follows once the bus lock is released.
pub(super) struct ReturnedClaims {
    files: Vec<String>,
    /// Every name the receiver's claims may be logged under.
    holders: Vec<String>,
    /// The offerer's peer id, session and checkout, or nobody when it is gone.
    to: Option<(String, Option<String>, String)>,
}

/// Gives back the claims that limited handoffs moved, for those that ended or whose limit's time
/// has passed: to the offerer while it is registered and has not ended, else to nobody. Only what
/// the receiver still holds goes, so what it released or passed on is left alone. Call it under
/// the bus lock with the changed `state`, before that is written. It never fails the write: what
/// could not be given back stays marked and is tried again by the next one.
pub(super) fn return_moved_claims(
    lanes_dir: &Path,
    repo_path: &str,
    state: &mut HandoffsState,
    now: u64,
) -> Vec<ReturnedClaims> {
    let due: Vec<usize> = (0..state.handoffs.len())
        .filter(|&i| {
            let h = &state.handoffs[i];
            let passed = |a: &HandoffAuthority| a.expires_at_ms <= now;
            h.claims_moved && (h.status.is_terminal() || h.authority.as_ref().is_some_and(passed))
        })
        .take(MAX_RETURNS_PER_WRITE)
        .collect();
    if due.is_empty() {
        return Vec::new();
    }
    let claims_path = lanes_dir.join(CLAIMS_FILE);
    let moved = (|| -> Result<Vec<ReturnedClaims>, CommandError> {
        let mut claims: ClaimsState = read_json_bounded(&claims_path, STATE_FILE_CAP)?;
        let peers: PeersState = read_json_bounded(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP)?;
        let returned: Vec<ReturnedClaims> = due
            .iter()
            .filter_map(|&i| {
                let handoff = &state.handoffs[i];
                return_claims_of(
                    handoff,
                    &mut claims,
                    &peers.peers,
                    lanes_dir,
                    repo_path,
                    now,
                )
            })
            .collect();
        if !returned.is_empty() {
            claims.lanes.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
            let bytes = extras::encode(&claims_path, STATE_FILE_CAP, &claims, None)?;
            write_durable_atomic_0600(&claims_path, &bytes).map_err(|e| {
                CommandError::from(format!("cannot write {}: {e}", claims_path.display()))
            })?;
        }
        Ok(returned)
    })();
    match moved {
        Ok(returned) => {
            for i in due {
                state.handoffs[i].claims_moved = false;
            }
            returned
        }
        Err(_) => {
            log::warn!(
                target: "agent_bus",
                "the claims of a limited handoff that ended could not be given back; the next handoff write tries again"
            );
            Vec::new()
        }
    }
}

/// [`return_moved_claims`] for one handoff. `None` when its receiver holds none of them any more.
fn return_claims_of(
    handoff: &AgentWorkHandoff,
    claims: &mut ClaimsState,
    peers: &[PeerRecord],
    lanes_dir: &Path,
    repo_path: &str,
    now: u64,
) -> Option<ReturnedClaims> {
    let receiver = handoff.accepted_by.as_deref().unwrap_or(&handoff.to_peer);
    let receiver_record = find_peer_for_selector(peers, receiver);
    let (mut files, mut symbols) = (BTreeSet::new(), BTreeSet::new());
    let mut holders: BTreeSet<String> = [receiver.to_string()].into();
    if let Some(record) = receiver_record {
        holders.insert(record.peer_id.clone());
        holders.extend(record.provider_session_id.clone());
        holders.extend(record.run_id.clone());
    }
    claims.lanes.retain_mut(|lane| {
        if !lane_matches_peer(lane, receiver, receiver_record) {
            return true;
        }
        let mut took = false;
        for (held, handed, offered, taken) in [
            (
                &mut lane.claimed_files,
                &mut lane.handed_over_files,
                &handoff.files,
                &mut files,
            ),
            (
                &mut lane.claimed_symbols,
                &mut lane.handed_over_symbols,
                &handoff.symbols,
                &mut symbols,
            ),
        ] {
            held.retain(|item| {
                let goes = offered.contains(item);
                if goes {
                    taken.insert(item.clone());
                    took = true;
                }
                !goes
            });
            handed.retain(|item| !offered.contains(item));
        }
        if !took {
            return true;
        }
        lane.file_symbols
            .retain(|file, _| !handoff.files.contains(file));
        lane.updated_at_ms = now;
        holders.insert(lane.agent_id.clone());
        holders.extend(lane.session_id.clone());
        !(lane.claimed_files.is_empty()
            && lane.claimed_symbols.is_empty()
            && lane.sparse_cone.is_empty())
    });
    if files.is_empty() && symbols.is_empty() {
        return None;
    }
    let to = find_peer_for_selector(peers, &handoff.from_peer)
        .filter(|offerer| !peer_has_ended(peers, offerer))
        .and_then(|offerer| {
            give_to(
                offerer, claims, &files, &symbols, lanes_dir, repo_path, handoff, now,
            )
        });
    let holders = holders
        .into_iter()
        .flat_map(|name| [format!("lane:{name}"), name])
        .collect();
    Some(ReturnedClaims {
        files: files.into_iter().collect(),
        holders,
        to,
    })
}

/// Adds the items to the lane of `offerer`, and names who now holds them. `None`, with nothing
/// added, when its lane has no room or its branch is being restacked.
#[allow(clippy::too_many_arguments)]
fn give_to(
    offerer: &PeerRecord,
    claims: &mut ClaimsState,
    files: &BTreeSet<String>,
    symbols: &BTreeSet<String>,
    lanes_dir: &Path,
    repo_path: &str,
    handoff: &AgentWorkHandoff,
    now: u64,
) -> Option<(String, Option<String>, String)> {
    let at = claims
        .lanes
        .iter()
        .position(|lane| lane_matches_peer(lane, &handoff.from_peer, Some(offerer)));
    let mut lane = match at {
        Some(at) => claims.lanes[at].clone(),
        None => {
            if claims.lanes.len() >= crate::tool_config::fleet_limits().max_active_lanes {
                return None;
            }
            let worktree = Some(offerer.worktree_path.trim())
                .filter(|path| !path.is_empty())
                .unwrap_or(repo_path)
                .to_string();
            AgentLaneClaim {
                agent_id: offerer.peer_id.clone(),
                branch: offerer
                    .branch
                    .clone()
                    .or_else(|| super::head_branch_from_metadata(Path::new(&worktree)))
                    .unwrap_or_else(|| "main".to_string()),
                worktree_path: Some(worktree),
                sparse_cone: Vec::new(),
                claimed_files: Vec::new(),
                claimed_symbols: Vec::new(),
                file_symbols: BTreeMap::new(),
                updated_at_ms: now,
                expires_at_ms: None,
                owner_pid: offerer.pid,
                owner_proc_start_ns: offerer.proc_start_ns,
                owner_proc_identity: offerer.proc_identity.clone(),
                session_id: offerer.provider_session_id.clone(),
                handed_over_files: Vec::new(),
                handed_over_symbols: Vec::new(),
            }
        }
    };
    let worktree = lane
        .worktree_path
        .clone()
        .unwrap_or_else(|| repo_path.to_string());
    restack_hold::refuse_held(lanes_dir, Some(&lane.branch), Some(&worktree)).ok()?;
    for (held, given) in [
        (&mut lane.claimed_files, files),
        (&mut lane.claimed_symbols, symbols),
    ] {
        held.extend(given.iter().cloned());
        held.sort();
        held.dedup();
        if held.len() > MAX_CLAIMED_ITEMS {
            return None;
        }
    }
    lane.updated_at_ms = now;
    lane.expires_at_ms = Some(now.saturating_add(LANE_CLAIM_TTL_MS));
    let holder = (lane.agent_id.clone(), lane.session_id.clone(), worktree);
    match at {
        Some(at) => claims.lanes[at] = lane,
        None => claims.lanes.push(lane),
    }
    Some(holder)
}

/// Has the file-claims log follow `returned`. It has a lock of its own, which is never taken inside
/// the bus lock, so call this after that one is released.
pub(super) fn log_returned_claims(repo: &Path, returned: Vec<ReturnedClaims>, now: u64) {
    use crate::insights::claims::{release_file_claims, transfer_file_claims_with_holders};
    for claims in returned.into_iter().filter(|c| !c.files.is_empty()) {
        let logged = match &claims.to {
            Some((peer, session, worktree)) => transfer_file_claims_with_holders(
                repo,
                &claims.holders,
                peer,
                session.as_deref(),
                Path::new(worktree),
                &claims.files,
                now,
            ),
            None => {
                let holders: Vec<&str> = claims.holders.iter().map(String::as_str).collect();
                release_file_claims(repo, &holders, &claims.files, now)
            }
        };
        if logged.is_err() {
            log::warn!(
                target: "agent_bus",
                "the lane claims of a limited handoff were given back, but the file-claims log could not be updated"
            );
        }
    }
}

#[cfg(test)]
#[path = "authority_tests.rs"]
mod tests;
