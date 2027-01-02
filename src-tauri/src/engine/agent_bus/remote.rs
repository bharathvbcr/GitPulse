// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Agent messages between two clones of one repository, as packets a person's own channel moves.
//!
//! The bus ends at one git common directory. Here a send to an agent of another clone waits in an
//! outbox until [`export_packet`] puts it in a JSON packet, and [`import_packet`] posts the
//! messages of a packet on this clone's bus. Nothing here opens a connection: the bytes go
//! through `ssh`, a file or whatever else the person uses.
//!
//! Four things hold whatever a packet says:
//!
//! - **Once.** Every message goes into a replay ledger before it is posted, so one that arrives
//!   twice is delivered once, also after its row left the bus.
//! - **Never as someone else.** A message is posted from `remote:<host_id>:<peer_id>`, under a
//!   local id of its own. No id in a packet is used to look up, change or acknowledge a row.
//! - **Never an act.** Its kind is stored as `remote_<kind>`, so it closes no ask and moves no
//!   handoff; its thread has a key no local thread has; its envelope never wakes an idle agent.
//! - **Honest.** A send says `queued_for_export` until the packet is written, `exported` after
//!   that, and reads as read only when the other host's receipt says so.
//!
//! A host id is not proof of who made a packet. Whoever can write to the channel can write a
//! packet, which is why everything in one is shown as an untrusted agent's.

use super::identity::{self, has_unseen_character, short_hash, MessageLabels};
use super::{
    alias_matches_set, append_bus_message_in_lock, best_named_peer, is_reserved_gitpulse_name,
    is_reserved_person_name, is_reserved_steward_name, lanes_dir_for_repo, now_epoch_ms,
    prepare_bus_message, read_json_bounded, read_messages_readonly, sanitize_token, with_bus_lock,
    write_durable_atomic_0600, AgentBusMessage, MessageOrigin, PeerRecord, PreparedBusMessage,
    ReconciledPeer, AGENT_BUS_SCHEMA_VERSION, DEFAULT_MAX_HOPS, MAX_MESSAGE_BODY_BYTES,
    MESSAGES_FILE, STATE_FILE_CAP,
};
use crate::agent_mailbox::{valid_request_id, EnvelopeProvenance, Mailbox, MailboxError};
use crate::engine::git_cli::{find_git_root, git_captured};
use crate::insights::change_brief::ChangeBrief;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::SystemTime;

/// What every agent id of another host starts with. Reserved: no local agent can register or
/// post under it ([`identity::reserved_selector`], [`super::require_agent_sender`]).
pub const REMOTE_PREFIX: &str = "remote:";
/// What the local id of an imported message starts with. No local post can choose such an id, so
/// one on the bus was given by this file.
pub(super) const LOCAL_ID_PREFIX: &str = "rmt-";
/// What the thread key of a conversation with another host starts with.
const THREAD_PREFIX: &str = "rt:";

pub const PACKET_FORMAT: &str = "waylode-a2a-packet";
pub const PACKET_VERSION: u32 = 1;
/// Largest packet written or read.
pub const MAX_PACKET_BYTES: usize = 4 * 1024 * 1024;
const MAX_PACKET_MESSAGES: usize = 64;
const MAX_PACKET_PEERS: usize = 64;
const MAX_PACKET_RECEIPTS: usize = 256;
/// Remotes and root commits that name one repository, at most this many of each.
const MAX_REPO_DIGESTS: usize = 16;

const HOST_FILE: &str = "a2a_host.json";
const REMOTE_PEERS_FILE: &str = "remote_peers.json";
const LEDGER_FILE: &str = "remote_ledger.json";
const OUTBOX_FILE: &str = "remote_outbox.json";

const MAX_REMOTE_HOSTS: usize = 64;
/// Room for one host's agents, and for every host's, in [`REMOTE_PEERS_FILE`]. Both are far
/// under what the file may be, so a host with much to say about itself cannot fill it: a file
/// that cannot be written would stop every other host's receipts and messages too.
const MAX_HOST_BYTES: usize = 256 * 1024;
const MAX_REGISTRY_BYTES: usize = 2 * 1024 * 1024;
/// Agents kept of one host whose packets list only some of them.
const MAX_HOST_PEERS: usize = 4 * MAX_PACKET_PEERS;
/// Messages waiting for a host to say it has them. Past it a send says so instead of queueing.
const MAX_OUTBOX_WAITING: usize = 128;
/// Rows of the outbox, those already answered included: they are what a status reads.
const MAX_OUTBOX_ENTRIES: usize = 512;
/// Packets in the making that one message remembers it is in. More than one at a time is rare.
const MAX_PACKETS_NOTED: usize = 8;
/// Stands for the packets that no longer fit there. It is no packet's id, so [`forget_export`]
/// never removes it: a message that may be in one of those is not taken back.
const MORE_PACKETS: &str = "more";
const MAX_LEDGER_ENTRIES: usize = 4096;
/// Refused messages remembered of one host. One that is forgotten is judged, and refused, again.
const MAX_REFUSED_PER_HOST: usize = 256;
/// Unread messages of other hosts on the bus at once. The rest wait on the sending host, which
/// sends them again, so a packet can never push this clone's own messages out.
const MAX_UNREAD_REMOTE_ROWS: usize = 64;
/// Envelopes of other hosts waiting in one mailbox: half of it, so this clone's own agents still
/// find room.
const MAX_REMOTE_PENDING: usize = crate::agent_mailbox::MAX_PENDING / 2;

/// How long a message is offered to its host, and the oldest one a host still takes.
const MESSAGE_LIFETIME_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// How long the ledger remembers a message: longer than any packet may still offer it.
const LEDGER_LIFETIME_MS: u64 = 45 * 24 * 60 * 60 * 1000;
/// How long the agents of a packet read as `remote`; after it they are `remote_stale`.
pub const REMOTE_LEASE_MS: u64 = 30 * 60 * 1000;
/// How far ahead of this clock a packet or message may say it was written. Within it the stamp is
/// kept as sent, which is what puts packets in order; past it nothing could be put in order.
const MAX_CLOCK_AHEAD_MS: u64 = 5 * 60 * 1000;

const HOST_ID_LEN: usize = 16;
const MAX_LABEL_LEN: usize = 32;
/// Room for a peer id after `remote:<host_id>:` in the 128 bytes an id may have.
const MAX_WIRE_PEER_IN_ID: usize = 128 - REMOTE_PREFIX.len() - HOST_ID_LEN - 1;
/// Room for a thread key after `rt:<host_id>:` in the 80 bytes a key may have.
const MAX_WIRE_THREAD_IN_KEY: usize = 80 - THREAD_PREFIX.len() - HOST_ID_LEN - 1;

/// Where a message that came in a packet is from. `from_agent` on the row already says that the
/// sender is remote; this is the rest, all of it the other host's claim but `host_id`, which is
/// the packet's.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteOrigin {
    pub host_id: String,
    /// What the other host's person calls it. For people, never a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_label: Option<String>,
    /// The sender's id, and the message's, on its own host.
    pub peer_id: String,
    pub msg_id: String,
    /// The kind as sent. The row's own is `remote_<kind>`.
    pub kind: String,
    /// When its host says it was sent.
    pub sent_at_ms: u64,
    /// The local id of the message it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
}

fn refusal(code: &str, detail: impl std::fmt::Display) -> CommandError {
    CommandError::from(format!("{code}: {detail}"))
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn digest_of(domain: &str, value: &str) -> String {
    hex_of(&Sha256::digest(format!("{domain}\n{value}").as_bytes()))
}

#[must_use]
pub fn is_host_id(value: &str) -> bool {
    value.len() == HOST_ID_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `raw` as a host label, or why it is none. A label is shown as who a message is from, so the
/// names of the person, the steward and Waylode are not labels.
fn label_from(raw: &str) -> Result<String, &'static str> {
    let label = raw.trim();
    let shaped = !label.is_empty()
        && label.len() <= MAX_LABEL_LEN
        && !label.starts_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !shaped {
        return Err("must be 1 to 32 lower-case letters, digits or '-', not starting with '-'");
    }
    if is_host_id(label) {
        return Err("reads as a host id");
    }
    if is_reserved_person_name(label)
        || is_reserved_steward_name(label)
        || is_reserved_gitpulse_name(label)
    {
        return Err("is reserved");
    }
    Ok(label.to_string())
}

/// The id a peer of another host has here.
#[must_use]
pub fn remote_peer_id(host_id: &str, wire_peer: &str) -> String {
    let peer = fitted(wire_peer, MAX_WIRE_PEER_IN_ID);
    format!("{REMOTE_PREFIX}{host_id}:{peer}")
}

/// Whether `id` has the form of a peer id of another host.
#[must_use]
pub fn is_remote_peer_id(id: &str) -> bool {
    id.trim()
        .strip_prefix(REMOTE_PREFIX)
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(host, peer)| is_host_id(host) && !peer.is_empty())
}

/// `value` when it fits in `max` bytes, else its beginning and a hash of the whole.
fn fitted(value: &str, max: usize) -> String {
    if value.len() <= max {
        return value.to_string();
    }
    let hash = short_hash(value);
    let end = value.floor_char_boundary(max - hash.len() - 1);
    format!("{}-{hash}", &value[..end])
}

/// The local id of message `msg_id` of `host_id`: the same for every copy of one message, and
/// never an id a local message has.
fn local_message_id(host_id: &str, msg_id: &str) -> String {
    let digest = digest_of("waylode-a2a-message-v1", &format!("{host_id}\n{msg_id}"));
    format!("{LOCAL_ID_PREFIX}{}", &digest[..32])
}

/// Where a conversation with `host_id` is kept here. Apart from every local thread, so a packet
/// can neither join one nor change what it says.
fn local_thread_key(host_id: &str, wire_key: Option<&str>, msg_id: &str) -> String {
    let key = match wire_key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => fitted(key, MAX_WIRE_THREAD_IN_KEY),
        None => format!("m-{}", short_hash(msg_id)),
    };
    format!("{THREAD_PREFIX}{host_id}:{key}")
}

/// The kind an imported message is stored under. Everything but a note gets a prefix, because a
/// kind can close an ask, pin a row or move a handoff, and another host's message does none.
pub(crate) fn local_kind(kind: &str) -> String {
    let shaped: String = kind
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(48)
        .collect();
    match shaped.as_str() {
        "" => "note".to_string(),
        "note" => shaped,
        _ => format!("remote_{shaped}"),
    }
}

