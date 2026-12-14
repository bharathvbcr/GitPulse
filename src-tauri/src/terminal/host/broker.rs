//! Per-session stateful PTY broker for multi-client `waylode-ptyd`.
//!
//! Decouples PTY output draining, per-client ring cursors, per-client
//! flow-control credit windows, lease transfer on reconnect, and pluggable
//! resize arbitration from the single-attachment in-process `Engine` model.
//!
//! Invariants:
//! - Every live session owns one bounded ring buffer (`BROKER_RING_BYTES`)
//!   indexed by a monotonic byte offset `total_written`.
//! - Every attached client owns an independent `cursor` and `ClientFlowWindow`.
//!   A stalled observer sheds on its own stream (and is dropped once its lag
//!   exceeds `OBSERVER_MAX_LAG_BYTES`) without stalling PTY reads or healthy
//!   desktop controllers.
//! - Replayed bytes are always stripped of terminal cursor-position queries
//!   (`cursor_query::without_queries`) so reconnecting or secondary viewers
//!   never trigger duplicate query replies.
//! - Resize arbitration (`PrimaryController`, `LastActiveInput`,
//!   `SmallestAttachedViewport`) is evaluated per session on every
//!   `Request::Resize` and `Request::Attach`.

use super::proto::{CapabilityFlags, ClientRole, ResizePolicy};
use crate::terminal::{cursor_query, OUTPUT_CHUNK_BYTES, SHED_NOTICE};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

/// Bounded ring buffer capacity per session (matches `flow::OUTPUT_WINDOW`).
pub const BROKER_RING_BYTES: usize = 512 * 1024;

/// Default per-client unacknowledged output credit window.
pub const CLIENT_OUTPUT_WINDOW: usize = 512 * 1024;

/// Maximum cursor lag allowed for an observer before its stream is dropped to
/// prevent unbounded host memory growth.
pub const OBSERVER_MAX_LAG_BYTES: u64 = BROKER_RING_BYTES as u64;

/// Notice emitted to an observer whose stream was shed/dropped due to excessive lag.
pub const OBSERVER_DROPPED_NOTICE: &str =
    "Observer stream lagged past the session buffer and was dropped; reattach to resume.";

/// Non-blocking routing decision for one client's flow-control window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowDecision {
    /// Credit reserved; deliver this chunk.
    Deliver,
    /// Client caught up from shedding; credit reserved and deliver this chunk.
    Resume,
    /// Client window is full; shed this chunk without blocking the PTY or peers.
    Shed {
        /// True on the first shed chunk so a single loss notice is emitted.
        began: bool,
    },
}

/// Independent per-client flow-control credit window.
#[derive(Debug, Clone)]
pub struct ClientFlowWindow {
    window: usize,
    pending: usize,
    uncertain: usize,
    shedding: bool,
    dropped_bytes: u64,
}

impl Default for ClientFlowWindow {
    fn default() -> Self {
        Self::with_window(CLIENT_OUTPUT_WINDOW)
    }
}

impl ClientFlowWindow {
    /// Creates a credit window of `window` bytes.
    pub fn with_window(window: usize) -> Self {
        Self {
            window: window.max(1),
            pending: 0,
            uncertain: 0,
            shedding: false,
            dropped_bytes: 0,
        }
    }

    /// Attempts to reserve `bytes` of credit without blocking.
    pub fn try_reserve(&mut self, bytes: usize) -> FlowDecision {
        if bytes == 0 {
            return FlowDecision::Deliver;
        }
        let resume_at = self.window / 2;
        if self.shedding {
            if self.pending <= resume_at && self.pending.saturating_add(bytes) <= self.window {
                self.shedding = false;
                self.pending += bytes;
                return FlowDecision::Resume;
            }
            self.dropped_bytes = self.dropped_bytes.saturating_add(bytes as u64);
            return FlowDecision::Shed { began: false };
        }
        if self.pending.saturating_add(bytes) <= self.window {
            self.pending += bytes;
            FlowDecision::Deliver
        } else {
            self.shedding = true;
            self.dropped_bytes = self.dropped_bytes.saturating_add(bytes as u64);
            FlowDecision::Shed { began: true }
        }
    }

    /// Credits `bytes` acknowledged by this client. Returns `Ok(true)` if the
    /// client transitioned out of shedding and is ready to catch up.
    pub fn acknowledge(&mut self, bytes: usize) -> Result<bool, String> {
        if bytes == 0 || bytes > self.pending.saturating_add(self.uncertain) {
            return Err("Invalid terminal output acknowledgement".into());
        }
        let from_uncertain = bytes.min(self.uncertain);
        self.uncertain -= from_uncertain;
        let from_pending = (bytes - from_uncertain).min(self.pending);
        self.pending -= from_pending;
        let resumed = self.shedding && self.pending <= self.window / 2;
        if resumed {
            self.shedding = false;
        }
        Ok(resumed)
    }

    /// Releases `bytes` from `pending` into `uncertain` after a failed/shed
    /// outbox push and puts this client into shedding mode.
    pub fn shed_send_failure(&mut self, bytes: usize) -> bool {
        let released = bytes.min(self.pending);
        self.pending -= released;
        self.uncertain = self.uncertain.saturating_add(released).min(self.window);
        if self.shedding {
            false
        } else {
            self.shedding = true;
            true
        }
    }

