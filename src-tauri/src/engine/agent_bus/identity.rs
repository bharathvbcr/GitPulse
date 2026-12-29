// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Names on the agent bus: what may be one, who holds it, and which peers a selector means.
//!
//! A peer has one durable id, a unique callsign, a role it may share and the job it is on. All of
//! it is what the peer says about itself. It helps an agent choose whom to ask and grants
//! nothing: moving a handoff, taking a claim and acknowledging mail are judged elsewhere, by the
//! caller's process.
//!
//! Three rules live here so that every entry point applies the same ones:
//! 1. [`identity_token`]: a name is text a reader sees in full. A hidden or control character is
//!    refused, because a display that drops it would show another agent's name.
//! 2. [`name_clash`]: a new name cannot be one another peer already answers to.
//! 3. [`selector_class_of`] and [`resolve_peer_class`]: the group selectors, matched before any
//!    single peer, which is why none of their spellings can be registered as a name.

use super::{
    canonical_provider, is_reserved_gitpulse_name, is_reserved_person_name,
    is_reserved_steward_name, providers_match, sanitize_token, PeerRecord, PeerResolutionError,
    ReconciledPeer, MAX_FANOUT_TARGETS,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};

/// Longest callsign, in bytes.
pub const MAX_CALLSIGN_LEN: usize = 32;
/// Longest job id, in bytes.
pub const MAX_JOB_ID_LEN: usize = 64;
/// Longest role, in bytes.
pub(super) const MAX_ROLE_LEN: usize = 64;
/// Most earlier ids one peer keeps answering to.
pub(super) const MAX_FORMER_IDS: usize = 4;
/// Longest peer id, in bytes.
const MAX_PEER_ID_LEN: usize = 128;

/// Prefixes that select a group or another host, so no name may start with one.
const RESERVED_PREFIXES: [&str; 6] = ["provider:", "split:", "role:", "job:", "remote:", "@"];

/// Provider names a bare selector already means, so a callsign cannot be one.
const PROVIDER_NAMES: [&str; 10] = [
    "claude",
    "agy",
    "antigravity",
    "codex",
    "cursor",
    "grok",
    "opencode",
    "gemini",
    "copilot",
    "manvi",
];

/// Whether a reader could miss `c` in a name: a control character, a line or paragraph
/// separator, or one the displays drop ([`crate::alerts::text::is_hidden`]).
fn is_unseen(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') || crate::alerts::text::is_hidden(c)
}

/// Whether `value` holds a character a reader could miss (see [`is_unseen`]).
pub(crate) fn has_unseen_character(value: &str) -> bool {
    value.chars().any(is_unseen)
}

/// [`sanitize_token`] for a value that names someone or something on the bus. The hook that
/// shows a message drops hidden characters, so a name carrying one would read as the name
/// without it, and pass every check that compares it exactly.
pub(super) fn identity_token(
    label: &str,
    value: &str,
    max_len: usize,
) -> Result<String, CommandError> {
    let clean = sanitize_token(label, value, max_len)?;
    if has_unseen_character(&clean) {
        return Err(CommandError::from(format!(
            "{label} must not contain hidden or control characters"
        )));
    }
    Ok(clean)
}

/// Why `name` cannot be a peer id, callsign or role: it reads as a selector.
pub(super) fn reserved_selector(name: &str) -> Option<&'static str> {
    let lower = name.trim().to_ascii_lowercase();
    if lower == "all" {
        return Some("is the broadcast selector");
    }
    RESERVED_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        .then_some(
            "starts like a selector ('provider:', 'split:', 'role:', 'job:', 'remote:' or '@')",
        )
}

/// A callsign as it is stored: lower case, `[a-z][a-z0-9-]{1,31}`, and no word that already
/// means something else. The `Err` is why not, to follow the name in a sentence.
pub(super) fn callsign_from(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim().to_ascii_lowercase();
    if let Some(why) = reserved_selector(&name) {
        return Err(why);
    }
    let mut bytes = name.bytes();
    let shaped = bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && (2..=MAX_CALLSIGN_LEN).contains(&name.len())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !shaped {
        return Err("must be 2 to 32 characters: a letter first, then letters, digits or '-'");
    }
    if is_reserved_person_name(&name)
        || is_reserved_steward_name(&name)
        || is_reserved_gitpulse_name(&name)
    {
        return Err("is reserved");
    }
    if PROVIDER_NAMES.contains(&name.as_str()) {
        return Err("is the name of a provider");
    }
    Ok(name)
}