// ---------------------------------------------------------------------------------------------
// The packet

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PacketHost {
    host_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PacketTo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

/// What says that two clones are of one repository, without saying which: digests of where its
/// remotes point and of its root commits.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct PacketRepo {
    #[serde(default)]
    remotes: Vec<String>,
    #[serde(default)]
    roots: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PacketPeer {
    peer_id: String,
    #[serde(default)]
    provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    callsign: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status_note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skills: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct PacketSender {
    peer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    callsign: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<String>,
}

/// A message by the host that gave it its id: neither side ever reads the other's id as its own.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct MessageRef {
    host_id: String,
    msg_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PacketMessage {
    msg_id: String,
    from: PacketSender,
    /// The addressee's id on the host the packet is for.
    to: String,
    kind: String,
    body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_key: Option<String>,
    #[serde(default)]
    hop: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    in_reply_to: Option<MessageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    change_brief: Option<ChangeBrief>,
}

impl PacketMessage {
    /// Drops the text of a message nobody will be sent again. Its ids stay, for its status.
    fn forget_text(&mut self) {
        self.body = String::new();
        self.change_brief = None;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PacketReceipt {
    /// The id the message has on the host the packet is for.
    msg_id: String,
    /// `received`, `read` or `refused`.
    state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Packet {
    format: String,
    version: u32,
    packet_id: String,
    created_at_ms: u64,
    from_host: PacketHost,
    to: PacketTo,
    repo: PacketRepo,
    #[serde(default)]
    peers: Vec<PacketPeer>,
    /// The host has more live agents than `peers` lists.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    peers_truncated: bool,
    #[serde(default)]
    messages: Vec<PacketMessage>,
    #[serde(default)]
    receipts: Vec<PacketReceipt>,
}

// ---------------------------------------------------------------------------------------------
// What this clone keeps

fn schema_version() -> u32 {
    AGENT_BUS_SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HostState {
    #[serde(default = "schema_version")]
    version: u32,
    #[serde(default)]
    host_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default)]
    created_at_ms: u64,
}

impl Default for HostState {
    fn default() -> Self {
        Self {
            version: schema_version(),
            host_id: String::new(),
            label: None,
            created_at_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RemoteHost {
    host_id: String,
    #[serde(default)]
    label: Option<String>,
    /// When the newest packet read from it was written, never later than when it was read.
    last_seen_ms: u64,
    /// The same as that host's own clock has it: packets are put in order by this. 0 in a file an
    /// earlier build wrote.
    #[serde(default)]
    packet_at_ms: u64,
    #[serde(default)]
    peers: Vec<PacketPeer>,
    /// `peers` is not all of its live agents.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    partial: bool,
}

impl RemoteHost {
    fn newest_packet_ms(&self) -> u64 {
        match self.packet_at_ms {
            0 => self.last_seen_ms,
            at => at,
        }
    }

    fn bytes(&self) -> usize {
        serde_json::to_vec(self).map_or(usize::MAX, |bytes| bytes.len())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RemotePeersState {
    #[serde(default = "schema_version")]
    version: u32,
    #[serde(default)]
    hosts: Vec<RemoteHost>,
}

impl Default for RemotePeersState {
    fn default() -> Self {
        Self {
            version: schema_version(),
            hosts: Vec::new(),
        }
    }
}

/// How far an imported message has got. `Pending` is written before the row and `Posted` after
/// it, so an import that stopped between the two is taken up where it was.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum LedgerStage {
    Pending,
    Posted,
    Done,
    Refused,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LedgerEntry {
    host_id: String,
    msg_id: String,
    local_id: String,
    stage: LedgerStage,
    /// Why it was refused, or what the sender should know about one that was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    from_peer: String,
    /// The kind as sent, for a message whose row is gone.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    to_peer: Option<String>,
    /// The local id of the message it answers. Not in an entry an earlier build wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    in_reply_to: Option<String>,
    /// When its host says it was sent, by that host's clock.
    created_at_ms: u64,
    changed_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_at_ms: Option<u64>,
    /// The receipt last put in a packet, and when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    told: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    told_at_ms: Option<u64>,
}

impl LedgerEntry {
    /// What the sender is told, or `None` while the message is still being taken in: it then
    /// sends it again, which is how an interrupted import gets finished.
    fn receipt_state(&self) -> Option<&'static str> {
        match self.stage {
            LedgerStage::Pending | LedgerStage::Posted => None,
            LedgerStage::Refused => Some("refused"),
            LedgerStage::Done if self.read_at_ms.is_some() => Some("read"),
            LedgerStage::Done => Some("received"),
        }
    }

    /// Whether [`LedgerState::trim`] may forget this one. Not while it is being taken in, and not
    /// while its addressee may still read it from the mailbox: the sender would never be told.
    fn may_go(&self, now: u64) -> bool {
        match self.stage {
            LedgerStage::Pending | LedgerStage::Posted => false,
            LedgerStage::Refused => true,
            LedgerStage::Done => {
                self.read_at_ms.is_some()
                    || now.saturating_sub(self.changed_at_ms) >= pending_ttl_ms()
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LedgerState {
    #[serde(default = "schema_version")]
    version: u32,
    #[serde(default)]
    entries: Vec<LedgerEntry>,
    /// Per host, when the newest forgotten message was sent. One that old and not in `entries`
    /// may be a copy of one that was, so it is not taken.
    #[serde(default)]
    floors: BTreeMap<String, u64>,
}

impl Default for LedgerState {
    fn default() -> Self {
        Self {
            version: schema_version(),
            entries: Vec::new(),
            floors: BTreeMap::new(),
        }
    }
}

impl LedgerState {
    fn index_of(&self, host_id: &str, msg_id: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.host_id == host_id && e.msg_id == msg_id)
    }

    /// Forgets what no packet can still offer, each host's refused messages over their share, and
    /// then what is over `cap`, always from the host that holds most: one host's messages never
    /// push out what another's receipts are made from. A message that was taken raises its host's
    /// floor as it goes, so it is refused as too old, not taken twice.
    fn trim(&mut self, now: u64, cap: usize) {
        self.entries
            .retain(|e| now.saturating_sub(e.created_at_ms) < LEDGER_LIFETIME_MS);

        /// One host's entries: how many, and which may go, the next one last.
        #[derive(Default)]
        struct Share {
            held: usize,
            may_go: Vec<(bool, u64, usize)>,
        }
        let mut shares: BTreeMap<&str, Share> = BTreeMap::new();
        for (at, entry) in self.entries.iter().enumerate() {
            let share = shares.entry(&entry.host_id).or_default();
            share.held += 1;
            if entry.may_go(now) {
                let taken = entry.stage != LedgerStage::Refused;
                share.may_go.push((taken, entry.created_at_ms, at));
            }
        }
        let mut gone: BTreeSet<usize> = BTreeSet::new();
        for share in shares.values_mut() {
            share.may_go.sort_unstable_by(|a, b| b.cmp(a));
            let refused = share.may_go.iter().filter(|(taken, ..)| !taken).count();
            for _ in MAX_REFUSED_PER_HOST..refused {
                gone.extend(share.may_go.pop().map(|(.., at)| at));
                share.held -= 1;
            }
        }
        while self.entries.len() - gone.len() > cap {
            let fullest = shares
                .values_mut()
                .filter(|share| !share.may_go.is_empty())
                .max_by_key(|share| share.held);
            // Everything left is still needed, and what may be unread at once is bounded.
            let Some(share) = fullest else { break };
            gone.extend(share.may_go.pop().map(|(.., at)| at));
            share.held -= 1;
        }
        if gone.is_empty() {
            return;
        }
        let mut at = 0usize;
        let floors = &mut self.floors;
        self.entries.retain(|e| {
            let drop = gone.contains(&at);
            at += 1;
            if drop && e.stage != LedgerStage::Refused {
                let floor = floors.entry(e.host_id.clone()).or_default();
                *floor = (*floor).max(e.created_at_ms);
            }
            !drop
        });
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum OutboxStage {
    Queued,
    Exported,
    Received,
    Read,
    Refused,
    /// Offered for [`MESSAGE_LIFETIME_MS`] without an answer, and no longer offered.
    Unanswered,
}

impl OutboxStage {
    fn waiting(self) -> bool {
        matches!(self, Self::Queued | Self::Exported)
    }

    /// The `delivery_outcome` a sender reads. Only the last two are something the other host said
    /// about its agent.
    fn outcome(self) -> &'static str {
        match self {
            Self::Queued => "queued_for_export",
            Self::Exported => "exported",
            Self::Received => "received_by_host",
            Self::Read => "read_by_remote",
            Self::Refused => "refused_by_host",
            Self::Unanswered => "export_unanswered",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OutboxEntry {
    host_id: String,
    stage: OutboxStage,
    queued_at_ms: u64,
    #[serde(default)]
    export_count: u32,
    /// Packets that hold it and are being written. One of them may reach its host before
    /// [`mark_exported`] says so, so from here on it cannot be taken back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    in_packets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exported_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answered_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// The addressee as a row on this bus names it.
    to_peer: String,
    /// The message as this clone holds it: it is cleaned when a packet is written, not here. The
    /// body is dropped once the other host has it.
    message: PacketMessage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OutboxState {
    #[serde(default = "schema_version")]
    version: u32,
    #[serde(default)]
    entries: Vec<OutboxEntry>,
}

impl OutboxEntry {
    /// Whether no packet that holds it has been made, so nobody elsewhere can have it.
    fn never_left(&self) -> bool {
        self.stage == OutboxStage::Queued && self.in_packets.is_empty()
    }
}

impl Default for OutboxState {
    fn default() -> Self {
        Self {
            version: schema_version(),
            entries: Vec::new(),
        }
    }
}

impl OutboxState {
    /// Settles what nobody answered in time, and forgets nothing.
    fn expire(&mut self, now: u64) {
        for entry in &mut self.entries {
            if entry.stage.waiting()
                && now.saturating_sub(entry.message.created_at_ms) >= MESSAGE_LIFETIME_MS
            {
                entry.stage = OutboxStage::Unanswered;
                entry.message.forget_text();
            }
        }
    }

    fn trim(&mut self, now: u64) {
        self.expire(now);
        let excess = self.entries.len().saturating_sub(MAX_OUTBOX_ENTRIES);
        if excess > 0 {
            let mut settled: Vec<(u64, usize)> = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| !e.stage.waiting())
                .map(|(i, e)| (e.queued_at_ms, i))
                .collect();
            settled.sort_unstable();
            let gone: BTreeSet<usize> = settled.into_iter().take(excess).map(|(_, i)| i).collect();
            let mut at = 0usize;
            self.entries.retain(|_| {
                at += 1;
                !gone.contains(&(at - 1))
            });
        }
    }
}

/// Reads one of this file's state files. A symlink, a directory or a pipe in its place is refused,
/// as the lanes directory itself is when it is a symlink: following one would let whoever placed
/// it choose what this clone believes it has already read.
fn read_state<T: for<'de> Deserialize<'de> + Default>(
    lanes_dir: &Path,
    name: &str,
) -> Result<T, CommandError> {
    let path = lanes_dir.join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if !meta.file_type().is_file() => Err(refusal(
            "remote_state_refused",
            format!("{} must be a regular file, not a link", path.display()),
        )),
        Ok(_) => read_json_bounded(&path, STATE_FILE_CAP),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(refusal(
            "remote_state_unreadable",
            format!("{}: {e}", path.display()),
        )),
    }
}

fn write_state<T: Serialize>(lanes_dir: &Path, name: &str, state: &T) -> Result<(), CommandError> {
    let path = lanes_dir.join(name);
    let bytes = serde_json::to_vec(state)
        .map_err(|e| CommandError::from(format!("cannot serialize {name}: {e}")))?;
    if bytes.len() as u64 > STATE_FILE_CAP {
        return Err(refusal(
            "remote_state_full",
            format!("{} would pass {STATE_FILE_CAP} bytes", path.display()),
        ));
    }
    write_durable_atomic_0600(&path, &bytes)
        .map_err(|e| CommandError::from(format!("cannot write {}: {e}", path.display())))
}

// ---------------------------------------------------------------------------------------------
// This host

/// Who this clone is to the others. `host_id` is random and `label` is what its person set. The
/// machine's own name is in neither: it can be private, and a packet goes to other machines.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HostIdentity {
    pub host_id: String,
    pub label: Option<String>,
}

fn host_in_lock(lanes_dir: &Path) -> Result<HostState, CommandError> {
    let mut state: HostState = read_state(lanes_dir, HOST_FILE)?;
    if state.host_id.is_empty() {
        state.host_id = fresh_host_id()?;
        state.created_at_ms = now_epoch_ms();
        write_state(lanes_dir, HOST_FILE, &state)?;
    } else if !is_host_id(&state.host_id) {
        return Err(refusal(
            "remote_state_refused",
            format!("{HOST_FILE} holds no usable host id; run `wl a2a host --new-id`"),
        ));
    }
    Ok(state)
}

fn fresh_host_id() -> Result<String, CommandError> {
    let mut bytes = [0u8; HOST_ID_LEN / 2];
    getrandom::fill(&mut bytes)
        .map_err(|e| CommandError::from(format!("random bytes unavailable: {e}")))?;
    Ok(hex_of(&bytes))
}

/// This clone's identity, made on first use. `label` sets what people call it; `new_id` replaces
/// the id, for a clone that was copied with its `.git` and so shares one with the original.
pub fn host_identity(
    repo_path: &str,
    label: Option<&str>,
    new_id: bool,
) -> Result<HostIdentity, CommandError> {
    let label = label
        .map(|raw| {
            label_from(raw).map_err(|why| refusal("label_invalid", format!("a label {why}")))
        })
        .transpose()?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, true, || {
        let mut state = if new_id {
            let kept: HostState = read_state(&lanes_dir, HOST_FILE)?;
            HostState {
                host_id: fresh_host_id()?,
                label: kept.label,
                created_at_ms: now_epoch_ms(),
                ..HostState::default()
            }
        } else {
            host_in_lock(&lanes_dir)?
        };
        if label.is_some() {
            state.label.clone_from(&label);
        }
        if new_id || label.is_some() {
            write_state(&lanes_dir, HOST_FILE, &state)?;
        }
        Ok(HostIdentity {
            host_id: state.host_id,
            label: state.label,
        })
    })
}

// ---------------------------------------------------------------------------------------------
// Which repository

/// Where `url` points, as `host/path`, the same for every way of writing one remote. `None` for a
/// path on this machine or a loopback address, which say nothing to another host.
fn remote_place(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path, over_ssh) = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let host = match host.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or(v6),
            None => host.split(':').next().unwrap_or(host),
        };
        (host, path, scheme.to_ascii_lowercase().contains("ssh"))
    } else {
        let (host, path) = url.split_once(':')?;
        // A Windows drive, or a path that happens to hold a colon.
        if host.len() < 2 || host.contains(['/', '\\']) {
            return None;
        }
        (host.rsplit('@').next().unwrap_or(host), path, true)
    };
    let mut host = host.to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
    {
        return None;
    }
    if over_ssh && !host.contains('.') {
        // `github-work` in ~/.ssh/config: the other clone has another name for the same place.
        if let Some(real) = crate::github::ssh_alias::resolve_ssh_host(&host) {
            host = real;
        }
    }
    let host = crate::github::ssh_alias::canonical_ssh_host(&host);
    // In one case for every host, not for the known forges only: self-hosted ones take either
    // spelling too, and two clones that spell one URL differently are common, where two repositories
    // of one host that differ in case alone are not.
    let path = path.trim_matches('/').to_ascii_lowercase();
    let path = path.strip_suffix(".git").unwrap_or(&path).trim_matches('/');
    (!path.is_empty()).then(|| format!("{host}/{path}"))
}

/// What names this repository to another clone of it. Every remote counts, as configured and as
/// git rewrites it, because the two clones need only one in common.
fn repo_digests(repo: &Path) -> PacketRepo {
    let lines = |args: &[&str]| -> Vec<String> {
        match git_captured(repo, args) {
            Ok(ran) if ran.success => String::from_utf8_lossy(&ran.stdout)
                .lines()
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    };
    let configured = lines(&["config", "--get-regexp", r"^remote\..*\.url$"])
        .into_iter()
        .filter_map(|line| line.split_once(".url ").map(|(_, url)| url.to_string()));
    let effective = lines(&["remote", "-v"]).into_iter().filter_map(|line| {
        let url = line.split_once('\t')?.1;
        Some(
            url.rsplit_once(" (")
                .map_or(url, |(url, _)| url)
                .to_string(),
        )
    });
    let remotes: BTreeSet<String> = configured
        .chain(effective)
        .filter_map(|url| remote_place(&url))
        .map(|place| digest_of("waylode-a2a-remote-v1", &place))
        .collect();
    // The first commits a shallow clone has are not the repository's first.
    let whole = lines(&["rev-parse", "--is-shallow-repository"])
        .first()
        .is_some_and(|answer| answer == "false");
    let roots: BTreeSet<String> = if whole {
        lines(&["rev-list", "--max-parents=0", "HEAD"])
            .into_iter()
            .map(|oid| digest_of("waylode-a2a-root-v1", oid.trim()))
            .collect()
    } else {
        BTreeSet::new()
    };
    PacketRepo {
        remotes: remotes.into_iter().take(MAX_REPO_DIGESTS).collect(),
        roots: roots.into_iter().take(MAX_REPO_DIGESTS).collect(),
    }
}

/// Refuses a packet of another repository. One remote in common is enough. Root commits decide
/// only when a side has no remote another host could name, because a fork has the same ones.
fn require_same_repo(mine: &PacketRepo, theirs: &PacketRepo) -> Result<(), CommandError> {
    let shared = |a: &[String], b: &[String]| a.iter().any(|x| b.contains(x));
    if shared(&mine.remotes, &theirs.remotes) {
        return Ok(());
    }
    let by_roots = mine.remotes.is_empty() || theirs.remotes.is_empty();
    if by_roots && shared(&mine.roots, &theirs.roots) {
        return Ok(());
    }
    let unnamed = |r: &PacketRepo| r.remotes.is_empty() && r.roots.is_empty();
    if unnamed(mine) || unnamed(theirs) {
        let which = if unnamed(mine) {
            "this clone"
        } else {
            "the other clone"
        };
        return Err(refusal(
            "repo_unidentified",
            format!(
                "{which} has no remote another host could name and is shallow or has no commits, so nothing says the two are one repository; run `git fetch --unshallow` there, or add the remote"
            ),
        ));
    }
    Err(refusal(
        "wrong_repo",
        "the packet comes from another repository: the two clones share no remote",
    ))
}

// ---------------------------------------------------------------------------------------------
// What may leave

/// Cleans text on its way into a packet: credentials are masked, and the paths of this machine's
/// checkouts and home directory are written as `.` and `~`.
struct Cleaner {
    /// Longest first, so a checkout inside the home directory is not cut short.
    paths: Vec<(String, &'static str)>,
}

impl Cleaner {
    fn new(repo: &Path, peers: &[PeerRecord]) -> Self {
        let mut paths: BTreeSet<(String, &'static str)> = BTreeSet::new();
        let mut add = |path: &Path, shown: &'static str| {
            for form in [Some(path.to_path_buf()), path.canonicalize().ok()]
                .into_iter()
                .flatten()
            {
                let text = form.to_string_lossy();
                let text = text.trim_end_matches(['/', '\\']);
                // "/" or a bare drive would rewrite every path there is.
                if text.len() > 3 {
                    paths.extend(spellings(text).into_iter().map(|path| (path, shown)));
                }
            }
        };
        add(repo, ".");
        if let Some(root) = find_git_root(repo) {
            add(&root, ".");
        }
        if let Ok(ran) = git_captured(repo, &["worktree", "list", "--porcelain"]) {
            for line in String::from_utf8_lossy(&ran.stdout).lines() {
                if let Some(path) = line.strip_prefix("worktree ") {
                    add(Path::new(path), ".");
                }
            }
        }
        for peer in peers {
            add(Path::new(&peer.worktree_path), ".");
        }
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            add(Path::new(&home), "~");
        }
        let mut paths: Vec<_> = paths.into_iter().collect();
        paths.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
        Self { paths }
    }

    fn text(&self, raw: &str) -> String {
        // The full one: a bare `Bearer <token>` shows only in the whole line.
        let mut out = crate::ledger::redact::full_text(raw);
        for (path, shown) in &self.paths {
            out = replace_path(&out, path, shown, PATHS_IGNORE_CASE);
        }
        out
    }

    fn option(&self, raw: Option<&String>) -> Option<String> {
        raw.map(|value| self.text(value))
    }

    /// The body, still within what a bus stores: masking can make a text longer.
    fn body(&self, raw: &str) -> String {
        let clean = self.text(raw);
        let stored = |text: &str| {
            serde_json::to_string(text).map_or(usize::MAX, |json| json.len().saturating_sub(2))
        };
        if stored(&clean) <= MAX_MESSAGE_BODY_BYTES {
            return clean;
        }
        const CUT: &str = "\n[... cut to fit after secrets were masked ...]";
        let mut end = clean.len().min(MAX_MESSAGE_BODY_BYTES);
        loop {
            end = clean.floor_char_boundary(end);
            let shorter = format!("{}{CUT}", &clean[..end]);
            if stored(&shorter) <= MAX_MESSAGE_BODY_BYTES {
                return shorter;
            }
            end = end.saturating_sub(256);
        }
    }

    /// The id a peer goes by outside this machine: its own, or its callsign when the id holds a
    /// process id, a path or a credential.
    fn peer_id(&self, id: &str, callsign: Option<&str>) -> String {
        let has_pid = id
            .match_indices("pid-")
            .any(|(at, found)| id[at + found.len()..].starts_with(|c: char| c.is_ascii_digit()));
        if !has_pid && !id.contains(['/', '\\']) && self.text(id) == id {
            return id.to_string();
        }
        callsign.filter(|name| !name.is_empty()).map_or_else(
            || identity::derived_callsign(id, &|_| false),
            str::to_string,
        )
    }
}

/// Whether a message id reads as a credential. An id is matched on both hosts, so it cannot be
/// masked like text: one of these is never put in a packet.
fn credential_shaped(id: &str) -> bool {
    crate::ledger::redact::full_text(id) != id
}

/// The ways a text may write `path`. Git and a URL write a Windows path as `D:/x`, a program or a
/// person as `D:\x`, Git Bash as `/d/x`, and the canonical form is `\\?\D:\x`. In JSON text, which
/// the body of a structured ask is, each backslash is doubled.
fn spellings(path: &str) -> Vec<String> {
    let plain = match path.strip_prefix(r"\\?\") {
        Some(share) if share.starts_with(r"UNC\") => format!(r"\\{}", &share[4..]),
        Some(rest) => rest.to_string(),
        None => path.to_string(),
    };
    let of_windows = plain.contains('\\')
        || matches!(plain.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic());
    let mut all = vec![path.to_string()];
    if of_windows {
        for form in [path, plain.as_str()] {
            all.push(form.replace('\\', "/"));
        }
        all.push(plain.replace('/', "\\"));
        all.push(plain);
        for at in 0..all.len() {
            let form = &all[at];
            if form.contains('\\') {
                all.push(form.replace('\\', r"\\"));
            } else if let Some((drive, rest)) = form.split_once(":/").filter(|(d, _)| d.len() == 1)
            {
                all.push(format!("/{}/{rest}", drive.to_ascii_lowercase()));
            }
        }
    }
    all
}

/// Whether an absolute path found after `before` is only the end of a longer relative one, as in
/// `fixtures/home/me/app`. Other text that runs into a path is a flag (`-I/home`), a URL
/// (`file:///home`, `vscode://file/home`), another root (`/mnt/home`) or prose, and the path is
/// there.
///
/// In JSON text a line break is `\n`, which reads as a part of the word. So a path is relative only
/// if it is also relative from the last such escape on. Nothing here says whether the text is JSON:
/// it can also be a line of a log that quotes some.
fn ends_a_relative_path(before: &str) -> bool {
    let word = before
        .rsplit(|c: char| !is_in_path_name(c))
        .next()
        .unwrap_or("");
    let is_relative = |word: &str| {
        !word.is_empty() && !word.starts_with(['/', '\\', '-']) && !word.ends_with('/')
    };
    // Two backslashes are one that is escaped, and a letter after them is only a letter. One pass, as
    // a message can have a long run of them.
    let mut rest = word;
    let mut after_escapes = std::iter::from_fn(|| loop {
        let after = &rest[rest.find('\\')? + 1..];
        rest = after.strip_prefix('\\').unwrap_or(after);
        if let Some(after) = after_json_escape(after) {
            return Some(after);
        }
    });
    is_relative(word) && after_escapes.by_ref().last().is_none_or(is_relative)
}

/// Whether `c` goes on with a path here, and does not end it.
fn is_in_path_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-_./\\~+%".contains(c)
}

/// What follows a JSON escape of a character that ends a path, given the text behind its backslash.
/// `\u0078` is only another way to write `x`.
fn after_json_escape(rest: &str) -> Option<&str> {
    if rest.starts_with(['n', 'r', 't', 'b', 'f']) {
        return Some(&rest[1..]);
    }
    let (code, after) = rest.strip_prefix('u')?.split_at_checked(4)?;
    if !code.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // Half of a pair is no character by itself, and the pair is none of a path either.
    let c = u32::from_str_radix(code, 16).ok().and_then(char::from_u32);
    (!c.is_some_and(is_in_path_name)).then_some(after)
}

/// Whether what follows `before` is in the path of a web address. `/c/chromium/src` is how Git Bash
/// writes a checkout, and is in the address of every change to that project. A parameter of the
/// address (`/a;v=1/c/work`) is a part of it, but only a plain one: what follows a `;` or a `=` can
/// also be the next thing in a list, a flag or a value, and then the path is a local one.
fn is_in_web_address(before: &str) -> bool {
    let word = before
        .rsplit(|c: char| !c.is_ascii_alphanumeric() && !"-_./~+%:@#[];=".contains(c))
        .next()
        .unwrap_or("");
    let Some((scheme, address)) = word.rsplit_once("://") else {
        return false;
    };
    let scheme = scheme.to_ascii_lowercase();
    // Only the host has brackets, as in `http://[::1]/x`.
    let after_brackets = match address.strip_prefix('[') {
        Some(host) => host.split_once(']').map(|(_, path)| path),
        None => Some(address).filter(|address| !address.starts_with('/')),
    };
    let is_address = |rest: &str| {
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        !rest.contains(['[', ']'])
            && !host.contains([';', '='])
            && path.split('/').all(has_plain_parameters)
    };
    (scheme.ends_with("http") || scheme.ends_with("https"))
        && after_brackets.is_some_and(is_address)
}

/// Whether what a part of a web address's path has of parameters is of the form `;name` or
/// `;name=value`, in letters, digits, `.`, `_` and `-`. The name itself can be such a pair too.
fn has_plain_parameters(part: &str) -> bool {
    let is_plain = |word: &str| {
        word.starts_with(|c: char| c.is_ascii_alphanumeric())
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    let is_parameter = |word: &str| match word.split_once('=') {
        Some((name, value)) => is_plain(name) && is_plain(value),
        None => is_plain(word),
    };
    let (name, parameters) = match part.split_once(';') {
        Some((name, parameters)) => (name, Some(parameters)),
        None => (part, None),
    };
    (!name.contains('=') || is_parameter(name))
        && parameters.is_none_or(|all| all.split(';').all(is_parameter))
}

/// Whether `before` ends inside a web address. What follows is then a path of that server, as in
/// `https://api.example.test/users/me`. A backslash ends the address, as in JSON text a line break is
/// `\n`.
fn ends_in_web_address(before: &str) -> bool {
    let word = before
        .rsplit(|c: char| c.is_whitespace() || "\"'`()<>\\".contains(c))
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    word.contains("http://") || word.contains("https://")
}

/// Whether file names here usually ignore letter case, so that `/users/me` is `/Users/me`.
const PATHS_IGNORE_CASE: bool = cfg!(any(target_os = "macos", windows));

/// `text` with every whole occurrence of `path` written as `shown`. `/home/me/app2` and
/// `x/home/me/app` are not `/home/me/app`. With `any_case`, ASCII letters match in either case,
/// except in a web address, where `/users/me` is more likely the server's own path.
fn replace_path(text: &str, path: &str, shown: &str, any_case: bool) -> String {
    // Folding ASCII letters moves no byte, so an offset in the folded text is one in `text`.
    let folded = |s: &str| {
        if any_case {
            s.to_ascii_lowercase()
        } else {
            s.to_string()
        }
    };
    let (searched, sought) = (folded(text), folded(path));
    let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let of_git_bash =
        matches!(path.as_bytes(), [b'/', drive, b'/', ..] if drive.is_ascii_alphabetic());
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    while let Some(offset) = searched[start..].find(&sought) {
        let at = start + offset;
        let after = at + path.len();
        let (before, found) = (&text[..at], &text[at..after]);
        out.push_str(&text[start..at]);
        let mut next = text[after..].chars();
        let ends = match next.next() {
            // The end of a sentence, or the `.git` of another directory.
            Some('.') => !next.next().is_some_and(in_name),
            Some(c) => !in_name(c),
            None => true,
        };
        let servers_own = (found != path && ends_in_web_address(before))
            || (of_git_bash && is_in_web_address(before));
        let whole = ends && !ends_a_relative_path(before) && !servers_own;
        out.push_str(if whole { shown } else { found });
        start = after;
    }
    out.push_str(&text[start..]);
    out
}

// ---------------------------------------------------------------------------------------------
// Peers of other hosts

/// An agent of another host, as the last packet from it described it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RemotePeer {
    /// What a send names: `remote:<host_id>:<peer_id>`.
    pub peer_id: String,
    /// The short way to name it, `<callsign>@<host>`.
    pub address: String,
    pub host_id: String,
    pub host_label: Option<String>,
    pub provider: String,
    pub callsign: Option<String>,
    pub role: Option<String>,
    pub job_id: Option<String>,
    pub branch: Option<String>,
    pub model: Option<String>,
    pub status_note: Option<String>,
    pub skills: Vec<String>,
    /// `remote`, or `remote_stale` once the packet that named it is older than the lease. Never
    /// `live`: nothing here can see the other machine.
    pub liveness: String,
    pub stale: bool,
    pub last_seen_ms: u64,
    #[serde(skip)]
    wire_id: String,
}

/// A host whose packets this clone has read.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RemoteHostView {
    pub host_id: String,
    pub label: Option<String>,
    pub last_seen_ms: u64,
    pub stale: bool,
    pub peers: usize,
}

fn is_stale(last_seen_ms: u64, now: u64) -> bool {
    now.saturating_sub(last_seen_ms) >= REMOTE_LEASE_MS
}

/// What an address calls `host`: its label, or its id when the label names another host as well.
fn place_of<'a>(host: &'a RemoteHost, hosts: &[RemoteHost], own: &HostState) -> &'a str {
    host.label
        .as_deref()
        .filter(|label| own.label.as_deref() != Some(label))
        .filter(|label| {
            !hosts
                .iter()
                .any(|h| h.host_id != host.host_id && h.label.as_deref() == Some(label))
        })
        .unwrap_or(&host.host_id)
}

/// The agents of `host`, which an address calls `place` ([`place_of`]).
fn remote_peers_of(host: &RemoteHost, place: &str, now: u64) -> Vec<RemotePeer> {
    let stale = is_stale(host.last_seen_ms, now);
    host.peers
        .iter()
        .map(|p| RemotePeer {
            peer_id: remote_peer_id(&host.host_id, &p.peer_id),
            address: format!("{}@{place}", p.callsign.as_deref().unwrap_or(&p.peer_id)),
            host_id: host.host_id.clone(),
            host_label: host.label.clone(),
            provider: p.provider.clone(),
            callsign: p.callsign.clone(),
            role: p.role.clone(),
            job_id: p.job_id.clone(),
            branch: p.branch.clone(),
            model: p.model.clone(),
            status_note: p.status_note.clone(),
            skills: p.skills.clone(),
            liveness: if stale { "remote_stale" } else { "remote" }.to_string(),
            stale,
            last_seen_ms: host.last_seen_ms,
            wire_id: p.peer_id.clone(),
        })
        .collect()
}

/// The hosts this clone has read packets from, and their agents.
pub fn remote_registry(
    repo_path: &str,
) -> Result<(Vec<RemoteHostView>, Vec<RemotePeer>), CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let (own, state): (HostState, RemotePeersState) = with_bus_lock(&lanes_dir, false, || {
        Ok((
            read_state(&lanes_dir, HOST_FILE)?,
            read_state(&lanes_dir, REMOTE_PEERS_FILE)?,
        ))
    })?;
    let now = now_epoch_ms();
    let hosts = state
        .hosts
        .iter()
        .map(|h| RemoteHostView {
            host_id: h.host_id.clone(),
            label: h.label.clone(),
            last_seen_ms: h.last_seen_ms,
            stale: is_stale(h.last_seen_ms, now),
            peers: h.peers.len(),
        })
        .collect();
    let peers = state
        .hosts
        .iter()
        .flat_map(|h| remote_peers_of(h, place_of(h, &state.hosts, &own), now))
        .collect();
    Ok((hosts, peers))
}

/// The one agent of another host a send goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTarget {
    pub peer_id: String,
    pub host_id: String,
    pub host_label: Option<String>,
    pub liveness: String,
    pub last_seen_ms: Option<u64>,
    wire_id: String,
}

impl From<RemotePeer> for RemoteTarget {
    fn from(peer: RemotePeer) -> Self {
        Self {
            peer_id: peer.peer_id,
            host_id: peer.host_id,
            host_label: peer.host_label,
            liveness: peer.liveness,
            last_seen_ms: Some(peer.last_seen_ms),
            wire_id: peer.wire_id,
        }
    }
}

fn host_names(hosts: &[RemoteHost]) -> String {
    if hosts.is_empty() {
        return "no packet from another host has been imported".into();
    }
    let names: Vec<String> = hosts
        .iter()
        .take(12)
        .map(|h| match &h.label {
            Some(label) => format!("{label} ({})", h.host_id),
            None => h.host_id.clone(),
        })
        .collect();
    format!("known: {}", names.join(", "))
}

/// What an answer that names nobody adds when the list it looked in was cut.
fn partial_note(host: &RemoteHost) -> &'static str {
    if host.partial {
        ". That host has more agents than a packet lists, so this one may be there: answer a message of its, or import a later packet"
    } else {
        ""
    }
}

/// The host `name` means, by id or by label. Two hosts with one label are ambiguous, this one
/// included: a label is what someone else chose, and a guess would send one host's mail to the
/// other.
fn host_named<'a>(
    hosts: &'a [RemoteHost],
    own: &HostState,
    name: &str,
) -> Result<&'a RemoteHost, CommandError> {
    let name = name.trim().to_ascii_lowercase();
    if let Some(host) = hosts.iter().find(|h| h.host_id == name) {
        return Ok(host);
    }
    let labelled: Vec<&RemoteHost> = hosts
        .iter()
        .filter(|h| h.label.as_deref() == Some(name.as_str()))
        .collect();
    let is_own_label = own.label.as_deref() == Some(name.as_str());
    if name == own.host_id || (labelled.is_empty() && is_own_label) {
        return Err(refusal(
            "own_host",
            format!("'{name}' is this host; name an agent here without the @{name}"),
        ));
    }
    match labelled.as_slice() {
        [one] if !is_own_label => Ok(one),
        [] => Err(refusal(
            "unknown_host",
            format!(
                "no host '{}' ({}); run `wl a2a import` with a packet from it first",
                name.escape_debug(),
                host_names(hosts)
            ),
        )),
        several => Err(refusal(
            "ambiguous_host",
            format!(
                "{} hosts are labelled '{name}'{}; name one by id: {}",
                several.len() + usize::from(is_own_label),
                if is_own_label {
                    ", this one included"
                } else {
                    ""
                },
                several
                    .iter()
                    .map(|h| h.host_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

/// The agent of another host `selector` names, or `None` when it has neither form of a remote
/// address: `remote:<host_id>:<peer_id>`, or `<callsign or peer id>@<host label or id>`.
///
/// A host's roles and branches are not looked at, so no word this clone uses can come to mean an
/// agent elsewhere. A sender whose host no longer lists it is still reached by the id its message
/// carries, and is `remote_stale`.
pub fn resolve_remote_target(
    repo_path: &str,
    selector: &str,
) -> Result<Option<RemoteTarget>, CommandError> {
    let clean = selector.trim();
    let by_id = clean.starts_with(REMOTE_PREFIX);
    let by_name = clean
        .rsplit_once('@')
        .map(|(name, host)| (name.trim().trim_start_matches('@'), host.trim()))
        .filter(|(name, host)| !name.is_empty() && !host.is_empty());
    if !by_id && by_name.is_none() {
        return Ok(None);
    }
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let own: HostState = read_state(&lanes_dir, HOST_FILE)?;
        let state: RemotePeersState = read_state(&lanes_dir, REMOTE_PEERS_FILE)?;
        let now = now_epoch_ms();
        if by_id {
            if let Some(found) = state
                .hosts
                .iter()
                .flat_map(|h| remote_peers_of(h, place_of(h, &state.hosts, &own), now))
                .find(|p| p.peer_id == clean)
            {
                return Ok(Some(found.into()));
            }
            let messages = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE))?;
            let sender = messages
                .messages
                .iter()
                .rev()
                .filter(|m| m.from_agent == clean)
                .find_map(|m| m.remote.as_ref());
            if let Some(origin) = sender {
                let host = state.hosts.iter().find(|h| h.host_id == origin.host_id);
                return Ok(Some(RemoteTarget {
                    peer_id: clean.to_string(),
                    host_id: origin.host_id.clone(),
                    host_label: host.map_or_else(|| origin.host_label.clone(), |h| h.label.clone()),
                    liveness: "remote_stale".to_string(),
                    last_seen_ms: host.map(|h| h.last_seen_ms),
                    wire_id: origin.peer_id.clone(),
                }));
            }
            let host = clean[REMOTE_PREFIX.len()..].split(':').next().unwrap_or("");
            let host = host_named(&state.hosts, &own, host)?;
            return Err(refusal(
                "remote_peer_not_found",
                format!(
                    "no agent '{}' in the last packet from its host{}",
                    clean.escape_debug(),
                    partial_note(host)
                ),
            ));
        }
        let (name, host) = by_name.unwrap_or_default();
        let host = host_named(&state.hosts, &own, host)?;
        let place = place_of(host, &state.hosts, &own);
        let peers = remote_peers_of(host, place, now);
        let named = |test: &dyn Fn(&RemotePeer) -> bool| -> Vec<RemotePeer> {
            peers.iter().filter(|p| test(p)).cloned().collect()
        };
        let mut found = named(&|p| p.wire_id == name);
        if found.is_empty() {
            found = named(&|p| {
                p.callsign
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(name))
            });
        }
        match found.len() {
            1 => Ok(Some(found.remove(0).into())),
            0 => Err(refusal(
                "remote_peer_not_found",
                format!(
                    "no agent '{}' on {place} in its last packet; there: {}{}",
                    name.escape_debug(),
                    if peers.is_empty() {
                        "none".to_string()
                    } else {
                        peers
                            .iter()
                            .take(12)
                            .map(|p| p.address.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    },
                    partial_note(host)
                ),
            )),
            _ => Err(refusal(
                "ambiguous_remote_peer",
                format!(
                    "{} agents on {place} are called '{}'; name one by id: {}",
                    found.len(),
                    name.escape_debug(),
                    found
                        .iter()
                        .map(|p| p.peer_id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )),
        }
    })
}

// ---------------------------------------------------------------------------------------------
// The outbox

/// What this clone knows of a message it sent to another host.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OutboxView {
    pub msg_id: String,
    pub from_peer: String,
    pub kind: String,
    pub to_peer: String,
    pub host_id: String,
    /// `queued_for_export`, `exported`, `received_by_host`, `read_by_remote`, `refused_by_host`
    /// or `export_unanswered`.
    pub delivery_outcome: String,
    pub reason: Option<String>,
    pub queued_at_ms: u64,
    pub exported_at_ms: Option<u64>,
    pub export_count: u32,
    pub answered_at_ms: Option<u64>,
    pub read_at_ms: Option<u64>,
}

impl From<&OutboxEntry> for OutboxView {
    fn from(entry: &OutboxEntry) -> Self {
        Self {
            msg_id: entry.message.msg_id.clone(),
            from_peer: entry.message.from.peer_id.clone(),
            kind: entry.message.kind.clone(),
            to_peer: entry.to_peer.clone(),
            host_id: entry.host_id.clone(),
            delivery_outcome: entry.stage.outcome().to_string(),
            reason: entry.reason.clone(),
            queued_at_ms: entry.queued_at_ms,
            exported_at_ms: entry.exported_at_ms,
            export_count: entry.export_count,
            answered_at_ms: entry.answered_at_ms,
            read_at_ms: entry.read_at_ms,
        }
    }
}

/// Queues `message`, a row already on this bus, for the host of `target`. The copy is kept apart
/// from the bus, whose rows go when it is full, until the other host says it has the message.
/// Queueing one message twice is one entry, and answers what became of it: an id that went to
/// another agent of that host is refused, not answered with that agent's receipt. `Err` is that it
/// was not queued.
pub fn queue_for_export(
    repo_path: &str,
    target: &RemoteTarget,
    message: &AgentBusMessage,
    in_reply_to: Option<&str>,
) -> Result<OutboxView, CommandError> {
    let msg_id = message
        .msg_id
        .clone()
        .unwrap_or_else(|| format!("msg-{}", message.seq));
    // The other host refuses these names, whoever used them here, so say so now rather than after
    // a packet has gone and come back.
    if let Some(why) = sender_refused(&message.from_agent) {
        return Err(refusal(
            "not_an_agent",
            format!("{why}; only an agent's message goes to another host"),
        ));
    }
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, true, || {
        let own = host_in_lock(&lanes_dir)?;
        let mut state: OutboxState = read_state(&lanes_dir, OUTBOX_FILE)?;
        let now = now_epoch_ms();
        // Before the lookup, or a repeat would promise a packet to a message no longer offered.
        // `trim` waits: it can drop the very entry the repeat is of.
        state.expire(now);
        if let Some(held) = state
            .entries
            .iter()
            .find(|e| e.host_id == target.host_id && e.message.msg_id == msg_id)
        {
            if held.to_peer != target.peer_id {
                return Err(refusal(
                    "msg_id_used",
                    "this msg_id already carried a message to another agent of that host; send this one with a new msg_id",
                ));
            }
            // An earlier build took such ids. One that has gone says what became of it; one that
            // still waits never goes, so it is refused below.
            if !(matches!(held.stage, OutboxStage::Queued) && credential_shaped(&msg_id)) {
                return Ok(held.into());
            }
        }
        if credential_shaped(&msg_id) {
            return Err(refusal(
                "msg_id_credential",
                "this msg_id looks like a credential, and an id goes to the other host as it is; send this message with a new msg_id",
            ));
        }
        state.trim(now);
        if state.entries.iter().filter(|e| e.stage.waiting()).count() >= MAX_OUTBOX_WAITING {
            return Err(refusal(
                "outbox_full",
                format!(
                    "{MAX_OUTBOX_WAITING} messages already wait for other hosts; run `wl a2a export` and import what they answer"
                ),
            ));
        }
        // The other host's messages have ids this clone made up for them. It knows them by its own.
        let parent = match in_reply_to.map(str::trim).filter(|id| !id.is_empty()) {
            None => None,
            Some(id) if id.starts_with(LOCAL_ID_PREFIX) => {
                let ledger: LedgerState = read_state(&lanes_dir, LEDGER_FILE)?;
                ledger
                    .entries
                    .iter()
                    .find(|e| e.local_id == id)
                    .map(|e| MessageRef {
                        host_id: e.host_id.clone(),
                        msg_id: e.msg_id.clone(),
                    })
            }
            Some(id) => Some(MessageRef {
                host_id: own.host_id.clone(),
                msg_id: id.to_string(),
            }),
        };
        // A thread kept for that host is its own thread; it gets the key it knows it by.
        let own_prefix = format!("{THREAD_PREFIX}{}:", target.host_id);
        let thread_key = message
            .thread_key
            .as_deref()
            .map(|key| key.strip_prefix(&own_prefix).unwrap_or(key).to_string());
        let entry = OutboxEntry {
            host_id: target.host_id.clone(),
            stage: OutboxStage::Queued,
            queued_at_ms: now,
            export_count: 0,
            in_packets: Vec::new(),
            exported_at_ms: None,
            answered_at_ms: None,
            read_at_ms: None,
            reason: None,
            to_peer: target.peer_id.clone(),
            message: PacketMessage {
                msg_id,
                from: PacketSender {
                    peer_id: message.from_agent.clone(),
                    callsign: message.from_callsign.clone(),
                    role: message.from_role.clone(),
                },
                to: target.wire_id.clone(),
                kind: message.kind.clone(),
                body: message.body.clone(),
                branch: message.branch.clone(),
                created_at_ms: message.created_at_ms,
                thread_key,
                hop: message.hop.unwrap_or(1),
                job_id: message.job_id.clone(),
                in_reply_to: parent,
                change_brief: message.change_brief.clone(),
            },
        };
        let view = OutboxView::from(&entry);
        state.entries.push(entry);
        write_state(&lanes_dir, OUTBOX_FILE, &state)?;
        Ok(view)
    })
}

/// Every message sent to another host that this clone still knows of.
pub fn outbox_states(repo_path: &str) -> Result<Vec<OutboxView>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let mut state: OutboxState = read_state(&lanes_dir, OUTBOX_FILE)?;
        state.trim(now_epoch_ms());
        Ok(state.entries.iter().map(OutboxView::from).collect())
    })
}

/// Takes back a message no packet holds yet. `Some(false)` when one may: it can then only be
/// followed by another message. `None` when it never waited here, so nobody elsewhere has it.
pub fn withdraw_from_outbox(repo_path: &str, msg_id: &str) -> Result<Option<bool>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let mut state: OutboxState = read_state(&lanes_dir, OUTBOX_FILE)?;
        let Some(at) = state
            .entries
            .iter()
            .position(|e| e.message.msg_id == msg_id)
        else {
            return Ok(None);
        };
        if !state.entries[at].never_left() {
            return Ok(Some(false));
        }
        state.entries.remove(at);
        write_state(&lanes_dir, OUTBOX_FILE, &state)?;
        Ok(Some(true))
    })
}

