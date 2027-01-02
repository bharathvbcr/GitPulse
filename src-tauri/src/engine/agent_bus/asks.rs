// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Answering and withdrawing the asks of a thread.
//!
//! An answer goes to whoever asked, so the row names them: a row with no recipient is a
//! broadcast, which an agent's inbox leaves out unless it asks for those. Who asked is read under
//! the bus lock, in the same step that writes the answer, so an ask that arrives or is withdrawn
//! meanwhile is not answered by mistake.

use super::identity::{
    answers_for_role, is_sender, peer_named, peer_of_its_own_name, role_sender_note,
};
use super::*;

/// What [`answer_open_ask`] or [`post_persons_reply`] wrote.
#[derive(Debug, Clone)]
pub struct AskAnswer {
    /// The answer, once for each agent that gets it.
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

/// The newest ask of an agent that still waits on the thread of `row`, which was just stored and may
/// have ended others, and whether that row ended a newer one of an agent. `None` for a row that ends
/// no ask, and when the bus cannot be read. A person's own ask is none to tell that person about.
#[cfg(any(test, feature = "gui"))]
pub(super) fn still_waiting(
    lanes_dir: &Path,
    row: &AgentBusMessage,
) -> Option<(AgentBusMessage, bool)> {
    if !closes_open_ask(&row.kind) {
        return None;
    }
    // Every write replaces the file whole, so this waits for no lock.
    let state = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE)).ok()?;
    let thread = thread_of(row);
    let open = open_asks(state.messages.iter().filter(|m| thread_of(m) == thread));
    let of_an_agent = |ask: &AgentBusMessage| !is_reserved_person_name(&ask.from_agent);
    let newest = open.into_iter().rfind(|ask| of_an_agent(ask))?;
    let ended = row.closes.as_deref().unwrap_or_default();
    let ended_newer = state
        .messages
        .iter()
        .any(|m| m.seq > newest.seq && ended.contains(&m.seq) && of_an_agent(m));
    Some((newest.clone(), ended_newer))
}

/// What [`AgentBusMessage::closes`] is to say on the row `prepared` becomes, on a thread with
/// `rows`. Only for a row that can end an ask, or is one. `None` for an ask that replaces none.
///
/// An ask replaces the one its asker had open, unless both are copies of one send. A reply names whose ask it answers, and ends that
/// one; one with no recipient ends them all. A result does the same, and ends the ask of its own
/// sender too: that is how a delegator calls off what it asked for. Who a withdrawal ends the asks
/// of is [`withdraws`]. A person's reply says itself what it ends: see [`persons_rows`].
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

/// One row of an answer that is about to be stored.
#[derive(Debug, PartialEq, Eq)]
struct AnswerRow {
    to: Option<String>,
    /// The job of the ask it answers.
    job_id: Option<String>,
    /// The asks it ends. `None` leaves that to [`closed_by`].
    closes: Option<Vec<u64>>,
}

impl AnswerRow {
    fn to(to: Option<String>, job_id: Option<String>) -> Self {
        Self {
            to,
            job_id,
            closes: None,
        }
    }
}

/// The row of `rows` that goes to whoever asked `ask`, added when there is none.
fn row_for_asker<'r>(
    rows: &'r mut Vec<AnswerRow>,
    peers: &[PeerRecord],
    ask: &AgentBusMessage,
) -> &'r mut AnswerRow {
    let asker = peer_of_its_own_name(peers, &ask.from_agent)
        .map_or_else(|| ask.from_agent.clone(), |p| p.peer_id.clone());
    let known = rows
        .iter()
        .position(|row| row.to.as_deref() == Some(asker.as_str()));
    let at = known.unwrap_or_else(|| {
        rows.push(AnswerRow::to(Some(asker), ask.job_id.clone()));
        rows.len() - 1
    });
    &mut rows[at]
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
    let post = AnswerPost {
        origin,
        from_agent,
        thread_key,
        kind: "reply",
        body: answer_body,
        branch: None,
        labels,
    };
    store_answer(repo_path, post, |thread, peers, from| {
        let own = |ask: &AgentBusMessage| is_sender(peers, &ask.from_agent, from);
        let open = open_asks(thread.iter().copied());
        let last_ask = thread
            .iter()
            .copied()
            .rfind(|m| m.kind == "ask" && !own(m))
            .filter(|_| open.is_empty());
        let mut rows = Vec::new();
        for ask in open.into_iter().filter(|ask| !own(ask)).chain(last_ask) {
            row_for_asker(&mut rows, peers, ask);
        }
        if rows.is_empty() {
            rows.push(AnswerRow::to(None, None));
        }
        rows
    })
}