    /// Whether this client is currently shedding output.
    pub fn is_shedding(&self) -> bool {
        self.shedding
    }

    /// Remaining credit available in this client's window.
    pub fn available(&self) -> usize {
        self.window.saturating_sub(self.pending)
    }

    /// Total bytes dropped due to backpressure on this client.
    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    /// Resets credit accounting (e.g. on fresh attach or lease replacement).
    pub fn reset(&mut self) {
        self.pending = 0;
        self.uncertain = 0;
        self.shedding = false;
    }
}

/// One client's subscription state within a [`SessionBroker`].
#[derive(Debug, Clone)]
pub struct ClientStream {
    pub conn_id: u64,
    pub client_instance_id: String,
    pub role: ClientRole,
    pub capabilities: CapabilityFlags,
    /// Next monotonic byte offset to deliver to this client.
    pub cursor: u64,
    /// Independent flow-control credit window.
    pub flow: ClientFlowWindow,
    /// Last viewport `(rows, cols)` reported by this client.
    pub viewport: Option<(u16, u16)>,
    /// Monotonic join order for deterministic primary controller promotion.
    pub joined_seq: u64,
    /// Monotonic sequence of this client's last human input.
    pub last_input_seq: u64,
    /// True once a lagging observer stream has been dropped to bound RAM.
    pub dropped_for_lag: bool,
}

/// Result of attaching a client to a [`SessionBroker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachOutcome {
    /// Query-stripped replay chunks to enqueue for this client before replying.
    pub replay_chunks: Vec<Vec<u8>>,
    /// Bytes missed before the oldest retained byte in the ring (when a
    /// `resume_offset` fell behind the ring buffer).
    pub lost_bytes: u64,
    /// Arbitrated target PTY size to apply, if permitted and changed.
    pub target_resize: Option<(u16, u16)>,
    /// Whether the replay covers all bytes ever produced by this session.
    pub replay_is_whole: bool,
    /// Whether the session has already reached EOF.
    pub ended: bool,
}

/// Delivery action produced by [`SessionBroker::on_output`] or [`SessionBroker::acknowledge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerDelivery {
    /// Deliver raw output bytes to `conn_id`.
    Output { conn_id: u64, bytes: Vec<u8> },
    /// Deliver a loss notice to `conn_id`.
    Loss { conn_id: u64, message: String },
    /// An observer stream exceeded lag bounds and was dropped.
    ObserverDropped { conn_id: u64, message: String },
}

/// Result of [`SessionBroker::on_output`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDispatch {
    /// Per-client delivery actions.
    pub deliveries: Vec<BrokerDelivery>,
    /// True when at least one controller received the output chunk (so a view
    /// can answer any terminal cursor-position query in it).
    pub delivered_to_controller: bool,
}

/// Replay state produced when a client lease is atomically transferred to a
/// reconnecting socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseTransferItem {
    pub session: String,
    pub replay_chunks: Vec<Vec<u8>>,
    pub lost_bytes: u64,
    pub ended: bool,
}

/// Stateful per-session broker managing ring storage, independent client
/// cursors, flow-control windows, lease transfers, and resize arbitration.
pub struct SessionBroker {
    session_id: String,
    ring: VecDeque<u8>,
    ring_capacity: usize,
    client_window: usize,
    total_written: u64,
    ended: bool,
    resize_policy: ResizePolicy,
    primary_controller: Option<u64>,
    last_active_input: Option<u64>,
    current_size: Option<(u16, u16)>,
    join_seq: u64,
    input_seq: u64,
    clients: HashMap<u64, ClientStream>,
    /// Last delivered cursor per detached `client_instance_id` so reattaching
    /// with `resume_offset: None` accurately reports bytes evicted while away.
    detached_cursors: HashMap<String, u64>,
}