// ---------------------------------------------------------------------------------------------
// Export

/// One packet, ready to write, and what to record once it is written ([`mark_exported`]).
#[derive(Debug, Clone)]
pub struct Export {
    pub bytes: Vec<u8>,
    pub report: ExportReport,
    message_ids: Vec<String>,
    told: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExportReport {
    pub packet_id: String,
    pub from: HostIdentity,
    pub to_host_id: Option<String>,
    pub to_label: Option<String>,
    pub messages: usize,
    pub receipts: usize,
    pub peers: usize,
    /// Live agents there was no room to list. The other host is told that its list is partial.
    pub peers_left: usize,
    /// Messages for that host left for the next packet.
    pub messages_left: usize,
    pub bytes: usize,
    pub note: Option<String>,
}

/// Builds the packet for host `to`, named by label or id, and notes on each message in it that a
/// packet holds it, so it cannot be taken back from here on. Call [`mark_exported`] once the bytes
/// are out, or [`forget_export`] when they could not be written: a packet that was never written
/// does not read as exported.
///
/// A host nobody has a packet from yet is named by its label, and gets this host's agents only:
/// that packet is how it learns whom to write to.
pub fn export_packet(repo_path: &str, to: &str) -> Result<Export, CommandError> {
    let listed = super::list_reconciled_peers(repo_path)?;
    let (repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let records: Vec<PeerRecord> = listed.iter().map(|p| p.record.clone()).collect();
    let cleaner = Cleaner::new(&repo, &records);
    let digests = repo_digests(&repo);
    if digests.remotes.is_empty() && digests.roots.is_empty() {
        // The other side would refuse it; saying so here saves the trip.
        require_same_repo(&digests, &digests)?;
    }
    let mut live: Vec<&PeerRecord> = listed
        .iter()
        .filter(|p| p.liveness == "live")
        .map(|p| &p.record)
        .collect();
    let now = now_epoch_ms();
    with_bus_lock(&lanes_dir, true, || {
        let own = host_in_lock(&lanes_dir)?;
        let registry: RemotePeersState = read_state(&lanes_dir, REMOTE_PEERS_FILE)?;
        let name = to.trim().to_ascii_lowercase();
        let known = match host_named(&registry.hosts, &own, &name) {
            Ok(host) => Some(host.clone()),
            Err(e) if e.message().starts_with("unknown_host") => None,
            Err(e) => return Err(e),
        };
        let to_host_id = known
            .as_ref()
            .map(|h| h.host_id.clone())
            .or_else(|| is_host_id(&name).then(|| name.clone()));
        let to_label = match (&known, &to_host_id) {
            (Some(host), _) => host.label.clone(),
            (None, Some(_)) => None,
            (None, None) => Some(
                label_from(&name)
                    .map_err(|why| refusal("label_invalid", format!("--to '{name}' {why}")))?,
            ),
        };

        let mut outbox: OutboxState = read_state(&lanes_dir, OUTBOX_FILE)?;
        outbox.trim(now);
        // An earlier build queued a message whatever its id. One whose id looks like a credential
        // stays here, and the rest go.
        let (kept_back, mut waiting): (Vec<&OutboxEntry>, Vec<&OutboxEntry>) = outbox
            .entries
            .iter()
            .filter(|e| e.stage.waiting() && Some(&e.host_id) == to_host_id.as_ref())
            .partition(|e| credential_shaped(&e.message.msg_id));
        let kept_back = kept_back.len();
        // One that has gone out often waits behind one that never has.
        waiting.sort_by_key(|e| (e.export_count, e.message.created_at_ms));
        let messages: Vec<PacketMessage> = waiting
            .iter()
            .take(MAX_PACKET_MESSAGES)
            .map(|e| wire_message(&cleaner, &e.message))
            .collect();

        let ledger: LedgerState = read_state(&lanes_dir, LEDGER_FILE)?;
        let peers_left = live.len().saturating_sub(MAX_PACKET_PEERS);
        if peers_left > 0 {
            // Whoever that host is writing with goes first: it would lose the address otherwise.
            let senders = outbox
                .entries
                .iter()
                .filter(|e| Some(&e.host_id) == to_host_id.as_ref())
                .map(|e| e.message.from.peer_id.as_str());
            let addressees = ledger
                .entries
                .iter()
                .filter(|e| Some(&e.host_id) == to_host_id.as_ref())
                .filter_map(|e| e.to_peer.as_deref());
            let talking: BTreeSet<&str> = senders.chain(addressees).collect();
            live.sort_by_key(|p| {
                !(talking.contains(p.peer_id.as_str())
                    || p.callsign.as_deref().is_some_and(|c| talking.contains(c))
                    || p.former_ids.iter().any(|id| talking.contains(id.as_str())))
            });
            live.truncate(MAX_PACKET_PEERS);
        }
        let peers: Vec<PacketPeer> = live.iter().map(|p| wire_peer(&cleaner, p)).collect();
        let mut answered: Vec<(&LedgerEntry, &'static str)> = ledger
            .entries
            .iter()
            .filter(|e| Some(&e.host_id) == to_host_id.as_ref())
            // The sender goes without this receipt; the others still get theirs.
            .filter(|e| !credential_shaped(&e.msg_id))
            .filter_map(|e| e.receipt_state().map(|state| (e, state)))
            .collect();
        // News first, the newest leading. The rest repeats what a lost packet may have said, the
        // one said longest ago leading: were it always the same ones, the others would stay lost.
        answered.sort_by_key(|(e, state)| {
            if e.told.as_deref() == Some(*state) {
                (true, e.told_at_ms.unwrap_or(0))
            } else {
                (false, u64::MAX - e.changed_at_ms)
            }
        });
        answered.truncate(MAX_PACKET_RECEIPTS);
        let receipts: Vec<PacketReceipt> = answered
            .iter()
            .map(|(e, state)| PacketReceipt {
                msg_id: e.msg_id.clone(),
                state: (*state).to_string(),
                reason: e.reason.clone(),
                read_at_ms: e.read_at_ms,
            })
            .collect();

        let packet_id = hex_of(&{
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes)
                .map_err(|e| CommandError::from(format!("random bytes unavailable: {e}")))?;
            bytes
        });
        let mut packet = Packet {
            format: PACKET_FORMAT.to_string(),
            version: PACKET_VERSION,
            packet_id: packet_id.clone(),
            created_at_ms: now,
            from_host: PacketHost {
                host_id: own.host_id.clone(),
                label: own.label.clone(),
            },
            to: PacketTo {
                host_id: to_host_id.clone(),
                label: to_label.clone(),
            },
            repo: digests.clone(),
            peers,
            peers_truncated: peers_left > 0,
            messages,
            receipts,
        };
        let mut bytes = encode(&packet)?;
        while bytes.len() > MAX_PACKET_BYTES && packet.messages.pop().is_some() {
            bytes = encode(&packet)?;
        }
        let note = if kept_back > 0 {
            Some(format!(
                "{kept_back} message(s) for that host are not sent, because their msg_id looks like a credential; send them again with a new msg_id"
            ))
        } else if known.is_none() && packet.messages.is_empty() {
            Some(
                "no packet from that host has been imported here, so this one only introduces this host's agents"
                    .to_string(),
            )
        } else if own.label.is_none() {
            Some("this host has no label; set one with `wl a2a host --label <name>` so agents elsewhere can write <callsign>@<name>".to_string())
        } else {
            None
        };
        let messages_left = waiting.len() - packet.messages.len();
        let message_ids: Vec<String> = packet.messages.iter().map(|m| m.msg_id.clone()).collect();
        if !message_ids.is_empty() {
            for entry in &mut outbox.entries {
                if Some(&entry.host_id) == to_host_id.as_ref()
                    && message_ids.contains(&entry.message.msg_id)
                {
                    if entry.in_packets.len() >= MAX_PACKETS_NOTED {
                        entry.in_packets[0] = MORE_PACKETS.to_string();
                        entry.in_packets.remove(1);
                    }
                    entry.in_packets.push(packet_id.clone());
                }
            }
            write_state(&lanes_dir, OUTBOX_FILE, &outbox)?;
        }
        Ok(Export {
            report: ExportReport {
                packet_id,
                from: HostIdentity {
                    host_id: own.host_id,
                    label: own.label,
                },
                to_host_id,
                to_label,
                messages: packet.messages.len(),
                receipts: packet.receipts.len(),
                peers: packet.peers.len(),
                peers_left,
                messages_left,
                bytes: bytes.len(),
                note,
            },
            message_ids,
            told: packet
                .receipts
                .iter()
                .map(|r| (r.msg_id.clone(), r.state.clone()))
                .collect(),
            bytes,
        })
    })
}

/// The packet as one line of JSON in ASCII. Any other character is written as `\u` escapes, so a
/// shell that reads the packet in some code page still passes on the same text.
fn encode(packet: &Packet) -> Result<Vec<u8>, CommandError> {
    let json = serde_json::to_string(packet)
        .map_err(|e| CommandError::from(format!("cannot serialize the packet: {e}")))?;
    let mut line = String::with_capacity(json.len() + 1);
    for c in json.chars() {
        if c.is_ascii() {
            line.push(c);
            continue;
        }
        // JSON holds such a character only inside a string, where an escape may stand for it.
        for unit in c.encode_utf16(&mut [0; 2]) {
            line.push_str(&format!("\\u{unit:04x}"));
        }
    }
    line.push('\n');
    Ok(line.into_bytes())
}

fn wire_peer(cleaner: &Cleaner, peer: &PeerRecord) -> PacketPeer {
    PacketPeer {
        peer_id: cleaner.peer_id(&peer.peer_id, peer.callsign.as_deref()),
        provider: cleaner.text(&peer.provider),
        callsign: cleaner.option(peer.callsign.as_ref()),
        role: cleaner.option(peer.role.as_ref()),
        job_id: cleaner.option(identity::job_of(peer).as_ref()),
        branch: cleaner.option(peer.branch.as_ref()),
        model: cleaner.option(peer.model.as_ref()),
        status_note: cleaner.option(peer.status_note.as_ref()),
        skills: peer.skills.iter().map(|s| cleaner.text(s)).collect(),
    }
}

fn wire_message(cleaner: &Cleaner, message: &PacketMessage) -> PacketMessage {
    PacketMessage {
        msg_id: message.msg_id.clone(),
        from: PacketSender {
            peer_id: cleaner.peer_id(&message.from.peer_id, message.from.callsign.as_deref()),
            callsign: cleaner.option(message.from.callsign.as_ref()),
            role: cleaner.option(message.from.role.as_ref()),
        },
        to: message.to.clone(),
        kind: cleaner.text(&message.kind),
        body: cleaner.body(&message.body),
        branch: cleaner.option(message.branch.as_ref()),
        created_at_ms: message.created_at_ms,
        thread_key: cleaner.option(message.thread_key.as_ref()),
        hop: message.hop,
        job_id: cleaner.option(message.job_id.as_ref()),
        // The message is worth more than the note of what it answers.
        in_reply_to: message
            .in_reply_to
            .clone()
            .filter(|parent| !credential_shaped(&parent.msg_id)),
        change_brief: message
            .change_brief
            .as_ref()
            .map(|brief| brief.mapped(&|text| cleaner.text(text))),
    }
}

/// Records that the bytes of `export` were written. A message says `exported` from here on and
/// stays in every later packet until its host answers for it.
pub fn mark_exported(repo_path: &str, export: &Export) -> Result<(), CommandError> {
    let Some(host_id) = export.report.to_host_id.as_deref() else {
        return Ok(());
    };
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, true, || {
        let now = now_epoch_ms();
        if !export.message_ids.is_empty() {
            let mut outbox: OutboxState = read_state(&lanes_dir, OUTBOX_FILE)?;
            for entry in outbox
                .entries
                .iter_mut()
                .filter(|e| e.host_id == host_id && export.message_ids.contains(&e.message.msg_id))
            {
                if entry.stage == OutboxStage::Queued {
                    entry.stage = OutboxStage::Exported;
                }
                entry.in_packets.clear();
                entry.export_count = entry.export_count.saturating_add(1);
                entry.exported_at_ms = Some(now);
            }
            write_state(&lanes_dir, OUTBOX_FILE, &outbox)?;
        }
        if !export.told.is_empty() {
            let mut ledger: LedgerState = read_state(&lanes_dir, LEDGER_FILE)?;
            for (msg_id, state) in &export.told {
                if let Some(at) = ledger.index_of(host_id, msg_id) {
                    ledger.entries[at].told = Some(state.clone());
                    ledger.entries[at].told_at_ms = Some(now);
                }
            }
            write_state(&lanes_dir, LEDGER_FILE, &ledger)?;
        }
        Ok(())
    })
}

/// Undoes what [`export_packet`] noted for a packet whose bytes could not be written, so its
/// messages can be taken back again.
pub fn forget_export(repo_path: &str, export: &Export) -> Result<(), CommandError> {
    let packet_id = &export.report.packet_id;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, true, || {
        let mut outbox: OutboxState = read_state(&lanes_dir, OUTBOX_FILE)?;
        for entry in &mut outbox.entries {
            entry.in_packets.retain(|id| id != packet_id);
        }
        write_state(&lanes_dir, OUTBOX_FILE, &outbox)
    })
}