/// Which asks open on its thread a person's reply ends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReplyEnds {
    /// Those that wait for a person: an agent put them to a person or to nobody in particular.
    #[default]
    WaitingForAPerson,
    /// Every ask of somebody else, also one that an agent put to another agent: the person used
    /// the answer form of an ask.
    AskedByOthers,
    /// Every ask, the person's own too: the person is done with the thread.
    All,
}

/// How a person's reply on a thread is meant.
#[derive(Debug, Clone, Copy, Default)]
pub struct PersonsReply<'a> {
    /// Whom the app addressed it to: the thread's first sender, who need not be the one that waits
    /// and may be the person. `None` or a person's name addresses the thread.
    pub to: Option<&'a str>,
    pub ends: ReplyEnds,
}

/// The one rule for what a person's reply (or note, which ends nothing) ends and who gets it.
/// `thread` holds the thread's rows, oldest first.
///
/// | Ask open on the thread               | [`WaitingForAPerson`] | [`AskedByOthers`] | [`All`] |
/// |--------------------------------------|-----------------------|-------------------|---------|
/// | an agent's, to a person or to nobody | ended                 | ended             | ended   |
/// | an agent's, to another agent         | left open             | ended             | ended   |
/// | the person's own, whoever it was to  | left open             | left open         | ended   |
///
/// The copies of an ask sent to several at once are one ask: one that went to a person, as any of
/// them, is ended with every copy.
///
/// An ask of an earlier build, or one stored under a role, is read the same way. One addressed to a
/// group, such as `all`, was handed to no agent and is one to nobody.
///
/// The reply goes to whoever asked an ask it ends, to whom an ended ask of the person's own was put,
/// and to the agent it names. If that is nobody, it goes to the agent that last wrote on the thread
/// or that a person last wrote to there. An answer form sent after the ask ended goes to whoever
/// asked last, as an agent's answer does. With no agent on the thread the row names nobody.
///
/// [`WaitingForAPerson`]: ReplyEnds::WaitingForAPerson
/// [`AskedByOthers`]: ReplyEnds::AskedByOthers
/// [`All`]: ReplyEnds::All
fn persons_rows(
    thread: &[&AgentBusMessage],
    peers: &[PeerRecord],
    from: &str,
    kind: &str,
    reply: PersonsReply<'_>,
) -> Vec<AnswerRow> {
    let same = |a: &str, b: &str| is_sender(peers, a, b) || is_sender(peers, b, a);
    let is_person = |name: &str| is_reserved_person_name(name) || same(name, from);
    let is_group = |name: &str| is_group_selector(name) || split_groups::is_split_selector(name);
    let open = open_asks(thread.iter().copied());
    let copy_ends = |ask: &AgentBusMessage| match reply.ends {
        ReplyEnds::All => true,
        ReplyEnds::AskedByOthers => !is_person(&ask.from_agent),
        ReplyEnds::WaitingForAPerson => {
            let to = ask.to_agent.as_deref();
            !is_person(&ask.from_agent) && to.is_none_or(|to| is_person(to) || is_group(to))
        }
    };
    let ends = |ask: &AgentBusMessage| {
        copy_ends(ask)
            || open.iter().any(|copy| {
                one_send(copy.send_id.as_deref(), ask.send_id.as_deref()) && copy_ends(copy)
            })
    };
    let (own, others): (Vec<&AgentBusMessage>, Vec<&AgentBusMessage>) = open
        .iter()
        .copied()
        .filter(|ask| closes_open_ask(kind) && ends(ask))
        .partition(|ask| is_person(&ask.from_agent));

    let mut rows: Vec<AnswerRow> = Vec::new();
    for ask in others {
        let row = row_for_asker(&mut rows, peers, ask);
        row.closes.get_or_insert_with(Vec::new).push(ask.seq);
    }
    if reply.ends == ReplyEnds::AskedByOthers && rows.is_empty() {
        let mut asks = thread.iter().copied().filter(|m| m.kind == "ask");
        if let Some(ask) = asks.rfind(|ask| !is_person(&ask.from_agent)) {
            row_for_asker(&mut rows, peers, ask);
        }
    }

    // One agent gets one copy, also when a row has it by a role that is only its own.
    let reader = |name: &str| peer_named(peers, name).map(|p| p.peer_id.as_str());
    let add = |rows: &mut Vec<AnswerRow>, name: &str, job_id: Option<String>| {
        let has_it =
            |to: &str| same(to, name) || (reader(to).is_some() && reader(to) == reader(name));
        if !rows
            .iter()
            .any(|row| row.to.as_deref().is_some_and(&has_it))
        {
            let to = peer_of_its_own_name(peers, name)
                .map_or_else(|| name.to_string(), |p| p.peer_id.clone());
            rows.push(AnswerRow::to(Some(to), job_id));
        }
    };
    let agent = |name: Option<&str>| -> Option<String> {
        name.map(str::trim)
            .filter(|name| !name.is_empty() && !is_person(name))
            .map(str::to_string)
    };
    for ask in &own {
        if let Some(asked) = agent(ask.to_agent.as_deref()).filter(|name| !is_group(name)) {
            add(&mut rows, &asked, ask.job_id.clone());
        }
    }
    if let Some(named) = agent(reply.to) {
        add(&mut rows, &named, None);
    }
    if rows.is_empty() {
        let last = |name: Option<&str>| {
            agent(name)
                .filter(|name| !is_reserved_steward_name(name) && !is_reserved_gitpulse_name(name))
                .filter(|name| !is_group(name))
        };
        let last_agent = thread.iter().rev().find_map(|m| {
            last(Some(m.from_agent.as_str())).or_else(|| last(m.to_agent.as_deref()))
        });
        match last_agent {
            Some(name) => add(&mut rows, &name, None),
            None => rows.push(AnswerRow::to(None, None)),
        }
    }
    if closes_open_ask(kind) {
        for row in &mut rows {
            row.closes.get_or_insert_with(Vec::new);
        }
        // With the last copy, so that the thread is not settled before everyone has theirs.
        if let Some(closes) = rows.last_mut().and_then(|row| row.closes.as_mut()) {
            closes.extend(own.iter().map(|ask| ask.seq));
        }
    }
    rows
}