impl SessionBroker {
    /// Creates a new broker for `session_id` with default buffer sizes.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self::with_limits(session_id, BROKER_RING_BYTES, CLIENT_OUTPUT_WINDOW)
    }

    /// Creates a new broker with explicit ring and per-client window limits
    /// (used by tests to exercise shedding and ring wraparound quickly).
    pub fn with_limits(
        session_id: impl Into<String>,
        ring_capacity: usize,
        client_window: usize,
    ) -> Self {
        let cap = ring_capacity.max(1);
        Self {
            session_id: session_id.into(),
            ring: VecDeque::with_capacity(cap.min(64 * 1024)),
            ring_capacity: cap,
            client_window: client_window.max(1),
            total_written: 0,
            ended: false,
            resize_policy: ResizePolicy::PrimaryController,
            primary_controller: None,
            last_active_input: None,
            current_size: None,
            join_seq: 0,
            input_seq: 0,
            clients: HashMap::new(),
            detached_cursors: HashMap::new(),
        }
    }

    /// Monotonic byte offset of the oldest byte currently retained in the ring.
    pub fn base_offset(&self) -> u64 {
        self.total_written.saturating_sub(self.ring.len() as u64)
    }

    /// Monotonic byte offset of the end of the ring.
    pub fn total_written(&self) -> u64 {
        self.total_written
    }

    /// Current resize arbitration policy for this session.
    pub fn resize_policy(&self) -> ResizePolicy {
        self.resize_policy
    }

    /// Whether `conn_id` is currently attached (and not dropped for lag).
    pub fn is_attached(&self, conn_id: u64) -> bool {
        self.clients
            .get(&conn_id)
            .is_some_and(|c| !c.dropped_for_lag)
    }

    /// Number of active attached clients.
    pub fn attached_count(&self) -> usize {
        self.clients.values().filter(|c| !c.dropped_for_lag).count()
    }

    /// Whether any active controller is attached.
    pub fn has_attached_controller(&self) -> bool {
        self.clients
            .values()
            .any(|c| !c.dropped_for_lag && c.role == ClientRole::Controller)
    }

    /// Extracts bytes in `[from_offset, total_written)` from the ring buffer,
    /// clamped to `base_offset`. Returns `(slice, lost_bytes)`.
    fn read_ring_from(&self, from_offset: u64) -> (Vec<u8>, u64) {
        let base = self.base_offset();
        let lost = base.saturating_sub(from_offset);
        let effective_from = from_offset.max(base).min(self.total_written);
        let start_idx = (effective_from - base) as usize;
        let bytes: Vec<u8> = self.ring.iter().skip(start_idx).copied().collect();
        (bytes, lost)
    }

    /// Splits query-stripped replay bytes into bounded chunks and reserves
    /// credit on `flow`.
    fn build_replay_chunks(raw: &[u8], flow: &mut ClientFlowWindow) -> Vec<Vec<u8>> {
        let stripped = cursor_query::without_queries(raw);
        let mut chunks = Vec::new();
        for chunk in stripped.chunks(OUTPUT_CHUNK_BYTES) {
            if chunk.is_empty() {
                continue;
            }
            match flow.try_reserve(chunk.len()) {
                FlowDecision::Deliver | FlowDecision::Resume => chunks.push(chunk.to_vec()),
                FlowDecision::Shed { .. } => break,
            }
        }
        chunks
    }

    /// Attaches (or re-attaches) a client to this session, computing
    /// query-stripped replay from `resume_offset` (or the full ring when `None`)
    /// and evaluating resize arbitration.
    #[allow(clippy::too_many_arguments)]
    pub fn attach(
        &mut self,
        conn_id: u64,
        client_instance_id: String,
        role: ClientRole,
        capabilities: CapabilityFlags,
        rows: u16,
        cols: u16,
        resume_offset: Option<u64>,
    ) -> AttachOutcome {
        let can_resize = Self::can_participate_in_resize(role, capabilities);
        let requested_viewport = (rows > 0 && cols > 0).then_some((rows, cols));

        let joined_seq = if let Some(existing) = self.clients.get(&conn_id) {
            existing.joined_seq
        } else {
            self.join_seq = self.join_seq.saturating_add(1);
            self.join_seq
        };

        let mut flow = ClientFlowWindow::with_window(self.client_window);
        let prev_detached = self.detached_cursors.remove(&client_instance_id);
        let (raw_replay, lost_bytes) = match resume_offset {
            Some(off) => self.read_ring_from(off),
            None => {
                let base = self.base_offset();
                let away_since = prev_detached.unwrap_or(0);
                let lost = base.saturating_sub(away_since);
                let (bytes, _) = self.read_ring_from(base);
                (bytes, lost)
            }
        };
        let replay_chunks = Self::build_replay_chunks(&raw_replay, &mut flow);
        let replay_is_whole = lost_bytes == 0 && self.total_written <= self.ring_capacity as u64;

        let stream = ClientStream {
            conn_id,
            client_instance_id,
            role,
            capabilities,
            cursor: self.total_written,
            flow,
            viewport: if can_resize || self.resize_policy == ResizePolicy::SmallestAttachedViewport
            {
                requested_viewport
            } else {
                None
            },
            joined_seq,
            last_input_seq: 0,
            dropped_for_lag: false,
        };
        self.clients.insert(conn_id, stream);

        if role == ClientRole::Controller && self.primary_controller.is_none() {
            self.primary_controller = Some(conn_id);
        }

        let target_resize = if let Some((r, c)) = requested_viewport {
            self.evaluate_attach_resize(conn_id, role, capabilities, r, c)
        } else {
            None
        };

        AttachOutcome {
            replay_chunks,
            lost_bytes,
            target_resize,
            replay_is_whole,
            ended: self.ended,
        }
    }

    /// Evaluates whether an `Attach` at `(rows, cols)` should resize the PTY
    /// under the active [`ResizePolicy`]. Unlike `Request::Resize`, an
    /// unauthorized attach never fails — it simply does not override PTY size.
    fn evaluate_attach_resize(
        &mut self,
        conn_id: u64,
        role: ClientRole,
        capabilities: CapabilityFlags,
        rows: u16,
        cols: u16,
    ) -> Option<(u16, u16)> {
        if !Self::can_participate_in_resize(role, capabilities) {
            // Observers without resize capability never override PTY geometry,
            // even under SmallestAttachedViewport.
            return None;
        }
        match self.resize_policy {
            ResizePolicy::PrimaryController => {
                if self.primary_controller == Some(conn_id) {
                    let next = (rows, cols);
                    self.current_size = Some(next);
                    Some(next)
                } else {
                    None
                }
            }
            ResizePolicy::LastActiveInput => {
                let owner = self.last_active_input.or(self.primary_controller);
                if owner == Some(conn_id) {
                    let next = (rows, cols);
                    self.current_size = Some(next);
                    Some(next)
                } else {
                    None
                }
            }
            ResizePolicy::SmallestAttachedViewport => self.recompute_smallest_viewport(),
        }
    }

    fn can_participate_in_resize(role: ClientRole, caps: CapabilityFlags) -> bool {
        caps.has_full_control()
            || (role == ClientRole::Controller && caps.can_fit_to_phone_resize())
    }

    /// Computes the minimum `(rows, cols)` across all attached clients with
    /// resize capability and a reported viewport, returning `Some` if it
    /// differs from `current_size`.
    fn recompute_smallest_viewport(&mut self) -> Option<(u16, u16)> {
        let mut min_rows: Option<u16> = None;
        let mut min_cols: Option<u16> = None;
        for client in self.clients.values() {
            if client.dropped_for_lag
                || !Self::can_participate_in_resize(client.role, client.capabilities)
            {
                continue;
            }
            if let Some((r, c)) = client.viewport {
                min_rows = Some(min_rows.map_or(r, |cur| cur.min(r)));
                min_cols = Some(min_cols.map_or(c, |cur| cur.min(c)));
            }
        }
        let target = min_rows.zip(min_cols)?;
        if self.current_size != Some(target) {
            self.current_size = Some(target);
            Some(target)
        } else {
            None
        }
    }

    /// Detaches only `conn_id` from this session, preserving all other peers.
    /// Returns `(was_attached, optional_new_target_size)`.
    pub fn detach(&mut self, conn_id: u64) -> (bool, Option<(u16, u16)>) {
        let Some(removed) = self.clients.remove(&conn_id) else {
            return (false, None);
        };
        if self.detached_cursors.len() < 256
            || self
                .detached_cursors
                .contains_key(&removed.client_instance_id)
        {
            self.detached_cursors
                .insert(removed.client_instance_id, removed.cursor);
        }
        if self.primary_controller == Some(conn_id) {
            self.promote_primary_controller();
        }
        if self.last_active_input == Some(conn_id) {
            self.last_active_input = self
                .clients
                .values()
                .filter(|c| !c.dropped_for_lag && c.last_input_seq > 0)
                .max_by_key(|c| c.last_input_seq)
                .map(|c| c.conn_id);
        }
        let target_resize = if self.resize_policy == ResizePolicy::SmallestAttachedViewport {
            self.recompute_smallest_viewport()
        } else {
            None
        };
        (true, target_resize)
    }

    fn promote_primary_controller(&mut self) {
        self.primary_controller = self
            .clients
            .values()
            .filter(|c| !c.dropped_for_lag && c.role == ClientRole::Controller)
            .min_by_key(|c| c.joined_seq)
            .map(|c| c.conn_id);
    }

    /// Updates a client's role/capabilities (e.g. after `Request::SetRole`).
    pub fn update_client_role(
        &mut self,
        conn_id: u64,
        role: ClientRole,
        capabilities: CapabilityFlags,
    ) {
        if let Some(client) = self.clients.get_mut(&conn_id) {
            client.role = role;
            client.capabilities = capabilities;
        }
        match role {
            ClientRole::Controller => {
                if self.primary_controller.is_none() && self.clients.contains_key(&conn_id) {
                    self.primary_controller = Some(conn_id);
                }
            }
            ClientRole::Observer => {
                if self.primary_controller == Some(conn_id) {
                    self.promote_primary_controller();
                }
            }
        }
    }

    /// Records human (non-automated) input from `conn_id` for `LastActiveInput`
    /// resize arbitration.
    pub fn record_human_input(&mut self, conn_id: u64) {
        self.input_seq = self.input_seq.saturating_add(1);
        let seq = self.input_seq;
        if let Some(client) = self.clients.get_mut(&conn_id) {
            client.last_input_seq = seq;
            self.last_active_input = Some(conn_id);
        }
    }

    /// Updates this session's resize arbitration policy. When switching to
    /// `SmallestAttachedViewport`, returns the resulting target size if changed.
    pub fn set_resize_policy(&mut self, policy: ResizePolicy) -> Option<(u16, u16)> {
        self.resize_policy = policy;
        if policy == ResizePolicy::SmallestAttachedViewport {
            self.recompute_smallest_viewport()
        } else {
            None
        }
    }

    /// Evaluates a `Request::Resize` from `conn_id` under the session's
    /// configured [`ResizePolicy`].
    ///
    /// Returns:
    /// - `Ok(Some((rows, cols)))` when the PTY should be resized to `(rows, cols)`.
    /// - `Ok(None)` when accepted (e.g. viewport recorded under
    ///   `SmallestAttachedViewport`) without changing the active PTY size.
    /// - `Err(reason)` when rejected by capability or policy arbitration.
    pub fn evaluate_resize(
        &mut self,
        conn_id: u64,
        role: ClientRole,
        capabilities: CapabilityFlags,
        rows: u16,
        cols: u16,
    ) -> Result<Option<(u16, u16)>, String> {
        if !Self::can_participate_in_resize(role, capabilities) {
            return Err(
                "observer connections may not resize PTY dimensions (herdr-core#69)".into(),
            );
        }
        if let Some(client) = self.clients.get_mut(&conn_id) {
            client.viewport = Some((rows, cols));
        }
        match self.resize_policy {
            ResizePolicy::PrimaryController => {
                // Allow if this connection is the session's primary controller,
                // or if no primary controller is attached yet (e.g. a controller
                // resizing a session before attaching).
                if self.primary_controller.is_none() || self.primary_controller == Some(conn_id) {
                    let next = (rows, cols);
                    self.current_size = Some(next);
                    Ok(Some(next))
                } else {
                    Err("resize rejected by primary_controller policy: another controller owns PTY geometry".into())
                }
            }
            ResizePolicy::LastActiveInput => {
                let owner = self.last_active_input.or(self.primary_controller);
                if owner.is_none() || owner == Some(conn_id) {
                    let next = (rows, cols);
                    self.current_size = Some(next);
                    Ok(Some(next))
                } else {
                    Err("resize rejected by last_active_input policy: another client holds active input focus".into())
                }
            }
            ResizePolicy::SmallestAttachedViewport => {
                if !self.clients.contains_key(&conn_id) {
                    // Unattached controller resizing directly: apply if no clients attached.
                    if self.clients.is_empty() {
                        let next = (rows, cols);
                        self.current_size = Some(next);
                        return Ok(Some(next));
                    }
                    return Err(
                        "resize rejected by smallest_attached_viewport policy: client is not attached"
                            .into(),
                    );
                }
                Ok(self.recompute_smallest_viewport())
            }
        }
    }

    /// Appends live PTY bytes to the bounded ring and computes independent
    /// per-client delivery actions without blocking.
    pub fn on_output(&mut self, data: &[u8]) -> OutputDispatch {
        self.total_written = self.total_written.saturating_add(data.len() as u64);
        let keep = &data[data.len().saturating_sub(self.ring_capacity)..];
        let overflow = (self.ring.len() + keep.len()).saturating_sub(self.ring_capacity);
        self.ring.drain(..overflow);
        self.ring.extend(keep);

        let total = self.total_written;
        let max_observer_lag = (self.ring_capacity as u64).min(OBSERVER_MAX_LAG_BYTES);
        let mut deliveries = Vec::with_capacity(self.clients.len());
        let mut delivered_to_controller = false;

        for client in self.clients.values_mut() {
            if client.dropped_for_lag {
                continue;
            }
            match client.flow.try_reserve(data.len()) {
                FlowDecision::Deliver | FlowDecision::Resume => {
                    client.cursor = total;
                    if client.role == ClientRole::Controller {
                        delivered_to_controller = true;
                    }
                    deliveries.push(BrokerDelivery::Output {
                        conn_id: client.conn_id,
                        bytes: data.to_vec(),
                    });
                }
                FlowDecision::Shed { began } => {
                    // Bound lagging observers so they cannot consume unbounded
                    // host memory or hold stale cursors indefinitely.
                    let lag = total.saturating_sub(client.cursor);
                    if client.role == ClientRole::Observer && lag > max_observer_lag {
                        client.dropped_for_lag = true;
                        deliveries.push(BrokerDelivery::ObserverDropped {
                            conn_id: client.conn_id,
                            message: OBSERVER_DROPPED_NOTICE.to_owned(),
                        });
                    } else if began {
                        deliveries.push(BrokerDelivery::Loss {
                            conn_id: client.conn_id,
                            message: SHED_NOTICE.to_owned(),
                        });
                    }
                }
            }
        }

        // Prune dropped observers so their state is freed immediately.
        self.clients.retain(|_, c| !c.dropped_for_lag);

        OutputDispatch {
            deliveries,
            delivered_to_controller,
        }
    }

    /// Marks the session as ended and returns all attached client connection IDs.
    pub fn on_end(&mut self) -> Vec<u64> {
        self.ended = true;
        self.clients
            .values()
            .filter(|c| !c.dropped_for_lag)
            .map(|c| c.conn_id)
            .collect()
    }

    /// Credits `bytes` on `conn_id`'s independent flow-control window.
    /// When the client transitions out of shedding, advances its cursor to the
    /// live write head so it resumes with half-window credit headroom without
    /// immediately re-entering shedding.
    pub fn acknowledge(
        &mut self,
        conn_id: u64,
        bytes: usize,
    ) -> Result<Vec<BrokerDelivery>, String> {
        let Some(client) = self.clients.get_mut(&conn_id) else {
            // Client already detached or not subscribed; treat as no-op so
            // in-flight acks arriving right after detach do not error.
            return Ok(Vec::new());
        };
        let resumed = client.flow.acknowledge(bytes)?;
        if resumed {
            client.cursor = self.total_written;
        }
        Ok(Vec::new())
    }

    /// Records a failed/shed outbox push for `conn_id`, returning an optional
    /// loss notice if shedding just began.
    pub fn note_send_failure(&mut self, conn_id: u64, bytes: usize) -> Option<BrokerDelivery> {
        let client = self.clients.get_mut(&conn_id)?;
        if client.flow.shed_send_failure(bytes) {
            Some(BrokerDelivery::Loss {
                conn_id,
                message: SHED_NOTICE.to_owned(),
            })
        } else {
            None
        }
    }

    /// Atomically transfers `old_conn_id`'s subscription (including primary
    /// controller ownership, input focus, and viewport) to `new_conn_id`,
    /// returning query-stripped replay for any bytes missed since
    /// `resume_offset.unwrap_or(old_cursor)`.
    pub fn transfer_lease(
        &mut self,
        old_conn_id: u64,
        new_conn_id: u64,
        new_role: ClientRole,
        new_caps: CapabilityFlags,
        resume_offset: Option<u64>,
    ) -> Option<LeaseTransferItem> {
        let mut stream = self.clients.remove(&old_conn_id)?;
        self.detached_cursors.remove(&stream.client_instance_id);
        let from_offset = resume_offset.unwrap_or(stream.cursor);
        let (raw_replay, lost_bytes) = self.read_ring_from(from_offset);

        stream.conn_id = new_conn_id;
        stream.role = new_role;
        stream.capabilities = new_caps;
        stream.flow.reset();
        stream.dropped_for_lag = false;
        let replay_chunks = Self::build_replay_chunks(&raw_replay, &mut stream.flow);
        stream.cursor = self.total_written;
        self.clients.insert(new_conn_id, stream);

        if self.primary_controller == Some(old_conn_id) {
            self.primary_controller = Some(new_conn_id);
        }
        if self.last_active_input == Some(old_conn_id) {
            self.last_active_input = Some(new_conn_id);
        }

        Some(LeaseTransferItem {
            session: self.session_id.clone(),
            replay_chunks,
            lost_bytes,
            ended: self.ended,
        })
    }
}