// ---------------------------------------------------------------------------------------------
// Import

/// What became of one message of a packet.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ImportedMessage {
    pub msg_id: String,
    /// Its id on this bus, when it is on it.
    pub local_id: Option<String>,
    pub to_peer: Option<String>,
    /// `mailbox` (a hook shows it to its addressee), `bus_only` (an inbox read finds it),
    /// `duplicate` (taken before), `refused` (now or before), `deferred` (this bus is full, or it
    /// is stamped later than this host's clock; the sender offers it again) or `too_old`.
    pub outcome: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ImportReport {
    pub packet_id: String,
    pub from_host_id: String,
    pub from_label: Option<String>,
    /// `false` when a newer packet from that host was read before this one.
    pub peers_updated: bool,
    pub peers: usize,
    /// Agents left out because their id or name is not one an agent can have.
    pub peers_refused: usize,
    pub receipts_applied: usize,
    pub messages: Vec<ImportedMessage>,
    /// What the person should know about the host's label.
    pub note: Option<String>,
}

impl ImportReport {
    /// Whether everything in the packet was taken, now or before.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.peers_refused == 0
            && self
                .messages
                .iter()
                .all(|m| matches!(m.outcome.as_str(), "mailbox" | "bus_only" | "duplicate"))
    }
}

/// Reads the packet in `bytes`: shape and version, before anything about who it is for.
fn decode(bytes: &[u8]) -> Result<Packet, CommandError> {
    if bytes.len() > MAX_PACKET_BYTES {
        return Err(refusal(
            "packet_too_large",
            format!("a packet is at most {MAX_PACKET_BYTES} bytes"),
        ));
    }
    if bytes.trim_ascii().is_empty() {
        return Err(refusal(
            "packet_empty",
            "there is no packet to read; the export on the other host may have failed",
        ));
    }
    let malformed = |why: String| refusal("packet_malformed", why);
    // The parser stops at a fixed depth, so nesting cannot use up the stack.
    let value: Value =
        serde_json::from_slice(bytes).map_err(|e| malformed(format!("it is not JSON: {e}")))?;
    if value.get("format").and_then(Value::as_str) != Some(PACKET_FORMAT) {
        return Err(malformed("it is not an agent message packet".into()));
    }
    // Asked of the raw value: a newer packet may have a shape this build cannot read.
    match value.get("version").and_then(Value::as_u64) {
        Some(v) if v == u64::from(PACKET_VERSION) => {}
        Some(v) if v > u64::from(PACKET_VERSION) => {
            return Err(refusal(
                "packet_newer",
                format!(
                    "it is version {v} and this build reads {PACKET_VERSION}; update Waylode here"
                ),
            ))
        }
        _ => return Err(malformed("it names no version this build knows".into())),
    }
    let packet: Packet = serde_json::from_value(value)
        .map_err(|e| malformed(format!("a field is missing or of another type: {e}")))?;
    for (what, count, most) in [
        ("messages", packet.messages.len(), MAX_PACKET_MESSAGES),
        ("agents", packet.peers.len(), MAX_PACKET_PEERS),
        ("receipts", packet.receipts.len(), MAX_PACKET_RECEIPTS),
        ("remotes", packet.repo.remotes.len(), MAX_REPO_DIGESTS),
        ("root commits", packet.repo.roots.len(), MAX_REPO_DIGESTS),
    ] {
        if count > most {
            return Err(refusal(
                "packet_too_large",
                format!("it holds {count} {what}; a packet has at most {most}"),
            ));
        }
    }
    if !is_host_id(&packet.from_host.host_id) {
        return Err(malformed("its host id is not one".into()));
    }
    Ok(packet)
}