/// Posts a person's reply on a thread, or a note there: see [`persons_rows`].
pub fn post_persons_reply(
    repo_path: &str,
    from_agent: &str,
    thread_key: &str,
    kind: &str,
    body: &str,
    branch: Option<&str>,
    reply: PersonsReply<'_>,
) -> Result<AskAnswer, CommandError> {
    let post = AnswerPost {
        origin: MessageOrigin::Person,
        from_agent,
        thread_key,
        kind,
        body,
        branch,
        labels: MessageLabels::default(),
    };
    store_answer(repo_path, post, |thread, peers, from| {
        persons_rows(thread, peers, from, kind, reply)
    })
}

/// What every row of an answer has in common.
struct AnswerPost<'a> {
    origin: MessageOrigin,
    from_agent: &'a str,
    thread_key: &'a str,
    kind: &'a str,
    body: &'a str,
    branch: Option<&'a str>,
    labels: MessageLabels,
}

/// The one writer of answers. `rows_for` is given the thread, the registry and the sender as they
/// are under the bus lock, and says which rows to store: at least one.
fn store_answer(
    repo_path: &str,
    post: AnswerPost<'_>,
    rows_for: impl FnOnce(&[&AgentBusMessage], &[PeerRecord], &str) -> Vec<AnswerRow>,
) -> Result<AskAnswer, CommandError> {
    let clean_thread_key = sanitize_token("thread_key", post.thread_key, 80)?;
    let mut prepared = prepare_bus_message(
        post.origin,
        post.from_agent,
        None,
        Some(&clean_thread_key),
        post.kind,
        post.body,
        post.branch,
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
        true,
        false,
        post.labels,
    )?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let answer = with_bus_lock(&lanes_dir, true, || {
        let state = load_messages_for_write(&lanes_dir, &lanes_dir.join(MESSAGES_FILE))?;
        let peers: PeersState = read_json_bounded(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP)?;
        let thread: Vec<&AgentBusMessage> = state
            .messages
            .iter()
            .filter(|m| thread_of(m) == clean_thread_key)
            .collect();
        let open_ask = !open_asks(thread.iter().copied()).is_empty();
        let mut messages: Vec<AgentBusMessage> = Vec::new();
        let mut incomplete = None;
        let rows = rows_for(&thread, &peers.peers, &prepared.from);
        for row in rows {
            // One answer is one turn, however many it reaches: the copies take its hop.
            if let Some(first) = messages.first() {
                prepared.derive_hops = false;
                prepared.hop = first.hop.unwrap_or(prepared.hop);
            }
            let mut stored = PreparedBusMessage {
                to: row.to,
                closes: row.closes,
                ..prepared.clone()
            };
            if row.job_id.is_some() {
                stored.labels.job_id = row.job_id;
            }
            match append_bus_message_in_lock(&lanes_dir, stored) {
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
            open_ask,
            incomplete,
        })
    })?;
    for message in &answer.messages {
        show_in_app_inbox(&lanes_dir, message);
    }
    record_message_rows(repo_path, &lanes_dir, post.origin, &answer.messages);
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
    for message in &done.messages {
        show_in_app_inbox(&lanes_dir, message);
    }
    record_message_rows(repo_path, &lanes_dir, origin, &done.messages);
    Ok(done)
}