/// Whether `value` is a job id: `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`.
#[must_use]
pub fn is_valid_job_id(value: &str) -> bool {
    value.len() <= MAX_JOB_ID_LEN
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// `raw` as a job id, or a refusal that says what one is.
pub(super) fn job_id_from(raw: &str) -> Result<String, CommandError> {
    let clean = raw.trim();
    if is_valid_job_id(clean) {
        return Ok(clean.to_string());
    }
    Err(CommandError::from(format!(
        "job_id_invalid: a job id is 1 to {MAX_JOB_ID_LEN} letters, digits, '.', '_' or '-', starting with a letter or digit"
    )))
}

/// The job id of a task key: the key itself when it is one, else its usable characters with a
/// short hash of the whole key. Two long keys that share a beginning stay two jobs, which a
/// plain cut would merge. `None` only for a blank key.
#[must_use]
pub fn job_id_for_task(task_key: &str) -> Option<String> {
    let key = task_key.trim();
    if key.is_empty() {
        return None;
    }
    if is_valid_job_id(key) {
        return Some(key.to_string());
    }
    let hash = short_hash(key);
    let room = MAX_JOB_ID_LEN - hash.len() - 1;
    let mut head = String::new();
    for c in key.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '.' | '_') {
            c
        } else {
            '-'
        };
        // One '-' per run, and none at the start, where a job id needs a letter or digit.
        if (c == '-' && head.ends_with('-')) || (head.is_empty() && !c.is_ascii_alphanumeric()) {
            continue;
        }
        head.push(c);
        if head.len() == room {
            break;
        }
    }
    let head = head.trim_end_matches(['-', '.', '_']);
    let head = if head.is_empty() { "job" } else { head };
    Some(format!("{head}-{hash}"))
}

/// Twelve hex characters of the SHA-256 of `value`: enough that two keys of one repository do
/// not meet by accident. Not a secret and not proof of anything.
pub(crate) fn short_hash(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `id` when it fits a peer id, else its beginning and a hash of the whole.
pub(super) fn fitted_peer_id(id: String) -> String {
    if id.len() <= MAX_PEER_ID_LEN {
        return id;
    }
    let hash = short_hash(&id);
    let mut end = MAX_PEER_ID_LEN - hash.len() - 1;
    while !id.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}-{hash}", &id[..end])
}

/// The provider session a registration names, in the form its mailbox directory has, or `None`
/// when it names none. Providers other than Claude Code and Antigravity use ids that are not
/// UUIDs. What Waylode itself hands out is no provider session: a terminal pane's id (which it
/// also exports as `WAYLODE_SESSION_ID`) and the `pid-<n>` stand-in of a peer without one.
pub(crate) fn provider_session_key(raw: &str, terminal_id: Option<&str>) -> Option<String> {
    let key = crate::agent_mailbox::session_key(raw.trim()).ok()?;
    let stand_in = ["pid-", "term-", "wterm-"]
        .iter()
        .any(|prefix| key.starts_with(prefix));
    let is_pane = terminal_id.is_some_and(|tid| tid.trim().eq_ignore_ascii_case(&key));
    (!stand_in && !is_pane).then_some(key)
}

/// Whether `name` is the `<provider>:<session>` form of this peer's own session.
pub(super) fn is_session_form(p: &PeerRecord, name: &str) -> bool {
    let Some(sid) = p.provider_session_id.as_deref() else {
        return false;
    };
    name.split_once(':').is_some_and(|(prov, rest)| {
        rest.eq_ignore_ascii_case(sid) && providers_match(&p.provider, prov)
    })
}

/// Whether `name` is one of this peer's exact ids: its peer id, session (bare or as
/// `<provider>:<session>`), terminal, run, or an id it was registered under before.
pub(super) fn answers_to_id(p: &PeerRecord, name: &str) -> bool {
    p.peer_id == name
        || p.provider_session_id
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
        || is_session_form(p, name)
        || p.terminal_session_id.as_deref() == Some(name)
        || p.run_id.as_deref() == Some(name)
        || p.former_ids.iter().any(|id| id == name)
}

impl PeerRecord {
    /// Whether nobody chose this peer's id: it is still the one its session gives.
    pub(crate) fn has_automatic_id(&self) -> bool {
        names_session_of(self, &self.peer_id)
    }
}

/// Whether `p` is only in the pane or run `name` names, and `name` is no id of the peer itself.
pub(super) fn only_runs_in(p: &PeerRecord, name: &str) -> bool {
    (p.terminal_session_id.as_deref() == Some(name) || p.run_id.as_deref() == Some(name))
        && p.peer_id != name
        && !p.former_ids.iter().any(|id| id == name)
        && !names_session_of(p, name)
}

/// Whether `name` spells this peer's own session, bare or as `<provider>:<session>`.
fn names_session_of(p: &PeerRecord, name: &str) -> bool {
    is_session_form(p, name)
        || p.provider_session_id
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
}

/// The callsign `target` spells, with or without `@`, or `None` when it cannot be one.
pub(super) fn spelled_callsign(target: &str) -> Option<String> {
    let clean = target.trim();
    let name = clean.strip_prefix('@').unwrap_or(clean);
    (!name.is_empty()).then(|| name.to_ascii_lowercase())
}

/// Whether `target` is this peer's callsign, with or without `@`.
pub(crate) fn answers_to_callsign(p: &PeerRecord, target: &str) -> bool {
    p.callsign.is_some() && p.callsign == spelled_callsign(target)
}