/// Refuses a packet this host wrote, or one written for another.
fn require_addressed_here(packet: &Packet, own: &HostState) -> Result<(), CommandError> {
    if packet.from_host.host_id == own.host_id {
        return Err(refusal(
            "own_packet",
            "this host wrote the packet. If the other clone was copied together with its .git, run `wl a2a host --new-id` in one of them",
        ));
    }
    let (named, mine) = match (&packet.to.host_id, &packet.to.label) {
        (Some(id), _) => (id.clone(), *id == own.host_id),
        (None, Some(label)) => (label.clone(), Some(label) == own.label.as_ref()),
        (None, None) => (String::new(), false),
    };
    if mine {
        return Ok(());
    }
    let own_name = match &own.label {
        Some(label) => format!("'{label}' ({})", own.host_id),
        None => format!(
            "{} and has no label; `wl a2a host --label <name>` sets one",
            own.host_id
        ),
    };
    Err(refusal(
        "wrong_addressee",
        format!(
            "the packet is for host '{}'; this one is {own_name}",
            named.escape_debug().take(64).collect::<String>()
        ),
    ))
}

/// Why no agent can have this id, or `None` when one can.
fn sender_refused(peer_id: &str) -> Option<&'static str> {
    let id = peer_id.trim();
    if id.is_empty() || id.len() > 256 {
        Some("the sender has no usable id")
    } else if has_unseen_character(id) {
        Some("the sender's id has hidden characters")
    } else if is_reserved_person_name(id) {
        Some("the sender uses a name reserved for the person")
    } else if is_reserved_steward_name(id) || is_reserved_gitpulse_name(id) {
        Some("the sender uses a name reserved for Waylode")
    } else if identity::reserved_selector(id).is_some() {
        Some("the sender's id reads as a selector")
    } else {
        None
    }
}