/// Thread-safe registry of per-session [`SessionBroker`] instances inside
/// `waylode-ptyd`. Uses per-session locks so flooding sessions never contend
/// with control operations or output delivery on other sessions.
#[derive(Default)]
pub struct BrokerRegistry {
    sessions: Mutex<HashMap<String, Arc<Mutex<SessionBroker>>>>,
}

impl BrokerRegistry {
    fn lock_map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Mutex<SessionBroker>>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get_or_create(&self, session_id: &str) -> Arc<Mutex<SessionBroker>> {
        let mut map = self.lock_map();
        if let Some(existing) = map.get(session_id) {
            return existing.clone();
        }
        let created = Arc::new(Mutex::new(SessionBroker::new(session_id)));
        map.insert(session_id.to_owned(), created.clone());
        created
    }

    fn get(&self, session_id: &str) -> Option<Arc<Mutex<SessionBroker>>> {
        self.lock_map().get(session_id).cloned()
    }

    fn snapshot_all(&self) -> Vec<(String, Arc<Mutex<SessionBroker>>)> {
        self.lock_map()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Ensures a [`SessionBroker`] exists for `session_id`.
    pub fn ensure_session(&self, session_id: &str) {
        let _ = self.get_or_create(session_id);
    }

    /// Removes the broker for an exited session.
    pub fn remove_session(&self, session_id: &str) {
        self.lock_map().remove(session_id);
    }

    /// Attaches `conn_id` to `session_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn attach(
        &self,
        session_id: &str,
        conn_id: u64,
        client_instance_id: String,
        role: ClientRole,
        capabilities: CapabilityFlags,
        rows: u16,
        cols: u16,
        resume_offset: Option<u64>,
    ) -> AttachOutcome {
        let entry = self.get_or_create(session_id);
        let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
        broker.attach(
            conn_id,
            client_instance_id,
            role,
            capabilities,
            rows,
            cols,
            resume_offset,
        )
    }

