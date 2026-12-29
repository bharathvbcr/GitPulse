// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Answering and withdrawing the asks of a thread.
//!
//! An answer goes to whoever asked, so the row names them: a row with no recipient is a
//! broadcast, which an agent's inbox leaves out unless it asks for those. Who asked is read under
//! the bus lock, in the same step that writes the answer, so an ask that arrives or is withdrawn
//! meanwhile is not answered by mistake.

use super::identity::{answers_for_role, is_sender, peer_of_its_own_name, role_sender_note};
use super::*;

/// What [`answer_open_ask`] wrote.
#[derive(Debug, Clone)]
pub struct AskAnswer {
    /// The answer, once for each agent it answers. Several rows when several agents have an ask
    /// open on the thread.
    pub messages: Vec<AgentBusMessage>,
    /// Whether the thread had an open ask. Without one the answer is still posted, to the last
    /// agent that asked there when there is one, since a thread may be followed up after its
    /// answer; the caller says so, because the thread key may also be a mistyped one.
    pub open_ask: bool,
    /// Why some of the agents that asked have no answer yet, when a row after the first could not
    /// be stored. `messages` are on the bus and still to be delivered. The other asks stay open, so
    /// answering again reaches just those.
    pub incomplete: Option<CommandError>,
}

/// What [`withdraw_open_ask`] wrote, and the asks it ended.
#[derive(Debug, Clone)]
pub struct AskWithdrawal {
    /// The withdrawal, once for each place the asks went: a row for an agent, or the one for
    /// everyone when an ask named nobody.
    pub messages: Vec<AgentBusMessage>,
    pub withdrawn: Vec<AgentBusMessage>,
    /// Why some asks are still open, when a row after the first could not be stored. Withdrawing
    /// again reaches just those.
    pub incomplete: Option<CommandError>,
}

/// What a send and a repeat of it have in common ([`AgentBusMessage::send_id`]).
pub(super) fn send_group(send_id: &str) -> &str {
    send_id.split_once('.').map_or(send_id, |(group, _)| group)
}

/// Whether two rows are copies of one send to several agents, a repeat of it included. Such asks
/// are one ask.
pub(super) fn one_send(a: Option<&str>, b: Option<&str>) -> bool {
    a.is_some() && a.map(send_group) == b.map(send_group)
}

/// The asks of one thread that nobody answered and nobody withdrew, the newest of each asker: one
/// row, or every copy of a send to several agents ([`AgentBusMessage::send_id`]).
///
/// Each row says which asks it ended ([`AgentBusMessage::closes`]). One an earlier build stored
/// does not, and ended them all.
pub(super) fn open_asks<'a>(
    rows: impl Iterator<Item = &'a AgentBusMessage>,
) -> Vec<&'a AgentBusMessage> {
    let mut open: Vec<&AgentBusMessage> = Vec::new();
    for row in rows {
        let closes = row.closes.as_deref();
        if row.kind == "ask" {
            open.retain(|ask| {
                one_send(ask.send_id.as_deref(), row.send_id.as_deref())
                    || (ask.from_agent != row.from_agent
                        && !closes.unwrap_or_default().contains(&ask.seq))
            });
            open.push(row);
        } else if closes_open_ask(&row.kind) {
            match closes {
                Some(seqs) => open.retain(|ask| !seqs.contains(&ask.seq)),
                None => open.clear(),
            }
        }
    }
    open
}