/// `peer` as this clone keeps it, or `None` when its id is not one an agent can have. Any other
/// field that is out of shape is left out.
fn accepted_peer(peer: PacketPeer) -> Option<PacketPeer> {
    if sender_refused(&peer.peer_id).is_some() {
        return None;
    }
    let short = |value: Option<String>, max: usize| {
        value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && v.len() <= max && !has_unseen_character(v))
    };
    Some(PacketPeer {
        peer_id: peer.peer_id.trim().to_string(),
        provider: short(Some(peer.provider), 32).unwrap_or_else(|| "unknown".into()),
        callsign: peer.callsign.and_then(|c| identity::callsign_from(&c).ok()),
        role: short(peer.role, 64).filter(|r| super::require_role_not_steward(r).is_ok()),
        job_id: short(peer.job_id, 64).filter(|j| identity::is_valid_job_id(j)),
        branch: short(peer.branch, 256),
        model: short(peer.model, 64),
        status_note: short(peer.status_note, 512),
        skills: peer
            .skills
            .into_iter()
            .take(32)
            .filter_map(|s| short(Some(s), 64))
            .collect(),
    })
}

/// The local agent a message is for: by id, then by callsign. Never by role or branch, which are
/// this clone's words.
fn addressee(peers: &[ReconciledPeer], name: &str) -> Option<PeerRecord> {
    for by in [
        identity::answers_to_id as fn(&PeerRecord, &str) -> bool,
        identity::answers_to_callsign,
    ] {
        let matched: Vec<&ReconciledPeer> = peers.iter().filter(|p| by(&p.record, name)).collect();
        match best_named_peer(&matched, name) {
            Some(Ok(peer)) => return Some(peer.record),
            Some(Err(super::PeerResolutionError::Unreachable { peer, .. })) => {
                return Some(peer.record)
            }
            Some(Err(_)) => return None,
            None => {}
        }
    }
    None
}

/// An imported message ready to post, and the one it was made from.
struct Incoming {
    prepared: PreparedBusMessage,
    to: PeerOrName,
}

enum PeerOrName {
    Peer(Box<PeerRecord>),
    Name(String),
}