    /// Detaches only `conn_id` from `session_id`.
    pub fn detach(&self, session_id: &str, conn_id: u64) -> (bool, Option<(u16, u16)>) {
        let Some(entry) = self.get(session_id) else {
            return (false, None);
        };
        let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
        broker.detach(conn_id)
    }

    /// Detaches `conn_id` from every session it is currently attached to.
    /// Returns `(detached_count, vec_of_(session_id, new_target_resize))`.
    pub fn detach_conn(&self, conn_id: u64) -> (usize, Vec<(String, (u16, u16))>) {
        let mut count = 0usize;
        let mut resizes = Vec::new();
        for (sid, entry) in self.snapshot_all() {
            let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
            let (was, target) = broker.detach(conn_id);
            if was {
                count += 1;
            }
            if let Some(size) = target {
                resizes.push((sid, size));
            }
        }
        (count, resizes)
    }

    /// Updates `conn_id`'s role/capabilities across all sessions it is attached to.
    pub fn update_client_role(
        &self,
        conn_id: u64,
        role: ClientRole,
        capabilities: CapabilityFlags,
    ) {
        for (_, entry) in self.snapshot_all() {
            let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
            broker.update_client_role(conn_id, role, capabilities);
        }
    }

    /// Routes live PTY output for `session_id` to all attached clients.
    pub fn on_output(&self, session_id: &str, data: &[u8]) -> OutputDispatch {
        let entry = self.get_or_create(session_id);
        let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
        broker.on_output(data)
    }