/// Whether `name` is this peer's own: one of its exact ids or its callsign, and not a role or
/// branch that others may have too.
pub(crate) fn answers_to_name(p: &PeerRecord, name: &str) -> bool {
    answers_to_id(p, name) || answers_to_callsign(p, name)
}

/// The one registered peer `name` stands for: the holder of that exact id, then of that callsign,
/// else the only peer in that role. A role several peers hold names none of them.
pub(super) fn peer_named<'a>(peers: &'a [PeerRecord], name: &str) -> Option<&'a PeerRecord> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    peer_of_its_own_name(peers, name).or_else(|| {
        let mut holders = peers.iter().filter(|p| p.role.as_deref() == Some(name));
        let first = holders.next()?;
        holders.next().is_none().then_some(first)
    })
}

/// [`peer_named`] for the names that are a peer's own: how the sender on a row is looked up.
///
/// A row usually has its sender's peer id. It has a bare word when nobody was registered under it,
/// when the caller could not be tied to the peer in that role, and when an older build stored the
/// role an agent called itself. Neither the row nor the peer's record says which: no session is on
/// the row and no time on the role. So the word is nobody's but a peer's that has it as its own
/// name, and an agent that wrote under its role is not told apart from one that took that role
/// later ([`role_sender_note`]).
pub(super) fn peer_of_its_own_name<'a>(
    peers: &'a [PeerRecord],
    name: &str,
) -> Option<&'a PeerRecord> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    peers
        .iter()
        .find(|p| p.peer_id == name)
        .or_else(|| peers.iter().find(|p| answers_to_id(p, name)))
        .or_else(|| peers.iter().find(|p| answers_to_callsign(p, name)))
}

/// Every name a stored row may carry for the peer `name` stands for: what a list limited to one
/// agent matches. Rows keep the peer id, so asking for a callsign, or for a role one peer holds,
/// has to find those; a role several hold finds only the rows that say that word.
pub(super) fn names_on_rows(peers: &[PeerRecord], name: &str) -> BTreeSet<String> {
    let mut names = super::expand_peer_aliases(&[name.to_string()], peers);
    if let Some(peer) = peer_named(peers, name) {
        names.extend(super::expand_peer_aliases(
            std::slice::from_ref(&peer.peer_id),
            peers,
        ));
        names.extend(peer.callsign.clone());
    }
    names
}

/// Whether `actor` may act for whoever `stored` names as the addressee of a message or a handoff:
/// by its peer id, an earlier one, its session or its callsign. A sender could always address a
/// role, and whoever holds one may answer for it, but only while the word is nobody's own name. A
/// terminal or run id is what a peer says it runs in and authorizes nothing. `actor` has to name
/// one peer.
pub(crate) fn acts_for(peers: &[PeerRecord], stored: &str, actor: &str) -> bool {
    is_sender(peers, stored, actor)
        || peer_named(peers, actor).is_some_and(|p| {
            is_stored_as(p, stored.trim()) || answers_for_role(peers, p, stored.trim())
        })
}

/// Whether `stored` is a name this peer's rows carry.
fn is_stored_as(p: &PeerRecord, stored: &str) -> bool {
    p.peer_id == stored
        || p.former_ids.iter().any(|id| id == stored)
        || names_session_of(p, stored)
        || answers_to_callsign(p, stored)
}

/// Whether `p` holds the role `stored`, and the word is nobody's own name.
pub(super) fn answers_for_role(peers: &[PeerRecord], p: &PeerRecord, stored: &str) -> bool {
    p.role.as_deref() == Some(stored) && !peers.iter().any(|other| answers_to_name(other, stored))
}

/// Whether `actor` is who `stored` names as the sender of a message or a handoff. As
/// [`acts_for`], but holding the word as a role does not show who sent it: see
/// [`peer_of_its_own_name`].
pub(crate) fn is_sender(peers: &[PeerRecord], stored: &str, actor: &str) -> bool {
    let (stored, actor) = (stored.trim(), actor.trim());
    if stored == actor
        || peer_of_its_own_name(peers, actor).is_some_and(|p| is_stored_as(p, stored))
    {
        return true;
    }
    // One session, spelled one way on the row and another by the actor.
    super::alias_matches_set(
        stored,
        &super::expand_peer_aliases(&[actor.to_string()], peers),
    )
}

/// What the refusal of `actor` ends with when the sender `stored` is its role: it may be the one
/// that sent the row, so it is told why that is not enough and who can still take the row back.
/// Empty for anyone else.
pub(crate) fn role_sender_note(peers: &[PeerRecord], stored: &str, actor: &str) -> &'static str {
    let in_role = peer_of_its_own_name(peers, actor)
        .is_some_and(|p| answers_for_role(peers, p, stored.trim()));
    if !in_role || is_sender(peers, stored, actor) {
        return "";
    }
    "; that name is your role, which another agent may have had too, so it does not show that you sent this. If you sent it before Waylode was updated, ask the person to take it back in the agent inbox"
}