impl PeerOrName {
    fn id(&self) -> &str {
        match self {
            Self::Peer(peer) => &peer.peer_id,
            Self::Name(name) => name,
        }
    }
}

/// Checks `m` and makes the row it becomes. `Err` is why it is refused, for its sender to read.
fn incoming(
    host: &PacketHost,
    own: &HostState,
    peers: &[ReconciledPeer],
    m: &PacketMessage,
    now: u64,
) -> Result<Incoming, String> {
    if let Some(why) = sender_refused(&m.from.peer_id) {
        return Err(why.to_string());
    }
    let to = m.to.trim();
    if to.is_empty()
        || to.len() > 128
        || has_unseen_character(to)
        || identity::is_group_selector(to)
        || identity::reserved_selector(to).is_some()
    {
        return Err("the message names no single agent".into());
    }
    let to = addressee(peers, to).map_or_else(
        || PeerOrName::Name(to.to_string()),
        |peer| PeerOrName::Peer(Box::new(peer)),
    );
    let kind = sanitize_token("kind", &m.kind, 64).map_err(CommandError::into_message)?;
    if has_unseen_character(&kind) || m.thread_key.as_deref().is_some_and(has_unseen_character) {
        return Err("its kind or thread key has hidden characters".into());
    }
    let labels = MessageLabels {
        job_id: m
            .job_id
            .clone()
            .filter(|j| identity::is_valid_job_id(j.trim())),
        from_role: m.from.role.clone().filter(|r| {
            !has_unseen_character(r) && r.len() <= 64 && super::require_role_not_steward(r).is_ok()
        }),
        from_callsign: m
            .from
            .callsign
            .as_deref()
            .and_then(|c| identity::callsign_from(c).ok()),
        change: None,
    };
    let in_reply_to = m
        .in_reply_to
        .as_ref()
        .filter(|parent| is_host_id(&parent.host_id) && valid_request_id(&parent.msg_id))
        .map(|parent| {
            if parent.host_id == own.host_id {
                parent.msg_id.clone()
            } else {
                local_message_id(&parent.host_id, &parent.msg_id)
            }
        });
    let mut prepared = prepare_bus_message(
        MessageOrigin::RemoteAgent,
        &remote_peer_id(&host.host_id, m.from.peer_id.trim()),
        Some(to.id()),
        Some(&local_thread_key(
            &host.host_id,
            m.thread_key.as_deref(),
            &m.msg_id,
        )),
        &local_kind(&kind),
        &m.body,
        m.branch.as_deref().filter(|b| b.trim().len() <= 256),
        Some(&local_message_id(&host.host_id, &m.msg_id)),
        in_reply_to.as_deref(),
        m.hop.clamp(1, 32),
        DEFAULT_MAX_HOPS,
        true,
        false,
        labels,
    )
    .map_err(CommandError::into_message)?;
    prepared.change_brief = m
        .change_brief
        .as_ref()
        .and_then(|brief| brief.received(now, &prepared.trimmed_body));
    prepared.remote = Some(RemoteOrigin {
        host_id: host.host_id.clone(),
        host_label: host.label.clone(),
        peer_id: m.from.peer_id.trim().to_string(),
        msg_id: m.msg_id.clone(),
        kind,
        sent_at_ms: m.created_at_ms.min(now),
        in_reply_to,
    });
    Ok(Incoming { prepared, to })
}

/// Posts what the packet in `bytes` holds for this host, records its agents and applies its
/// receipts. The whole packet is refused, with nothing changed, when it is too large, malformed,
/// of a newer version, from this host, for another or of another repository; a single message is
/// refused on its own, and its sender is told why.
///
/// The ledger is written before the first row and the mailbox last, so whatever this stops at,
/// reading the packet again finishes it and delivers nothing twice.
pub fn import_packet(repo_path: &str, bytes: &[u8]) -> Result<ImportReport, CommandError> {
    let mut packet = decode(bytes)?;
    let (repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let own = with_bus_lock(&lanes_dir, true, || host_in_lock(&lanes_dir))?;
    require_addressed_here(&packet, &own)?;
    require_same_repo(&repo_digests(&repo), &packet.repo)?;
    let now = now_epoch_ms();
    let ahead = packet.created_at_ms.saturating_sub(now);
    if ahead > MAX_CLOCK_AHEAD_MS {
        return Err(refusal(
            "packet_clock_ahead",
            format!(
                "it says it was written {} minute(s) after now by this host's clock; set the clock that is wrong and export again",
                ahead / 60_000
            ),
        ));
    }
    packet.from_host.label = packet
        .from_host
        .label
        .as_deref()
        .and_then(|label| label_from(label).ok());
    let listed = if packet.messages.is_empty() {
        Vec::new()
    } else {
        super::list_reconciled_peers(repo_path)?
    };

    let mut report = ImportReport {
        packet_id: packet.packet_id.chars().take(64).collect(),
        from_host_id: packet.from_host.host_id.clone(),
        from_label: packet.from_host.label.clone(),
        peers_updated: false,
        peers: 0,
        peers_refused: 0,
        receipts_applied: 0,
        messages: Vec::new(),
        note: None,
    };
    let host_id = packet.from_host.host_id.clone();
    let mut to_deposit: Vec<(usize, Box<PeerRecord>, AgentBusMessage)> = Vec::new();

    with_bus_lock(&lanes_dir, true, || {
        // Every file is read before one is written: an unreadable one refuses the packet whole.
        let mut registry: RemotePeersState = read_state(&lanes_dir, REMOTE_PEERS_FILE)?;
        let mut outbox: OutboxState = read_state(&lanes_dir, OUTBOX_FILE)?;
        let mut ledger: LedgerState = read_state(&lanes_dir, LEDGER_FILE)?;
        let on_bus = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE))?;

        record_host(&mut registry, &mut packet, now, &mut report);
        report.note = label_clash(&registry, &own, &host_id);
        write_state(&lanes_dir, REMOTE_PEERS_FILE, &registry)?;
        report.receipts_applied = apply_receipts(&mut outbox, &host_id, &packet.receipts, now);
        if report.receipts_applied > 0 {
            write_state(&lanes_dir, OUTBOX_FILE, &outbox)?;
        }
        if packet.messages.is_empty() {
            return Ok(());
        }

        let mut room = MAX_UNREAD_REMOTE_ROWS.saturating_sub(
            on_bus
                .messages
                .iter()
                .filter(|m| {
                    m.remote.is_some()
                        && m.read_by.is_empty()
                        && now.saturating_sub(m.created_at_ms) < pending_ttl_ms()
                })
                .count(),
        );
        ledger.trim(now, MAX_LEDGER_ENTRIES);
        let floor = ledger.floors.get(&host_id).copied().unwrap_or(0);
        let mut to_post: Vec<(usize, Incoming)> = Vec::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for m in &packet.messages {
            let at = report.messages.len();
            let mut row = ImportedMessage {
                msg_id: m.msg_id.chars().take(64).collect(),
                local_id: None,
                to_peer: None,
                outcome: "refused".into(),
                reason: None,
            };
            if !valid_request_id(&m.msg_id) {
                // No id to remember it by, so its sender cannot be told either.
                row.msg_id = row.msg_id.escape_debug().collect();
                row.reason = Some("its id is not a message id".into());
                report.messages.push(row);
                continue;
            }
            // The first of two under one id is the message, and what the sender is told is about it.
            if !seen.insert(&m.msg_id) {
                row.reason = Some("its id already carried another message".into());
                report.messages.push(row);
                continue;
            }
            // By the sender's clock throughout, or a repeat would look newer than the first copy.
            let created = m.created_at_ms;
            let held = ledger.index_of(&host_id, &m.msg_id);
            if let Some(entry) = held.map(|i| &mut ledger.entries[i]) {
                // An import that stopped before this one was done, and its addressee read it since:
                // it has the message, also when the row is gone by now.
                if entry.read_at_ms.is_some() && entry.stage != LedgerStage::Refused {
                    entry.stage = LedgerStage::Done;
                }
                if matches!(entry.stage, LedgerStage::Done | LedgerStage::Refused) {
                    if entry.stage == LedgerStage::Done {
                        row.outcome = "duplicate".into();
                    }
                    row.local_id =
                        (entry.stage == LedgerStage::Done).then(|| entry.local_id.clone());
                    row.to_peer.clone_from(&entry.to_peer);
                    row.reason.clone_from(&entry.reason);
                    report.messages.push(row);
                    continue;
                }
            } else if created > now.saturating_add(MAX_CLOCK_AHEAD_MS) {
                row.outcome = "deferred".into();
                row.reason = Some(
                    "it is stamped later than this host's clock; it is taken once that time has come"
                        .into(),
                );
                report.messages.push(row);
                continue;
            } else if now.saturating_sub(created) >= MESSAGE_LIFETIME_MS || created <= floor {
                row.outcome = "too_old".into();
                row.reason =
                    Some("it is older than this host remembers, so it may be a copy".into());
                report.messages.push(row);
                continue;
            }
            let local_id = local_message_id(&host_id, &m.msg_id);
            // An import that stopped after the row was made: the row is the message, whatever its
            // addressee or the packet would make of it now.
            let sender = remote_peer_id(&host_id, m.from.peer_id.trim());
            let posted = held.and_then(|i| {
                let made = on_bus
                    .messages
                    .iter()
                    .find(|r| r.msg_id.as_ref() == Some(&local_id) && r.from_agent == sender)?;
                Some((i, made))
            });
            if let Some((i, made)) = posted {
                ledger.entries[i].stage = LedgerStage::Posted;
                row.outcome = "bus_only".into();
                row.to_peer.clone_from(&made.to_agent);
                row.local_id = Some(local_id);
                row.reason.clone_from(&ledger.entries[i].reason);
                if let Some(peer) = made
                    .to_agent
                    .as_deref()
                    .and_then(|to| addressee(&listed, to))
                {
                    to_deposit.push((at, Box::new(peer), made.clone()));
                }
                report.messages.push(row);
                continue;
            }
            let before = held.map(|i| &ledger.entries[i]);
            let mut entry = LedgerEntry {
                host_id: host_id.clone(),
                msg_id: m.msg_id.clone(),
                local_id,
                stage: LedgerStage::Pending,
                reason: None,
                from_peer: String::new(),
                kind: String::new(),
                to_peer: None,
                in_reply_to: None,
                created_at_ms: created,
                changed_at_ms: now,
                read_at_ms: before.and_then(|e| e.read_at_ms),
                told: before.and_then(|e| e.told.clone()),
                told_at_ms: before.and_then(|e| e.told_at_ms),
            };
            match incoming(&packet.from_host, &own, &listed, m, now) {
                Err(why) => {
                    entry.stage = LedgerStage::Refused;
                    entry.reason = Some(why.chars().take(200).collect());
                    row.reason.clone_from(&entry.reason);
                }
                Ok(_) if held.is_none() && room == 0 => {
                    row.outcome = "deferred".into();
                    row.reason = Some(format!(
                        "{MAX_UNREAD_REMOTE_ROWS} messages from other hosts wait unread here"
                    ));
                    report.messages.push(row);
                    continue;
                }
                Ok(ready) => {
                    room = room.saturating_sub(1);
                    entry.from_peer.clone_from(&ready.prepared.from);
                    if let Some(origin) = &ready.prepared.remote {
                        entry.kind.clone_from(&origin.kind);
                        entry.in_reply_to.clone_from(&origin.in_reply_to);
                    }
                    entry.to_peer = Some(ready.to.id().to_string());
                    row.to_peer.clone_from(&entry.to_peer);
                    row.local_id = Some(entry.local_id.clone());
                    row.outcome = "bus_only".into();
                    if let PeerOrName::Name(name) = &ready.to {
                        entry.reason = Some(format!(
                            "no agent '{}' is known there; it waits on the bus",
                            name.chars().take(80).collect::<String>()
                        ));
                        row.reason.clone_from(&entry.reason);
                    }
                    to_post.push((at, ready));
                }
            }
            match held {
                Some(i) => ledger.entries[i] = entry,
                None => ledger.entries.push(entry),
            }
            report.messages.push(row);
        }
        write_state(&lanes_dir, LEDGER_FILE, &ledger)?;

        for (at, ready) in to_post {
            let local_id = report.messages[at].local_id.clone().unwrap_or_default();
            let stage = match append_bus_message_in_lock(&lanes_dir, ready.prepared) {
                Ok(row) => {
                    if let PeerOrName::Peer(peer) = ready.to {
                        to_deposit.push((at, peer, row));
                    }
                    LedgerStage::Posted
                }
                // The packet names one message twice with two texts, or the row is of another.
                Err(e) if e.message().contains(super::ANOTHER_PAYLOAD) => {
                    report.messages[at].outcome = "refused".into();
                    report.messages[at].reason =
                        Some("its id already carried another message".into());
                    LedgerStage::Refused
                }
                Err(e) => return Err(e),
            };
            if let Some(entry) = ledger.entries.iter_mut().find(|e| e.local_id == local_id) {
                entry.stage = stage;
                if stage == LedgerStage::Refused {
                    entry.reason.clone_from(&report.messages[at].reason);
                }
            }
        }
        write_state(&lanes_dir, LEDGER_FILE, &ledger)
    })?;

    let root = find_git_root(&repo).unwrap_or(repo);
    finish_import(&lanes_dir, &root, &to_deposit, &mut report)?;
    Ok(report)
}