    /// Marks `session_id` as ended and returns all attached connection IDs.
    pub fn on_end(&self, session_id: &str) -> Vec<u64> {
        let Some(entry) = self.get(session_id) else {
            return Vec::new();
        };
        let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
        broker.on_end()
    }

    /// Credits `bytes` on `conn_id`'s flow window for `session_id`.
    pub fn acknowledge(
        &self,
        session_id: &str,
        conn_id: u64,
        bytes: usize,
    ) -> Result<Vec<BrokerDelivery>, String> {
        let Some(entry) = self.get(session_id) else {
            return Ok(Vec::new());
        };
        let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
        broker.acknowledge(conn_id, bytes)
    }

    /// Notes a send/outbox shedding event on `conn_id` for `session_id`.
    pub fn note_send_failure(
        &self,
        session_id: &str,
        conn_id: u64,
        bytes: usize,
    ) -> Option<BrokerDelivery> {
        let entry = self.get(session_id)?;
        let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
        broker.note_send_failure(conn_id, bytes)
    }

    /// Records human input from `conn_id` on `session_id`.
    pub fn record_human_input(&self, session_id: &str, conn_id: u64) {
        if let Some(entry) = self.get(session_id) {
            let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
            broker.record_human_input(conn_id);
        }
    }

    /// Evaluates `Request::Resize` for `session_id`.
    pub fn evaluate_resize(
        &self,
        session_id: &str,
        conn_id: u64,
        role: ClientRole,
        capabilities: CapabilityFlags,
        rows: u16,
        cols: u16,
    ) -> Result<Option<(u16, u16)>, String> {
        let entry = self.get_or_create(session_id);
        let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
        broker.evaluate_resize(conn_id, role, capabilities, rows, cols)
    }