/// `raw` as a callsign, or `None` when it cannot be one.
pub(crate) fn as_callsign(raw: &str) -> Option<String> {
    callsign_from(raw).ok()
}

/// What a new name is going to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NameUse {
    /// A peer, session, terminal or run id.
    Id,
    Callsign,
    Role,
}

/// How a peer already answers to a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HeldAs {
    Id,
    Callsign,
    Role,
    Branch,
}

impl HeldAs {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Callsign => "callsign",
            Self::Role => "role",
            Self::Branch => "branch",
        }
    }
}

/// How `p` already answers to `name`, when that keeps another peer from taking it as `wanted`.
/// Roles are shared, so a role clashes only with ids and callsigns. A callsign is resolved before
/// roles and branches, so taking one of those would capture the mail sent to it.
pub(super) fn name_clash(p: &PeerRecord, name: &str, wanted: NameUse) -> Option<HeldAs> {
    if answers_to_id(p, name)
        || (wanted == NameUse::Callsign && p.peer_id.eq_ignore_ascii_case(name))
    {
        return Some(HeldAs::Id);
    }
    if p.callsign
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case(name))
    {
        return Some(HeldAs::Callsign);
    }
    let same = |held: &Option<String>| {
        held.as_deref().is_some_and(|h| {
            h == name || (wanted == NameUse::Callsign && h.eq_ignore_ascii_case(name))
        })
    };
    match wanted {
        NameUse::Role => None,
        _ if same(&p.role) => Some(HeldAs::Role),
        NameUse::Callsign if same(&p.branch) => Some(HeldAs::Branch),
        _ => None,
    }
}

/// `name` with the first of `-2`, `-3`, ... that `taken` does not hold, cut so the whole stays
/// within `max_len`.
pub(super) fn first_free(
    name: &str,
    max_len: usize,
    taken: &dyn Fn(&str) -> bool,
) -> Option<String> {
    (2..=999usize).find_map(|n| {
        let suffix = format!("-{n}");
        let mut end = name.len().min(max_len.saturating_sub(suffix.len()));
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        let candidate = format!("{}{suffix}", name[..end].trim_end_matches('-'));
        (!taken(&candidate)).then_some(candidate)
    })
}

/// The callsign a peer id has when nobody chose one. It is computed from the id alone, so a
/// record an older build rewrote without its callsign gets the same one back.
///
/// Changing either word list, or its order, renames every agent that did not choose a name.
fn callsign_for(peer_id: &str) -> String {
    let digest = Sha256::digest(peer_id.as_bytes());
    format!(
        "{}-{}",
        ADJECTIVES[usize::from(digest[0]) % ADJECTIVES.len()],
        ANIMALS[usize::from(digest[1]) % ANIMALS.len()]
    )
}

/// [`callsign_for`] with a suffix when `taken` already holds it.
pub(super) fn derived_callsign(peer_id: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let name = callsign_for(peer_id);
    if !taken(&name) {
        return name;
    }
    first_free(&name, MAX_CALLSIGN_LEN, taken).unwrap_or(name)
}

/// Gives every record without a callsign its derived one, in id order, clear of every name in
/// the registry. Records that have one keep it.
pub(super) fn fill_callsigns<'a>(records: impl Iterator<Item = &'a mut PeerRecord>) {
    let mut records: Vec<&mut PeerRecord> = records.collect();
    if records.iter().all(|p| p.callsign.is_some()) {
        return;
    }
    let mut taken: HashSet<String> = HashSet::new();
    for p in &records {
        taken.extend(
            [
                Some(p.peer_id.as_str()),
                p.callsign.as_deref(),
                p.role.as_deref(),
                p.terminal_session_id.as_deref(),
                p.run_id.as_deref(),
                p.provider_session_id.as_deref(),
                p.branch.as_deref(),
            ]
            .into_iter()
            .flatten()
            .chain(p.former_ids.iter().map(String::as_str))
            .map(str::to_ascii_lowercase),
        );
    }
    records.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
    for p in records {
        if p.callsign.is_none() {
            let name = derived_callsign(&p.peer_id, &|n| taken.contains(n));
            taken.insert(name.clone());
            p.callsign = Some(name);
        }
    }
}

/// A selector that names a group of peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectorClass {
    /// `provider:<name>`, as the canonical provider name.
    Provider(String),
    /// `role:<name>`.
    Role(String),
    /// `job:<id>`, as a job id.
    Job(String),
}

/// The group `target` selects, or `None` when it is not a group selector. The one place these
/// prefixes are read. A prefix with nothing after it selects no group.
#[must_use]
pub fn selector_class_of(target: &str) -> Option<SelectorClass> {
    let clean = target.trim();
    let (head, rest) = clean.split_once(':')?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    if head.eq_ignore_ascii_case("provider") {
        Some(SelectorClass::Provider(canonical_provider(rest)))
    } else if head.eq_ignore_ascii_case("role") {
        Some(SelectorClass::Role(rest.to_string()))
    } else if head.eq_ignore_ascii_case("job") {
        job_id_for_task(rest).map(SelectorClass::Job)
    } else {
        None
    }
}