/// The last step of an import: leaves each posted message in its addressee's mailbox and records
/// that it is done.
///
/// Another import can have finished one of them since its row was made, and its addressee can have
/// read it: the mailbox forgets a message that was read long before the ledger does. So the ledger
/// is asked again here, and the bus stays locked until it says "done", which leaves no moment in
/// which two imports deposit one message. No reader holds a mailbox while it waits for the bus.
fn finish_import(
    lanes_dir: &Path,
    root: &Path,
    to_deposit: &[(usize, Box<PeerRecord>, AgentBusMessage)],
    report: &mut ImportReport,
) -> Result<(), CommandError> {
    with_bus_lock(lanes_dir, true, || {
        let mut ledger: LedgerState = read_state(lanes_dir, LEDGER_FILE)?;
        for (at, peer, row) in to_deposit {
            let Some(entry) = ledger
                .entries
                .iter()
                .find(|e| Some(&e.local_id) == row.msg_id.as_ref())
            else {
                continue;
            };
            if entry.stage != LedgerStage::Posted {
                report.messages[*at].outcome = "duplicate".into();
            } else if entry.read_at_ms.is_none() && row.read_by.is_empty() {
                match deposit(peer, row, root) {
                    Ok(()) => report.messages[*at].outcome = "mailbox".into(),
                    Err(why) => report.messages[*at].reason = Some(why),
                }
            }
        }
        let mut changed = false;
        for m in &report.messages {
            if let Some(entry) = ledger.entries.iter_mut().find(|e| {
                e.stage == LedgerStage::Posted && Some(&e.local_id) == m.local_id.as_ref()
            }) {
                entry.stage = LedgerStage::Done;
                changed = true;
            }
        }
        if changed {
            write_state(lanes_dir, LEDGER_FILE, &ledger)?;
        }
        Ok(())
    })
}

fn pending_ttl_ms() -> u64 {
    u64::try_from(crate::agent_mailbox::PENDING_TTL.as_millis()).unwrap_or(u64::MAX)
}

/// Takes the packet's host and agents into the registry, unless a newer packet is there already:
/// packets can arrive out of order, and an old list must not bring back who has left.
fn record_host(
    registry: &mut RemotePeersState,
    packet: &mut Packet,
    now: u64,
    report: &mut ImportReport,
) {
    let written = packet.created_at_ms;
    let host_id = &packet.from_host.host_id;
    let known = registry.hosts.iter().position(|h| h.host_id == *host_id);
    if known.is_some_and(|at| registry.hosts[at].newest_packet_ms() > written) {
        return;
    }
    let known = known.map(|at| registry.hosts.remove(at));
    let offered = packet.peers.len();
    let mut seen = BTreeSet::new();
    let mut peers: Vec<PacketPeer> = std::mem::take(&mut packet.peers)
        .into_iter()
        .filter_map(accepted_peer)
        .filter(|p| seen.insert(remote_peer_id(host_id, &p.peer_id)))
        .collect();
    report.peers_updated = true;
    report.peers = peers.len();
    report.peers_refused = offered - peers.len();
    let last_seen_ms = match &known {
        // The same packet again is no newer sign of life.
        Some(host) if host.packet_at_ms == written => host.last_seen_ms,
        _ => written.min(now),
    };
    if packet.peers_truncated {
        // Who is missing from a list that was cut may still be there.
        let before = known.map(|host| host.peers).unwrap_or_default();
        peers.extend(
            before
                .into_iter()
                .filter(|p| seen.insert(remote_peer_id(host_id, &p.peer_id))),
        );
        peers.truncate(MAX_HOST_PEERS);
    }
    let mut host = RemoteHost {
        host_id: host_id.clone(),
        label: packet.from_host.label.clone(),
        last_seen_ms,
        packet_at_ms: written,
        peers,
        partial: packet.peers_truncated,
    };
    while host.bytes() > MAX_HOST_BYTES && host.peers.pop().is_some() {
        host.partial = true;
    }
    // The others, the most recently seen first, for as long as there is room.
    registry
        .hosts
        .sort_by_key(|h| std::cmp::Reverse(h.last_seen_ms));
    registry.hosts.truncate(MAX_REMOTE_HOSTS - 1);
    let mut room = MAX_REGISTRY_BYTES.saturating_sub(host.bytes());
    let mut full = false;
    registry.hosts.retain(|h| {
        let size = h.bytes().saturating_add(1);
        full = full || size > room;
        if !full {
            room -= size;
        }
        !full
    });
    registry.hosts.push(host);
}

/// What to tell the person when the label of `host_id` names another host here too.
fn label_clash(registry: &RemotePeersState, own: &HostState, host_id: &str) -> Option<String> {
    let host = registry.hosts.iter().find(|h| h.host_id == host_id)?;
    let label = host.label.as_deref()?;
    let whose = if own.label.as_deref() == Some(label) {
        "this host has too"
    } else if registry
        .hosts
        .iter()
        .any(|h| h.host_id != host_id && h.label.as_deref() == Some(label))
    {
        "another host has too"
    } else {
        return None;
    };
    Some(format!(
        "that host is labelled '{label}', which {whose}; name its agents by its id, <callsign>@{host_id}, until one of them is renamed with `wl a2a host --label <name>`"
    ))
}

/// Applies `receipts` to the messages this clone sent to `host_id`, and to no other's: a host
/// answers only for its own mail. A receipt never takes a message back a step.
fn apply_receipts(
    outbox: &mut OutboxState,
    host_id: &str,
    receipts: &[PacketReceipt],
    now: u64,
) -> usize {
    let mut applied = 0usize;
    for receipt in receipts {
        let stage = match receipt.state.as_str() {
            "received" => OutboxStage::Received,
            "read" => OutboxStage::Read,
            "refused" => OutboxStage::Refused,
            _ => continue,
        };
        let Some(entry) = outbox
            .entries
            .iter_mut()
            .find(|e| e.host_id == host_id && e.message.msg_id == receipt.msg_id)
        else {
            continue;
        };
        let news = match entry.stage {
            // Nothing was sent, so there is nothing to answer.
            OutboxStage::Queued if entry.in_packets.is_empty() => false,
            OutboxStage::Read | OutboxStage::Refused => false,
            // The packet arrived, and this host stopped before it could record that it went out.
            OutboxStage::Queued => true,
            OutboxStage::Exported | OutboxStage::Unanswered => true,
            OutboxStage::Received => stage == OutboxStage::Read,
        };
        if !news {
            continue;
        }
        entry.stage = stage;
        entry.answered_at_ms = Some(now);
        entry.read_at_ms =
            (stage == OutboxStage::Read).then(|| receipt.read_at_ms.unwrap_or(now).min(now));
        entry.reason = receipt.reason.as_deref().map(|why| {
            why.chars()
                .filter(|c| !has_unseen_character(&c.to_string()))
                .take(200)
                .collect()
        });
        entry.message.forget_text();
        applied += 1;
    }
    applied
}

/// Leaves `row` in its addressee's mailbox, for a hook to show while the agent is working. The
/// envelope never wakes it. `Err` is why it is on the bus only.
///
/// The notice a full mailbox gives for this clone's own messages is not used: it can wake the
/// agent, and another host could fill the mailbox to that end.
fn deposit(peer: &PeerRecord, row: &AgentBusMessage, root: &Path) -> Result<(), String> {
    let session = peer
        .provider_session_id
        .as_deref()
        .and_then(|sid| identity::provider_session_key(sid, None))
        .ok_or("the agent has no session with a mailbox")?;
    let mailbox = Mailbox::at_default().map_err(|e| e.to_string())?;
    let now = SystemTime::now();
    let from_other_hosts = mailbox
        .peek_pending(&session, crate::agent_mailbox::MAX_PENDING, now)
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|envelope| {
            matches!(&envelope.provenance, EnvelopeProvenance::TeammatePeerAgent { msg_id, .. }
                if row.msg_id.as_ref() != Some(msg_id))
        })
        .count();
    if from_other_hosts >= MAX_REMOTE_PENDING {
        return Err("the agent's mailbox holds as many messages from other hosts as it may".into());
    }
    let msg_id = row.msg_id.clone().unwrap_or_default();
    let (preview, truncated) = crate::agent_mailbox::preview_for_mailbox(&row.body, &msg_id);
    let origin = row.remote.as_ref();
    let host_id = origin.map(|o| o.host_id.clone()).unwrap_or_default();
    let provenance = EnvelopeProvenance::TeammatePeerAgent {
        msg_id: msg_id.clone(),
        space_id: "a2a-packet".into(),
        from_member: origin
            .and_then(|o| o.host_label.clone())
            .unwrap_or_else(|| host_id.clone()),
        from_device: host_id,
        from_peer: row.from_agent.clone(),
        provider: origin
            .and_then(|o| o.peer_id.split_once(':'))
            .map_or_else(|| "peer".to_string(), |(provider, _)| provider.to_string()),
        branch: row.branch.clone().unwrap_or_default(),
        thread_key: row.thread_key.clone().unwrap_or_default(),
        hop: row.hop.unwrap_or(1),
        max_hops: DEFAULT_MAX_HOPS,
        handoff_id: String::new(),
        allow_auto_wake: false,
        repo_root: root.to_string_lossy().into_owned(),
        truncated_in_bus: truncated,
        labels: MessageLabels::on(row),
        to_provider: super::addressed_provider(peer),
    };
    match mailbox.deposit_with_provenance(&session, &msg_id, &preview, provenance, now) {
        Ok(_) => Ok(()),
        Err(MailboxError::Full(_)) => Err("the agent's mailbox is full".into()),
        Err(e) => Err(e.to_string()),
    }
}

// ---------------------------------------------------------------------------------------------
// Reading what came in

/// Notes in the ledger that the addressee read these messages, for the receipt the next packet
/// carries. The ledger is asked, not the bus: a message can be read from its mailbox after its row
/// is gone. Somebody else reading one is no receipt.
pub(super) fn note_read_in_lock(
    lanes_dir: &Path,
    msg_ids: &BTreeSet<String>,
    reader_aliases: &BTreeSet<String>,
) -> Result<(), CommandError> {
    if !msg_ids.iter().any(|id| id.starts_with(LOCAL_ID_PREFIX)) {
        return Ok(());
    }
    let mut ledger: LedgerState = read_state(lanes_dir, LEDGER_FILE)?;
    let now = now_epoch_ms();
    let mut changed = false;
    for entry in &mut ledger.entries {
        if msg_ids.contains(&entry.local_id)
            && entry.read_at_ms.is_none()
            && entry.stage != LedgerStage::Refused
            && entry
                .to_peer
                .as_deref()
                .is_some_and(|to| alias_matches_set(to, reader_aliases))
        {
            entry.read_at_ms = Some(now);
            entry.changed_at_ms = now;
            changed = true;
        }
    }
    if changed {
        write_state(lanes_dir, LEDGER_FILE, &ledger)?;
    }
    Ok(())
}

/// Where the message a teammate envelope carries is from, when this file made the envelope:
/// `msg_id` is the local id it gave a message of `from_peer`. Any other teammate envelope carries
/// an id its sender chose, which may spell a local message's, so it is neither looked up nor
/// acknowledged on this bus.
///
/// Read from the ledger, so it also answers for a message whose row is gone.
pub fn imported_origin(repo_path: &str, msg_id: &str, from_peer: &str) -> Option<RemoteOrigin> {
    if !msg_id.starts_with(LOCAL_ID_PREFIX) || !is_remote_peer_id(from_peer) {
        return None;
    }
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path).ok()?;
    with_bus_lock(&lanes_dir, false, || {
        let ledger: LedgerState = read_state(&lanes_dir, LEDGER_FILE)?;
        Ok(ledger
            .entries
            .iter()
            .find(|e| e.local_id == msg_id && e.from_peer == from_peer)
            .map(|e| RemoteOrigin {
                host_id: e.host_id.clone(),
                host_label: None,
                peer_id: from_peer
                    .splitn(3, ':')
                    .nth(2)
                    .unwrap_or(from_peer)
                    .to_string(),
                msg_id: e.msg_id.clone(),
                kind: if e.kind.is_empty() {
                    "note".to_string()
                } else {
                    e.kind.clone()
                },
                sent_at_ms: e.created_at_ms.min(now_epoch_ms()),
                in_reply_to: e.in_reply_to.clone(),
            }))
    })
    .ok()
    .flatten()
}

/// Whether [`imported_origin`] knows this message.
pub fn is_imported_message(repo_path: &str, msg_id: &str, from_peer: &str) -> bool {
    imported_origin(repo_path, msg_id, from_peer).is_some()
}

#[cfg(test)]
mod tests;