    /// Sets the resize arbitration policy for `session_id`.
    pub fn set_resize_policy(&self, session_id: &str, policy: ResizePolicy) -> Option<(u16, u16)> {
        let entry = self.get_or_create(session_id);
        let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
        broker.set_resize_policy(policy)
    }

    /// Atomically transfers all session subscriptions from `old_conn_id` to
    /// `new_conn_id` when a client reconnects with the same `client_instance_id`.
    pub fn transfer_lease(
        &self,
        old_conn_id: u64,
        new_conn_id: u64,
        new_role: ClientRole,
        new_caps: CapabilityFlags,
        resume_offset: Option<u64>,
    ) -> Vec<LeaseTransferItem> {
        let mut transferred = Vec::new();
        for (_, entry) in self.snapshot_all() {
            let mut broker = entry.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(item) =
                broker.transfer_lease(old_conn_id, new_conn_id, new_role, new_caps, resume_offset)
            {
                transferred.push(item);
            }
        }
        transferred
    }

    /// Whether `conn_id` is attached to `session_id`.
    pub fn is_attached(&self, session_id: &str, conn_id: u64) -> bool {
        self.get(session_id).is_some_and(|e| {
            e.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_attached(conn_id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_clients_receive_independent_query_stripped_replay_and_live_output() {
        let mut broker = SessionBroker::with_limits("term-1", 4096, 4096);
        // Output containing a cursor-position query (CSI 6 n) before anyone attaches.
        broker.on_output(b"hello \x1b[6nworld");
        assert_eq!(broker.total_written(), 15);

        // First controller attaches from beginning.
        let a1 = broker.attach(
            1,
            "win-1".into(),
            ClientRole::Controller,
            CapabilityFlags::CONTROLLER_ALL,
            24,
            80,
            None,
        );
        let replayed_1: Vec<u8> = a1.replay_chunks.into_iter().flatten().collect();
        assert!(!replayed_1.windows(4).any(|w| w == b"\x1b[6n"));
        assert_eq!(replayed_1, b"hello \x1b[0nworld");
        assert_eq!(a1.lost_bytes, 0);
        assert_eq!(a1.target_resize, Some((24, 80)));

        // Second controller attaches concurrently — NOT rejected, gets full replay,
        // does NOT override primary controller's geometry.
        let a2 = broker.attach(
            2,
            "win-2".into(),
            ClientRole::Controller,
            CapabilityFlags::CONTROLLER_ALL,
            40,
            120,
            None,
        );
        let replayed_2: Vec<u8> = a2.replay_chunks.into_iter().flatten().collect();
        assert!(!replayed_2.windows(4).any(|w| w == b"\x1b[6n"));
        assert_eq!(replayed_2, b"hello \x1b[0nworld");
        assert_eq!(a2.target_resize, None);

        // Observer attaches with resume_offset = 6 (only receives tail after offset 6).
        let a3 = broker.attach(
            3,
            "obs-1".into(),
            ClientRole::Observer,
            CapabilityFlags::READ_ONLY,
            20,
            60,
            Some(6),
        );
        let replayed_3: Vec<u8> = a3.replay_chunks.into_iter().flatten().collect();
        assert!(!replayed_3.windows(4).any(|w| w == b"\x1b[6n"));
        assert_eq!(replayed_3, b"\x1b[0nworld");
        assert_eq!(a3.target_resize, None);

        // Live output fans out to all three independently.
        let out = broker.on_output(b"!");
        assert!(out.delivered_to_controller);
        let ids: Vec<u64> = out
            .deliveries
            .iter()
            .filter_map(|d| match d {
                BrokerDelivery::Output { conn_id, bytes } if bytes == b"!" => Some(*conn_id),
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&1) && ids.contains(&2) && ids.contains(&3));
    }

    #[test]
    fn stalled_observer_sheds_and_drops_without_affecting_controller() {
        let mut broker = SessionBroker::with_limits("term-1", 64, 32);
        broker.attach(
            1,
            "desktop-1".into(),
            ClientRole::Controller,
            CapabilityFlags::CONTROLLER_ALL,
            24,
            80,
            None,
        );
        broker.attach(
            2,
            "observer-1".into(),
            ClientRole::Observer,
            CapabilityFlags::READ_ONLY,
            24,
            80,
            None,
        );

        let mut controller_bytes = Vec::new();
        let mut observer_saw_loss = false;
        let mut observer_dropped = false;

        for i in 0..8u8 {
            let chunk = vec![b'a' + i; 16];
            let dispatch = broker.on_output(&chunk);
            for item in dispatch.deliveries {
                match item {
                    BrokerDelivery::Output { conn_id: 1, bytes } => {
                        controller_bytes.extend_from_slice(&bytes);
                        broker.acknowledge(1, bytes.len()).unwrap();
                    }
                    BrokerDelivery::Loss { conn_id: 2, .. } => {
                        observer_saw_loss = true;
                    }
                    BrokerDelivery::ObserverDropped { conn_id: 2, .. } => {
                        observer_dropped = true;
                    }
                    BrokerDelivery::Loss { conn_id: 1, .. } => {
                        panic!("healthy controller must never shed");
                    }
                    _ => {}
                }
            }
        }

        assert_eq!(controller_bytes.len(), 8 * 16);
        assert!(observer_saw_loss, "stalled observer must shed");
        assert!(
            observer_dropped,
            "lagging observer past ring bound must be dropped"
        );
        assert!(broker.is_attached(1));
        assert!(!broker.is_attached(2));
    }

    #[test]
    fn lease_transfer_replaces_connection_and_replays_missed_bytes() {
        let mut broker = SessionBroker::with_limits("term-1", 4096, 4096);
        broker.attach(
            10,
            "win-A".into(),
            ClientRole::Controller,
            CapabilityFlags::CONTROLLER_ALL,
            24,
            80,
            None,
        );
        broker.attach(
            20,
            "win-B".into(),
            ClientRole::Controller,
            CapabilityFlags::CONTROLLER_ALL,
            30,
            100,
            None,
        );
        broker.on_output(b"first-");
        let offset_before_drop = broker.total_written();
        broker.on_output(b"missed-while-offline");

        // win-A reconnects on conn 11 presenting resume_offset = offset_before_drop.
        let item = broker
            .transfer_lease(
                10,
                11,
                ClientRole::Controller,
                CapabilityFlags::CONTROLLER_ALL,
                Some(offset_before_drop),
            )
            .expect("lease transfer must preserve win-A subscription");
        let replayed: Vec<u8> = item.replay_chunks.into_iter().flatten().collect();
        assert_eq!(replayed, b"missed-while-offline");
        assert_eq!(item.lost_bytes, 0);
        assert!(!broker.is_attached(10));
        assert!(broker.is_attached(11));
        assert!(broker.is_attached(20), "other clients must remain attached");
        // Primary controller ownership transferred atomically to conn 11.
        assert_eq!(
            broker.evaluate_resize(
                11,
                ClientRole::Controller,
                CapabilityFlags::CONTROLLER_ALL,
                25,
                85
            ),
            Ok(Some((25, 85)))
        );
    }

    #[test]
    fn resize_arbitration_enforces_all_three_policies() {
        let mut broker = SessionBroker::with_limits("term-1", 1024, 1024);
        broker.attach(
            1,
            "c1".into(),
            ClientRole::Controller,
            CapabilityFlags::CONTROLLER_ALL,
            40,
            120,
            None,
        );
        broker.attach(
            2,
            "c2".into(),
            ClientRole::Controller,
            CapabilityFlags::CONTROLLER_ALL,
            30,
            100,
            None,
        );
        broker.attach(
            3,
            "obs".into(),
            ClientRole::Observer,
            CapabilityFlags::READ_ONLY,
            10,
            40,
            None,
        );

        // 1. PrimaryController: only conn 1 may resize.
        assert_eq!(
            broker.evaluate_resize(
                1,
                ClientRole::Controller,
                CapabilityFlags::CONTROLLER_ALL,
                42,
                122
            ),
            Ok(Some((42, 122)))
        );
        assert!(broker
            .evaluate_resize(
                2,
                ClientRole::Controller,
                CapabilityFlags::CONTROLLER_ALL,
                30,
                100
            )
            .is_err());
        assert!(broker
            .evaluate_resize(3, ClientRole::Observer, CapabilityFlags::READ_ONLY, 10, 40)
            .is_err());

        // 2. LastActiveInput: conn 2 types human input -> conn 2 owns resize, conn 1 rejected.
        broker.set_resize_policy(ResizePolicy::LastActiveInput);
        broker.record_human_input(2);
        assert!(broker
            .evaluate_resize(
                1,
                ClientRole::Controller,
                CapabilityFlags::CONTROLLER_ALL,
                44,
                124
            )
            .is_err());
        assert_eq!(
            broker.evaluate_resize(
                2,
                ClientRole::Controller,
                CapabilityFlags::CONTROLLER_ALL,
                32,
                102
            ),
            Ok(Some((32, 102)))
        );

        // 3. SmallestAttachedViewport: tracks min(rows), min(cols) across resize-capable attached clients.
        let switched = broker.set_resize_policy(ResizePolicy::SmallestAttachedViewport);
        // c1 has (42, 122), c2 has (32, 102); current_size was already (32, 102).
        assert_eq!(switched, None);
        // c1 shrinks below c2 -> PTY shrinks to (28, 90).
        assert_eq!(
            broker.evaluate_resize(
                1,
                ClientRole::Controller,
                CapabilityFlags::CONTROLLER_ALL,
                28,
                90
            ),
            Ok(Some((28, 90)))
        );
        // c2 grows to (50, 140) -> minimum is still c1's (28, 90), so no PTY override!
        assert_eq!(
            broker.evaluate_resize(
                2,
                ClientRole::Controller,
                CapabilityFlags::CONTROLLER_ALL,
                50,
                140
            ),
            Ok(None)
        );
    }
}