/// Whether `target` reaches a group rather than one peer: `all` or a class. `split:mine` is the
/// split groups' own ([`super::split_groups::is_split_selector`]).
#[must_use]
pub fn is_group_selector(target: &str) -> bool {
    target.trim().eq_ignore_ascii_case("all") || selector_class_of(target).is_some()
}

/// The job a peer is on: the one it named, else the task it named, as a job id.
pub(crate) fn job_of(p: &PeerRecord) -> Option<String> {
    p.job_id
        .clone()
        .or_else(|| p.current_task_id.as_deref().and_then(job_id_for_task))
}

/// Whether a peer is on `job` (see [`job_of`]).
pub(crate) fn is_on_job(p: &PeerRecord, job: &str) -> bool {
    job_of(p).is_some_and(|id| id == job)
}

/// The peer a sender's name stands for: the holder of that exact id or callsign, else the only
/// live holder of that role. A role several live peers hold names none of them.
fn sender_among<'a>(peers: &'a [ReconciledPeer], from: &str) -> Option<&'a ReconciledPeer> {
    if from.is_empty() {
        return None;
    }
    // The peer id first: a terminal or run id is one that several peers can share.
    if let Some(p) = peers
        .iter()
        .find(|p| p.record.peer_id == from)
        .or_else(|| peers.iter().find(|p| answers_to_id(&p.record, from)))
        .or_else(|| peers.iter().find(|p| answers_to_callsign(&p.record, from)))
    {
        return Some(p);
    }
    let mut holders = peers
        .iter()
        .filter(|p| p.liveness == "live" && p.record.role.as_deref() == Some(from));
    let first = holders.next()?;
    holders.next().is_none().then_some(first)
}

/// Every live peer except the sender, who is left out as the peer it is and not by a role
/// another peer may share.
#[must_use]
pub fn live_peers_except(peers: &[ReconciledPeer], from_peer: &str) -> Vec<ReconciledPeer> {
    let sender = sender_among(peers, from_peer.trim()).map(|p| p.record.peer_id.as_str());
    peers
        .iter()
        .filter(|p| p.liveness == "live" && Some(p.record.peer_id.as_str()) != sender)
        .cloned()
        .collect()
}

/// Resolves a group selector ([`selector_class_of`]) to every live peer in it except the sender.
///
/// The sender is left out as the peer it is, not by its role: one reviewer can reach the other
/// reviewers. It fails closed: a group with nobody live in it is an error, and one larger than
/// [`MAX_FANOUT_TARGETS`] is [`PeerResolutionError::TooManyTargets`], never a silent empty or
/// truncated send. A role is matched without regard to case, because the group form is an
/// explicit request for everyone who does that work.
pub fn resolve_peer_class(
    peers: &[ReconciledPeer],
    target: &str,
    from_peer: &str,
) -> Result<Vec<ReconciledPeer>, PeerResolutionError> {
    let target = target.trim().to_string();
    let Some(class) = selector_class_of(&target) else {
        return Err(PeerResolutionError::NotFound { target });
    };
    let mut matched = live_peers_except(peers, from_peer);
    matched.retain(|p| match &class {
        SelectorClass::Provider(name) => providers_match(&p.record.provider, name),
        SelectorClass::Role(name) => p
            .record
            .role
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case(name)),
        SelectorClass::Job(id) => is_on_job(&p.record, id),
    });
    if matched.is_empty() {
        return Err(match class {
            SelectorClass::Provider(provider) => {
                PeerResolutionError::NoLiveProviderPeers { target, provider }
            }
            SelectorClass::Role(role) => PeerResolutionError::NoLiveRolePeers { target, role },
            SelectorClass::Job(job_id) => PeerResolutionError::NoLiveJobPeers { target, job_id },
        });
    }
    if matched.len() > MAX_FANOUT_TARGETS {
        return Err(PeerResolutionError::TooManyTargets {
            target,
            matched: matched.len(),
            cap: MAX_FANOUT_TARGETS,
        });
    }
    Ok(matched)
}

/// What a message says about its sender and its work, beside the sender's peer id. All of it is
/// the sender's own claim.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageLabels {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_callsign: Option<String>,
    /// The one-line form of the change brief on the message, for a reader that is shown the text
    /// only. Taken from the stored message, never from a caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// The kind of the message, for a mailbox copy that outlasts its bus row. Taken from the
    /// stored message, never from a caller, and missing on a copy that an older build left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