/// What [`AgentBusMessage::closes`] is to say on the row `prepared` becomes, on a thread with
/// `rows`. Only for a row that can end an ask, or is one. `None` for an ask that replaces none.
///
/// An ask replaces the one its asker had open, unless both are copies of one send. A reply names whose ask it answers, and ends that
/// one; one with no recipient ends them all. A result does the same, and ends the ask of its own
/// sender too: that is how a delegator calls off what it asked for. Who a withdrawal ends the asks
/// of is [`withdraws`].
pub(super) fn closed_by<'a>(
    rows: impl Iterator<Item = &'a AgentBusMessage>,
    peers: &[PeerRecord],
    prepared: &PreparedBusMessage,
) -> Option<Vec<u64>> {
    let (kind, from) = (prepared.msg_kind.as_str(), prepared.from.as_str());
    let same = |a: &str, b: &str| is_sender(peers, a, b) || is_sender(peers, b, a);
    // A reply may name its addressee by a role it holds. A sender's role does not say who it was.
    let answered = |asker: &str, to: &str| {
        same(asker, to)
            || peer_of_its_own_name(peers, asker)
                .is_some_and(|p| answers_for_role(peers, p, to.trim()))
    };
    let seqs: Vec<u64> = open_asks(rows)
        .into_iter()
        .filter(|ask| match (kind, prepared.to.as_deref()) {
            ("ask", _) => {
                same(&ask.from_agent, from)
                    && !one_send(ask.send_id.as_deref(), prepared.send_id.as_deref())
            }
            ("withdraw" | "withdrawn", _) => withdraws(prepared.origin, peers, from, ask),
            (_, None) => true,
            (_, Some(to)) => {
                answered(&ask.from_agent, to)
                    || (kind == crate::engine::handoff::RESULT_KIND && same(&ask.from_agent, from))
            }
        })
        .map(|ask| ask.seq)
        .collect();
    (kind != "ask" || !seqs.is_empty()).then_some(seqs)
}

/// Whether `from` may take `ask` back: whoever asked may, and a person may take back any.
fn withdraws(
    origin: MessageOrigin,
    peers: &[PeerRecord],
    from: &str,
    ask: &AgentBusMessage,
) -> bool {
    origin == MessageOrigin::Person || is_sender(peers, &ask.from_agent, from)
}

/// Posts an answer to the ask open on `thread_key` and names the asker as its recipient.
///
/// The answerer's own ask is not one it answers, so an agent that closes its own thread posts a
/// row for everyone, as before. One stored under its role is not known to be its own, and is
/// answered to that name. Each answer carries the job of the ask it answers, and the
/// answerer's own only where the ask names none. An agent's answer is a turn of the thread, so its
/// hop is derived like any other reply's: two agents that answer each other reach the thread's
/// ceiling.
pub fn answer_open_ask(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    thread_key: &str,
    answer_body: &str,
    labels: MessageLabels,
) -> Result<AskAnswer, CommandError> {
    let clean_thread_key = sanitize_token("thread_key", thread_key, 80)?;
    let mut prepared = prepare_bus_message(
        origin,
        from_agent,
        None,
        Some(&clean_thread_key),
        "reply",
        answer_body,
        None,
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
        true,
        false,
        labels,
    )?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let answer = with_bus_lock(&lanes_dir, true, || {
        let state = load_messages_for_write(&lanes_dir, &lanes_dir.join(MESSAGES_FILE))?;
        let peers: PeersState = read_json_bounded(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP)?;
        let rows = || {
            state
                .messages
                .iter()
                .filter(|m| thread_of(m) == clean_thread_key)
        };
        let from = prepared.from.clone();
        let own = |ask: &AgentBusMessage| is_sender(&peers.peers, &ask.from_agent, &from);
        let open = open_asks(rows());
        let mut askers: Vec<(String, Option<String>)> = Vec::new();
        let last_asker = || {
            rows()
                .rfind(|m| m.kind == "ask" && !own(m))
                .filter(|_| open.is_empty())
        };
        for ask in open
            .iter()
            .copied()
            .filter(|ask| !own(ask))
            .chain(last_asker())
        {
            let asker = peer_of_its_own_name(&peers.peers, &ask.from_agent)
                .map_or_else(|| ask.from_agent.clone(), |p| p.peer_id.clone());
            if !askers.iter().any(|(known, _)| *known == asker) {
                askers.push((asker, ask.job_id.clone()));
            }
        }
        let recipients: Vec<(Option<String>, Option<String>)> = if askers.is_empty() {
            vec![(None, None)]
        } else {
            askers
                .into_iter()
                .map(|(asker, job)| (Some(asker), job))
                .collect()
        };
        let mut messages: Vec<AgentBusMessage> = Vec::new();
        let mut incomplete = None;
        for (to, asked_for) in recipients {
            // One answer is one turn, however many it reaches: the copies take its hop.
            if let Some(first) = messages.first() {
                prepared.derive_hops = false;
                prepared.hop = first.hop.unwrap_or(prepared.hop);
            }
            let mut row = PreparedBusMessage {
                to,
                ..prepared.clone()
            };
            if asked_for.is_some() {
                row.labels.job_id = asked_for;
            }
            match append_bus_message_in_lock(&lanes_dir, row) {
                Ok(message) => messages.push(message),
                Err(error) if messages.is_empty() => return Err(error),
                Err(error) => {
                    incomplete = Some(error);
                    break;
                }
            }
        }
        Ok(AskAnswer {
            messages,
            open_ask: !open.is_empty(),
            incomplete,
        })
    })?;
    answer.messages.iter().for_each(show_in_app_inbox);
    Ok(answer)
}

