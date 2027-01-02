// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Ledger rows for what agents send each other.
//!
//! The bus keeps 256 messages and 128 handoffs, so what caused a step would be gone from it soon
//! after. Each message, each move of a handoff and each statement and review of one gets one durable
//! row: ids, kinds and states, never a body, title, summary, claim or evidence. The rows follow the
//! bus write, outside its lock, and one that cannot be written costs the sender nothing
//! ([`crate::ledger::record`] counts it).

use super::links::{attach, Link, LinkKind, MAX_LINKS};
use crate::engine::agent_bus::identity::{is_sender, peer_of_its_own_name};
use crate::engine::agent_bus::statements::Statement;
use crate::engine::agent_bus::{
    AgentBusMessage, AgentWorkHandoff, HandoffStatus, MessageOrigin, PeerRecord,
};
use crate::engine::handoff::THREAD_PREFIX;
use crate::ledger::{bindings, record, ActorKind, Draft, Outcome};
use serde_json::{json, Value};

/// One row for each message an agent or a person sent. `object` is its `msg_id`.
pub const MESSAGE_ACTION: &str = "agent.message";
/// One row for each move of a handoff. `object` is its `handoff_id`.
pub const HANDOFF_ACTION: &str = "agent.handoff";
/// One row when a statement is sent and one for each review of it. `object` is its id.
pub const STATEMENT_ACTION: &str = "agent.statement";

/// The session the peer `name` was registered with, when that is known.
fn session_of(peers: &[PeerRecord], name: &str) -> Option<String> {
    peer_of_its_own_name(peers, name).and_then(|peer| peer.provider_session_id.clone())
}

/// The handoffs `peer` has accepted and not ended: what it does now, it may do because of them.
fn worked_on<'a>(
    handoffs: &'a [AgentWorkHandoff],
    peers: &'a [PeerRecord],
    peer: &'a str,
    session: Option<&'a str>,
) -> impl Iterator<Item = &'a AgentWorkHandoff> + 'a {
    handoffs.iter().filter(move |h| {
        let taken = matches!(
            h.status,
            HandoffStatus::Accepted | HandoffStatus::InProgress | HandoffStatus::Blocked
        );
        // An older build records no accepter: there the addressee is the one at work.
        let worker = h.accepted_by.as_deref().unwrap_or(&h.to_peer);
        taken
            && (is_sender(peers, worker, peer)
                || session.is_some_and(|session| {
                    let later = h.later_sessions.iter();
                    h.accepted_session
                        .iter()
                        .chain(later)
                        .any(|own| own == session)
                }))
    })
}

fn actor_kind(origin: MessageOrigin) -> ActorKind {
    match origin {
        MessageOrigin::Person => ActorKind::Human,
        MessageOrigin::SystemSteward => ActorKind::System,
        MessageOrigin::Agent | MessageOrigin::RemoteAgent => ActorKind::Agent,
    }
}

/// `commit` when it is an object id. A person may have typed anything there.
fn object_id(commit: Option<&str>) -> Option<String> {
    commit
        .filter(|id| matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_string)
}

fn append(repo_path: &str, mut draft: Draft, mut detail: Value, links: &[Link]) {
    attach(&mut detail, links);
    draft.detail_json = Some(detail.to_string());
    // A checkout whose ledger cannot be found has its loss counted under its own path.
    match bindings::repository_address(repo_path) {
        Ok(address) => {
            draft.worktree_path = (address.worktree != address.anchor).then_some(address.worktree);
            draft.repo_path = address.anchor;
        }
        Err(_) => draft.repo_path = repo_path.to_string(),
    }
    record(draft);
}

/// Records that `message` was stored.
pub(crate) fn record_message(
    repo_path: &str,
    origin: MessageOrigin,
    message: &AgentBusMessage,
    peers: &[PeerRecord],
    handoffs: &[AgentWorkHandoff],
) {
    let msg_id = message
        .msg_id
        .clone()
        .unwrap_or_else(|| format!("msg-{}", message.seq));
    let from_session = session_of(peers, &message.from_agent);
    let to_peer = message.to_agent.as_deref();
    let about = message
        .thread_key
        .as_deref()
        .and_then(|key| key.strip_prefix(THREAD_PREFIX));

    let answers = message.caused_by.as_deref();
    let mut links: Vec<Link> = answers
        .and_then(|id| Link::new(LinkKind::Message, id))
        .into_iter()
        .collect();
    let mut at_work: Vec<&AgentWorkHandoff> = worked_on(
        handoffs,
        peers,
        &message.from_agent,
        from_session.as_deref(),
    )
    .collect();
    // The one the message is about first: the list of links is cut at its end.
    at_work.sort_by_key(|h| Some(h.handoff_id.as_str()) != about);
    links.extend(
        at_work
            .iter()
            .filter_map(|h| Link::new(LinkKind::Handoff, &h.handoff_id)),
    );
    let detail = json!({
        "kind": message.kind,
        "thread_key": message.thread_key,
        "from_peer": message.from_agent,
        "to_peer": to_peer,
        "from_session": from_session,
        "to_session": to_peer.and_then(|to| session_of(peers, to)),
        "hop": message.hop,
        "handoff_id": about,
    });
    let draft = Draft {
        actor_kind: Some(actor_kind(origin)),
        actor_id: Some(message.from_agent.clone()),
        session_id: from_session,
        action: MESSAGE_ACTION.to_string(),
        object: Some(msg_id),
        outcome: Some(Outcome::Ok),
        ..Default::default()
    };
    append(repo_path, draft, detail, &links);
}