impl MessageLabels {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.job_id.is_none()
            && self.from_role.is_none()
            && self.from_callsign.is_none()
            && self.change.is_none()
            && self.kind.is_none()
    }

    /// The labels a stored message carries.
    #[must_use]
    pub fn on(message: &super::AgentBusMessage) -> Self {
        Self {
            job_id: message.job_id.clone(),
            from_role: message.from_role.clone(),
            from_callsign: message.from_callsign.clone(),
            change: message
                .change_brief
                .as_ref()
                .map(crate::insights::change_brief::ChangeBrief::headline),
            kind: Some(message.kind.clone()),
        }
    }

    /// The labels a peer's own record gives its messages. The job is the one the peer is listed
    /// under ([`job_of`]).
    #[must_use]
    pub fn of(peer: &PeerRecord) -> Self {
        Self {
            job_id: job_of(peer),
            from_role: peer.role.clone(),
            from_callsign: peer.callsign.clone(),
            change: None,
            kind: None,
        }
    }

    /// Checks every label, reading a blank one as none.
    pub(super) fn checked(self) -> Result<Self, CommandError> {
        let given = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
        Ok(Self {
            job_id: given(self.job_id).map(|j| job_id_from(&j)).transpose()?,
            from_role: given(self.from_role)
                .map(|r| identity_token("from_role", &r, MAX_ROLE_LEN))
                .transpose()?,
            from_callsign: given(self.from_callsign)
                .map(|c| identity_token("from_callsign", &c, MAX_CALLSIGN_LEN))
                .transpose()?,
            change: None,
            kind: None,
        })
    }
}

const ADJECTIVES: [&str; 64] = [
    "amber", "ashen", "azure", "bold", "brave", "bright", "brisk", "bronze", "calm", "cedar",
    "clever", "cobalt", "copper", "coral", "crimson", "crisp", "dapper", "dusky", "eager", "early",
    "ember", "fair", "fleet", "frosty", "gentle", "gilded", "golden", "granite", "hardy", "hazel",
    "indigo", "ivory", "jade", "jolly", "keen", "kind", "lively", "lucid", "lunar", "maple",
    "mellow", "misty", "noble", "ochre", "olive", "opal", "pearl", "plucky", "proud", "quick",
    "quiet", "rapid", "russet", "sable", "silver", "solar", "steady", "stout", "sunny", "swift",
    "tidal", "velvet", "vivid", "witty",
];