/// Withdraws the ask `from_agent` has open on `thread_key`, every copy of it.
///
/// Only whoever asked may take an ask back, and a person may take back any. An ask stored under a
/// role is nobody's who holds it (see [`peer_of_its_own_name`]). A thread with no such
/// ask is refused: a stored withdrawal would mark an answered thread withdrawn, and a mistyped
/// key would read as done.
pub fn withdraw_open_ask(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    thread_key: &str,
    reason: &str,
    labels: MessageLabels,
) -> Result<AskWithdrawal, CommandError> {
    let clean_thread_key = sanitize_token("thread_key", thread_key, 80)?;
    let clean_reason = sanitize_token("reason", reason, 600)?;
    let body = serde_json::json!({
        "status": "withdrawn",
        "reason": clean_reason,
    })
    .to_string();
    let prepared = prepare_bus_message(
        origin,
        from_agent,
        None,
        Some(&clean_thread_key),
        "withdraw",
        &body,
        None,
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
        false,
        false,
        labels,
    )?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let done = with_bus_lock(&lanes_dir, true, || {
        let state = load_messages_for_write(&lanes_dir, &lanes_dir.join(MESSAGES_FILE))?;
        let peers: PeersState = read_json_bounded(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP)?;
        let open = open_asks(
            state
                .messages
                .iter()
                .filter(|m| thread_of(m) == clean_thread_key),
        );
        if open.is_empty() {
            return Err(CommandError::from(format!(
                "ask_not_found: thread '{clean_thread_key}' has no open ask to withdraw; nothing was posted (a handoff is cancelled with waylode_agent_handoff)"
            )));
        }
        // The withdrawal goes where each ask went. One row for all would be for everyone, which an
        // agent's inbox leaves out.
        let mut places: Vec<(Option<String>, Vec<AgentBusMessage>)> = Vec::new();
        for ask in open
            .iter()
            .filter(|ask| withdraws(origin, &peers.peers, &prepared.from, ask))
        {
            match places.iter_mut().find(|(to, _)| *to == ask.to_agent) {
                Some((_, asks)) => asks.push((*ask).clone()),
                None => places.push((ask.to_agent.clone(), vec![(*ask).clone()])),
            }
        }
        if places.is_empty() {
            let askers: Vec<&str> = open.iter().map(|ask| ask.from_agent.as_str()).collect();
            let note = askers
                .iter()
                .map(|asker| role_sender_note(&peers.peers, asker, &prepared.from))
                .find(|note| !note.is_empty())
                .unwrap_or_default();
            return Err(CommandError::from(format!(
                "ask_not_yours: the open ask on thread '{clean_thread_key}' is from {}; only its asker or a person may withdraw it{note}",
                askers.join(", ")
            )));
        }
        let mut done = AskWithdrawal {
            messages: Vec::new(),
            withdrawn: Vec::new(),
            incomplete: None,
        };
        for (to, asks) in places {
            // It is about their job, not the withdrawer's, when that is one job. One that names
            // none is shown by an inbox read for any job.
            let mut jobs: Vec<&Option<String>> = asks.iter().map(|ask| &ask.job_id).collect();
            jobs.dedup();
            let mut labels = prepared.labels.clone();
            labels.job_id = match jobs.as_slice() {
                [one] => (*one).clone(),
                _ => None,
            };
            let row = PreparedBusMessage {
                to,
                labels,
                closes: Some(asks.iter().map(|ask| ask.seq).collect()),
                ..prepared.clone()
            };
            match append_bus_message_in_lock(&lanes_dir, row) {
                Ok(message) => {
                    done.messages.push(message);
                    done.withdrawn.extend(asks);
                }
                Err(error) if done.messages.is_empty() => return Err(error),
                Err(error) => {
                    done.incomplete = Some(error);
                    break;
                }
            }
        }
        Ok(done)
    })?;
    done.messages.iter().for_each(show_in_app_inbox);
    Ok(done)
}