/// Records where `handoff` stands now. `actor` moved it there; nobody when its time ran out.
pub(crate) fn record_handoff(
    repo_path: &str,
    origin: MessageOrigin,
    actor: Option<&str>,
    handoff: &AgentWorkHandoff,
    peers: &[PeerRecord],
) {
    let from_session = session_of(peers, &handoff.from_peer);
    // Once somebody accepted it, they are the receiver, whoever it was sent to.
    let receiver = handoff.accepted_by.as_deref().unwrap_or(&handoff.to_peer);
    let to_session = handoff
        .later_sessions
        .last()
        .or(handoff.accepted_session.as_ref())
        .cloned()
        .or_else(|| session_of(peers, receiver));
    let offered = handoff.status == HandoffStatus::Offered;
    // An offer comes from the limits its offerer worked under; everything after it, from the offer.
    let link = if offered {
        handoff
            .authority
            .as_ref()
            .and_then(|a| a.parent_handoff.as_deref())
            .and_then(|parent| Link::new(LinkKind::Handoff, parent))
    } else {
        Link::new(LinkKind::Message, &handoff.handoff_id)
    };
    let detail = json!({
        "status": handoff.status.as_str(),
        "from_peer": handoff.from_peer,
        "to_peer": handoff.to_peer,
        "from_session": from_session,
        "to_session": to_session,
        // The sessions its receiver went on in: one that wrote nothing is named nowhere else.
        "later_sessions": handoff.later_sessions,
        "closed_by": handoff.closed_by,
        "closer_proven": handoff.closed_by_proven,
        "verified": handoff.verified,
        "commits_ahead": handoff.commits_ahead,
        "has_authority": handoff.authority.is_some(),
    });
    let draft = Draft {
        actor_kind: Some(match actor {
            Some(_) => actor_kind(origin),
            None => ActorKind::System,
        }),
        actor_id: actor.map(str::to_string),
        session_id: actor.and_then(|actor| session_of(peers, actor)),
        task_id: handoff.task_id.clone(),
        action: HANDOFF_ACTION.to_string(),
        object: Some(handoff.handoff_id.clone()),
        outcome: Some(if handoff.status == HandoffStatus::Failed {
            Outcome::Failed
        } else {
            Outcome::Ok
        }),
        before_ref: object_id(handoff.base_commit.as_deref()),
        after_ref: object_id(handoff.head_commit.as_deref()),
        ..Default::default()
    };
    append(repo_path, draft, detail, link.as_slice());
}

/// Records that `statement` was `made` or `reviewed` by `actor`, and how it stands now. `tainted` is
/// how many others rest on it while it is refuted.
pub(crate) fn record_statement(
    repo_path: &str,
    event: &str,
    actor: &str,
    actor_session: Option<&str>,
    statement: &Statement,
    tainted: usize,
    peers: &[PeerRecord],
) {
    let mut links: Vec<Link> = statement
        .derived_from
        .iter()
        .filter_map(|id| Link::new(LinkKind::Statement, id))
        .collect();
    // A statement may have more sources than a row has links. Its handoff is always among them.
    if let Some(handoff) = Link::new(LinkKind::Handoff, &statement.handoff_id) {
        links.insert(links.len().min(MAX_LINKS - 1), handoff);
    }
    let to_peer = statement.to_peer.as_deref();
    let detail = json!({
        "event": event,
        "status": statement.verdict().as_str(),
        "handoff_id": statement.handoff_id,
        "side": statement.side,
        "derived_from": statement.derived_from,
        "tainted": tainted,
        "from_peer": statement.by_peer,
        "to_peer": to_peer,
        "from_session": statement.by_session,
        "to_session": to_peer.and_then(|to| session_of(peers, to)),
    });
    let draft = Draft {
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some(actor.to_string()),
        session_id: actor_session.map(str::to_string),
        action: STATEMENT_ACTION.to_string(),
        object: Some(statement.id.clone()),
        outcome: Some(Outcome::Ok),
        ..Default::default()
    };
    append(repo_path, draft, detail, &links);
}

#[cfg(test)]
#[path = "agent_rows_tests.rs"]
mod tests;