const ANIMALS: [&str; 64] = [
    "badger", "bear", "beaver", "bison", "bobcat", "camel", "condor", "cougar", "crane", "crow",
    "deer", "dingo", "dolphin", "eagle", "egret", "elk", "falcon", "ferret", "finch", "fox",
    "gecko", "gibbon", "goose", "hare", "hawk", "heron", "ibex", "ibis", "jackal", "jaguar", "jay",
    "kestrel", "koala", "lark", "lemur", "lion", "llama", "lynx", "magpie", "marmot", "marten",
    "moose", "newt", "ocelot", "orca", "osprey", "otter", "owl", "panda", "panther", "pelican",
    "puffin", "quail", "rabbit", "raven", "robin", "salmon", "seal", "sparrow", "stork", "swan",
    "tapir", "turtle", "walrus",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: &str, provider: &str, role: Option<&str>) -> ReconciledPeer {
        serde_json::from_value(serde_json::json!({
            "peer_id": id, "provider": provider, "surface": "terminal",
            "worktree_path": "/r", "turn_state": "running", "updated_at_ms": 1,
            "role": role, "liveness": "live",
        }))
        .unwrap()
    }

    #[test]
    fn a_name_with_a_character_nobody_sees_is_refused() {
        for bad in [
            "claude:a\u{200b}",
            "us\u{2060}er",
            "a\nb",
            "a\u{1b}b",
            "a\u{2028}b",
            "a\u{2029}b",
            "a\u{202e}b",
        ] {
            let err = identity_token("peer_id", bad, 128).unwrap_err();
            assert!(err.message().contains("hidden or control"), "{bad:?}");
        }
        // Every other script is a name like any other.
        for fine in ["claude:a", "prüfer", "レビュー", "two words"] {
            assert_eq!(identity_token("role", fine, 64).unwrap(), fine);
        }
    }

    #[test]
    fn selector_words_are_never_names() {
        for word in [
            "all",
            "ALL",
            " all ",
            "provider:claude",
            "Role:reviewer",
            "job:T-7",
            "split:mine",
            "remote:abc",
            "@otter",
        ] {
            assert!(reserved_selector(word).is_some(), "{word}");
            assert!(callsign_from(word).is_err(), "{word}");
        }
        for name in ["claude:1", "allan", "roles", "reviewer"] {
            assert!(reserved_selector(name).is_none(), "{name}");
        }
    }

    #[test]
    fn a_callsign_is_a_short_plain_word() {
        assert_eq!(callsign_from(" Amber-Otter ").unwrap(), "amber-otter");
        assert_eq!(callsign_from("a1").unwrap(), "a1");
        let longest = "a".repeat(MAX_CALLSIGN_LEN);
        assert!(callsign_from(&longest).is_ok());
        for bad in [
            "",
            "a",
            "1a",
            "-a",
            "a_b",
            "a b",
            "ä1",
            "user",
            "developer",
            "gitpulse",
            "waylode",
            "manvi-steward",
            "waylode-steward",
            "claude",
            "grok",
            &format!("{longest}a"),
        ] {
            assert!(callsign_from(bad).is_err(), "{bad}");
        }
    }

    /// The names of agents that chose none. A change here renames them all.
    #[test]
    fn a_derived_callsign_never_changes_for_an_id() {
        let free = |_: &str| false;
        let first = derived_callsign("claude:11111111-1111-4111-8111-111111111111", &free);
        assert_eq!(
            first,
            derived_callsign("claude:11111111-1111-4111-8111-111111111111", &free)
        );
        assert!(callsign_from(&first).is_ok(), "{first}");
        let hash = Sha256::digest(b"codex:pid-7");
        assert_eq!(
            derived_callsign("codex:pid-7", &free),
            format!(
                "{}-{}",
                ADJECTIVES[usize::from(hash[0]) % 64],
                ANIMALS[usize::from(hash[1]) % 64]
            )
        );
        let taken = |n: &str| n == first || n == format!("{first}-2");
        assert_eq!(
            derived_callsign("claude:11111111-1111-4111-8111-111111111111", &taken),
            format!("{first}-3")
        );
    }

    #[test]
    fn the_word_lists_hold_distinct_words_that_make_valid_callsigns() {
        for list in [ADJECTIVES, ANIMALS] {
            assert_eq!(list.iter().collect::<HashSet<_>>().len(), 64);
            assert!(list.iter().all(|w| callsign_from(w).is_ok()));
        }
        let longest = |list: [&str; 64]| list.iter().map(|w| w.len()).max().unwrap();
        // Room for "-", the second word and "-999".
        assert!(longest(ADJECTIVES) + longest(ANIMALS) + 5 <= MAX_CALLSIGN_LEN);
    }

    #[test]
    fn every_task_key_has_one_job_id_and_a_valid_one_is_its_own() {
        for valid in ["T-7", "7", "a.b_c-d", &"x".repeat(64)] {
            assert_eq!(job_id_for_task(valid).as_deref(), Some(valid));
        }
        assert_eq!(job_id_for_task(" T-7 ").as_deref(), Some("T-7"));
        assert!(job_id_for_task("  ").is_none());
        let long = "a".repeat(80);
        let other = format!("{long}b");
        let (one, two) = (
            job_id_for_task(&long).unwrap(),
            job_id_for_task(&other).unwrap(),
        );
        assert_ne!(one, two, "keys that differ past the cut stay two jobs");
        for key in [
            long.as_str(),
            other.as_str(),
            "owner/repo#12",
            "::",
            "タスク",
            "-lead",
            "a b",
            &format!("{}/x", "-".repeat(90)),
        ] {
            let id = job_id_for_task(key).unwrap();
            assert!(is_valid_job_id(&id), "{key:?} gave {id:?}");
            assert_eq!(job_id_for_task(key).unwrap(), id);
            assert_eq!(job_id_for_task(&id).unwrap(), id, "a job id is stable");
        }
    }

    #[test]
    fn what_waylode_hands_out_is_no_provider_session() {
        assert_eq!(
            provider_session_key("SES_abc123", None).as_deref(),
            Some("ses_abc123")
        );
        assert!(provider_session_key("pid-12", None).is_none());
        assert!(provider_session_key("term-4-1", None).is_none());
        assert!(provider_session_key("Pane-9", Some("pane-9")).is_none());
        for bad in ["", "a/b", "..", ".x", "a:b"] {
            assert!(provider_session_key(bad, None).is_none(), "{bad}");
        }
    }

    #[test]
    fn group_selectors_are_read_in_one_place() {
        assert_eq!(
            selector_class_of(" Provider:Antigravity "),
            Some(SelectorClass::Provider("agy".into()))
        );
        assert_eq!(
            selector_class_of("ROLE:Reviewer"),
            Some(SelectorClass::Role("Reviewer".into()))
        );
        assert_eq!(
            selector_class_of("job:T-7"),
            Some(SelectorClass::Job("T-7".into()))
        );
        for one in [
            "role:",
            "job: ",
            "claude:x",
            "reviewer",
            "roles:x",
            "split:mine",
        ] {
            assert_eq!(selector_class_of(one), None, "{one}");
        }
        assert!(is_group_selector("All") && is_group_selector("job:1"));
    }

    #[test]
    fn a_role_group_reaches_every_live_holder_but_the_sender() {
        let mut peers = vec![
            peer("claude:1", "claude", Some("reviewer")),
            peer("claude:2", "claude", Some("Reviewer")),
            peer("codex:3", "codex", Some("reviewer")),
            peer("codex:4", "codex", None),
        ];
        peers.push(ReconciledPeer {
            liveness: "resumable".into(),
            ..peer("claude:5", "claude", Some("reviewer"))
        });
        let ids = |sel: &str, from: &str| -> Vec<String> {
            resolve_peer_class(&peers, sel, from)
                .unwrap()
                .into_iter()
                .map(|p| p.record.peer_id)
                .collect()
        };
        // A reviewer reaches the other reviewers: it is left out as itself, not by its role.
        assert_eq!(ids("role:reviewer", "claude:1"), ["claude:2", "codex:3"]);
        // A name several hold does not say which of them is writing, so nobody is left out.
        assert_eq!(ids("role:reviewer", "reviewer").len(), 3);
        assert_eq!(ids("role:reviewer", "codex:4").len(), 3);
        for (sel, prefix) in [
            ("role:planner", "no_live_role_peers:"),
            ("job:T-7", "no_live_job_peers:"),
        ] {
            let err = resolve_peer_class(&peers, sel, "claude:1")
                .unwrap_err()
                .into_command_error()
                .into_message();
            assert!(err.starts_with(prefix), "{sel}");
            assert!(err.contains("nothing was sent"), "{sel}");
        }
    }

    #[test]
    fn a_sender_whose_id_is_another_peers_terminal_is_left_out_as_itself() {
        let on_pane = |id: &str| {
            let mut p = peer(id, "claude", None);
            p.record.terminal_session_id = Some("zz".into());
            p
        };
        let others = |peers: &[ReconciledPeer], from: &str| -> Vec<String> {
            live_peers_except(peers, from)
                .into_iter()
                .map(|p| p.record.peer_id)
                .collect()
        };
        assert_eq!(others(&[on_pane("aa"), on_pane("zz")], "zz"), ["aa"]);
        assert_eq!(others(&[on_pane("zz"), on_pane("aa")], "zz"), ["aa"]);
        // With no peer of that id, the terminal still says who is writing.
        let peers = [on_pane("aa"), peer("bb", "claude", None)];
        assert_eq!(others(&peers, "zz"), ["bb"]);
    }

    #[test]
    fn a_job_group_is_who_named_the_job_or_its_task() {
        let on = |id: &str, job: Option<&str>, task: Option<&str>| {
            let mut p = peer(id, "claude", None);
            p.record.job_id = job.map(str::to_string);
            p.record.current_task_id = task.map(str::to_string);
            p
        };
        let long = "a task whose key is a sentence";
        let peers = vec![
            on("claude:1", Some("T-7"), None),
            on("claude:2", None, Some("T-7")),
            // The job a peer names wins over the task it is doing for it.
            on("claude:3", Some("T-8"), Some("T-7")),
            on("claude:4", None, Some(long)),
            on("claude:5", None, None),
        ];
        let ids = |sel: &str| -> Vec<String> {
            resolve_peer_class(&peers, sel, "claude:5")
                .unwrap()
                .into_iter()
                .map(|p| p.record.peer_id)
                .collect()
        };
        assert_eq!(ids("job:T-7"), ["claude:1", "claude:2"]);
        assert_eq!(ids("job:T-8"), ["claude:3"]);
        assert_eq!(ids(&format!("job:{long}")), ["claude:4"]);
    }

    #[test]
    fn a_group_past_the_cap_is_refused_loudly() {
        let peers: Vec<_> = (0..=MAX_FANOUT_TARGETS)
            .map(|i| peer(&format!("claude:{i}"), "claude", Some("reviewer")))
            .collect();
        assert!(matches!(
            resolve_peer_class(&peers, "role:reviewer", "x"),
            Err(PeerResolutionError::TooManyTargets {
                matched: 33,
                cap: 32,
                ..
            })
        ));
        // The sender does not count against the cap.
        assert_eq!(
            resolve_peer_class(&peers, "role:reviewer", "claude:0")
                .unwrap()
                .len(),
            32
        );
    }

    /// A peer is found by its task's job id, so its messages carry that one too.
    #[test]
    fn a_peers_labels_carry_the_job_it_is_listed_under() {
        let mut of_task = peer("claude:1", "claude", None).record;
        of_task.current_task_id = Some("T-7".into());
        let label = |p: &PeerRecord| MessageLabels::of(p).job_id;
        assert_eq!(label(&of_task), job_id_for_task("T-7"));
        assert!(label(&of_task).is_some());
        of_task.job_id = Some("gp-9".into());
        assert_eq!(label(&of_task).as_deref(), Some("gp-9"));
    }

    #[test]
    fn labels_are_checked_and_blank_ones_are_none() {
        let labels = MessageLabels {
            job_id: Some(" T-7 ".into()),
            from_role: Some(" ".into()),
            from_callsign: Some("amber-otter".into()),
            change: None,
            kind: None,
        }
        .checked()
        .unwrap();
        assert_eq!(labels.job_id.as_deref(), Some("T-7"));
        assert_eq!(labels.from_role, None);
        for bad in [
            MessageLabels {
                job_id: Some("a b".into()),
                ..Default::default()
            },
            MessageLabels {
                from_role: Some("dev\u{200b}".into()),
                ..Default::default()
            },
        ] {
            assert!(bad.checked().is_err());
        }
    }
}
