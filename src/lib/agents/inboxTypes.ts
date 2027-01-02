// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Wire types for the Agent Coordination Bus, Agent Inbox, Structured Handoffs,
 * and Claim Transfers IPC surfaces.
 *
 * Checked bidirectionally against Rust serde definitions by `scripts/check-coverage-types.mjs`:
 * - `src-tauri/src/engine/agent_bus.rs`: `AgentLaneClaim`, `AgentBusMessage`, `AgentInboxThread`,
 *   `PeerCapabilities`, `ReconciledPeer`, `AgentWorkHandoff`, `ClaimTransferResult`
 * - `src-tauri/src/commands/worktrees.rs`: `InboxSnapshot`, `InboxMessageReceipt`,
 *   `AgentPeersSnapshot`, `AgentHandoffReceipt`
 * - `src-tauri/src/workbench.rs`: `InboxDecomposeSubtask`, `InboxDecomposeReceipt`
 */

export type HandoffStatus =
  | "offered"
  | "accepted"
  | "declined"
  | "in_progress"
  | "blocked"
  | "completed"
  | "failed"
  | "cancelled";

export interface PeerCapabilities {
  supports_idle_wake: boolean;
  ungated: boolean;
  gating_label?: string;
  idle_wake_label?: string;
  max_continuations?: number;
}

export interface ReconciledPeer {
  peer_id: string;
  /** Unique nickname, self-claimed like `role` and `job_id`: shown as the name, never used as the key. */
  callsign?: string;
  provider: string;
  surface: string;
  provider_session_id?: string;
  terminal_session_id?: string;
  run_id?: string;
  worktree_path: string;
  branch?: string;
  role?: string;
  /** The job the peer says it is on; many peers may share one. */
  job_id?: string;
  /** Ids it was registered under before a rename, newest last; mail under one is still its own. */
  former_ids?: string[];
  turn_state: string;
  /** Why Claude Code ended the session (`clear`, `resume`, `logout`, ...); only when it exited. */
  end_reason?: string;
  auto_wake: boolean;
  pid?: number;
  proc_start_ns?: number;
  proc_identity?: string;
  transcript_path?: string;
  updated_at_ms: number;
  capabilities?: PeerCapabilities;
  skills?: string[];
  status_note?: string;
  model?: string;
  availability?: string;
  current_task_id?: string;
  current_task_summary?: string;
  workspace_paths?: string[];
  artifact_dir?: string;
  liveness: "live" | "resumable" | "exited" | "unknown" | string;
  liveness_reason?: string;
}

/** What a handoff limits its receiver's edits to while it is open (Rust `HandoffAuthority`). */
export interface HandoffAuthority {
  /** Repository-relative patterns; absent is no limit on paths. */
  paths?: string[];
  read_only: boolean;
  expires_at_ms: number;
  granted_by: string;
  /** The limited handoff its offerer worked under. */
  parent_handoff?: string;
}

export interface AgentWorkHandoff {
  handoff_id: string;
  title: string;
  summary: string;
  from_peer: string;
  to_peer: string;
  status: HandoffStatus;
  worktree_path?: string;
  branch?: string;
  base_commit?: string;
  head_commit?: string;
  files: string[];
  symbols: string[];
  acceptance: string[];
  verification_commands: string[];
  steps?: string[];
  notes?: string;
  work_ref?: string;
  work_oid?: string;
  task_id?: string;
  job_id?: string;
  result_summary?: string;
  closed_by?: "agent_result" | "person" | "agent_transition" | "ttl";
  verified?: boolean;
  commits_ahead?: number;
  transfer_claims: boolean;
  dirty_files_warning?: string[];
  created_at_ms: number;
  updated_at_ms: number;
  expires_at_ms?: number;
  authority?: HandoffAuthority;
  /** Who accepted it, and the session that peer was shown to hold. */
  accepted_by?: string;
  accepted_session?: string;
  /** The sessions that agent went on as, oldest first. */
  later_sessions?: string[];
  /** The process that session was recorded in, and when it started. */
  accepted_pid?: number;
  accepted_proc_start_ns?: number;
  /** The agent that ended or blocked it, and whether its process showed it to be that agent. */
  closed_by_peer?: string;
  closed_by_proven?: boolean;
  /** Claims went to the receiver and have not been given back. */
  claims_moved?: boolean;
  /** Which of `files` and `symbols` those are. */
  moved_files?: string[];
  moved_symbols?: string[];
  /** Computed on read: nobody accepted the offer in time and the next write closes it. */
  lapsed?: boolean;
  thread_key: string;
  seq: number;
}

export interface AgentLaneClaim {
  agent_id: string;
  branch: string;
  worktree_path: string | null;
  sparse_cone: string[];
  claimed_files: string[];
  claimed_symbols: string[];
  file_symbols?: Record<string, string[]>;
  updated_at_ms: number;
  expires_at_ms?: number;
  owner_pid?: number;
  owner_proc_start_ns?: number;
  owner_proc_identity?: string;
  session_id?: string;
  /** Claims another agent's transfer put here since the lane was last registered. */
  handed_over_files?: string[];
  handed_over_symbols?: string[];
}

export interface ClaimTransferResult {
  ok: boolean;
  from_peer: string;
  to_peer: string;
  transferred_files: string[];
  transferred_symbols: string[];
  from_worktree?: string;
  to_worktree?: string;
  dirty_files_warning: string[];
  file_claims_updated: number;
  from_lane_remaining?: AgentLaneClaim;
  to_lane: AgentLaneClaim;
}

/** Where a message that came in a packet is from. Everything but host_id is that host's claim. */
export interface RemoteOrigin {
  host_id: string;
  host_label?: string;
  peer_id: string;
  msg_id: string;
  kind: string;
  sent_at_ms: number;
  in_reply_to?: string;
}

/** `unverified_claim`: it came from another host, and nothing here computed or checked it. */
export type BriefTrust = "computed_in_this_clone" | "unverified_claim";

export interface BriefFile {
  path: string;
  /** The two letters `git status --porcelain` gives it. */
  status: string;
}

export interface BriefSymbol {
  name: string;
  file: string;
  distance: number;
}

/** What DevMap said the change reaches. `ok: false` is "not looked at", never "nothing". */
export interface BriefImpact {
  ok: boolean;
  error: string;
  /** False when the counts are a floor. */
  complete: boolean;
  symbols_total: number;
  files_total: number;
  unattributed: number;
  symbols: BriefSymbol[];
  tests: string[];
  tests_total: number;
  incomplete_because?: string;
}

export interface BriefFreshness {
  is_fresh: boolean | null;
  indexed_head: string | null;
  reason?: string;
}

export interface BriefCollision {
  path: string;
  branches: string[];
}

/** `ok: false` is a scan that did not reach every checkout. */
export interface BriefCollisions {
  ok: boolean;
  error: string;
  total: number;
  files: BriefCollision[];
}

/** What a message's sender had changed when it sent it (Rust `ChangeBrief`). */
export interface ChangeBrief {
  v: number;
  trust: BriefTrust;
  head_oid: string | null;
  branch: string | null;
  head_note?: string;
  /** Null when it could not be told. */
  base_on_remote: boolean | null;
  captured_at_ms: number;
  /** Set when the working tree could not be read, so `files` says nothing. */
  files_error?: string;
  files: BriefFile[];
  files_total: number;
  /** Names left out because they look like credentials. */
  withheld: number;
  truncated: boolean;
  impact: BriefImpact;
  freshness?: BriefFreshness;
  collisions: BriefCollisions;
}

export interface AgentBusMessage {
  seq: number;
  from_agent: string;
  /** What the sender called itself when it sent this. */
  from_callsign?: string;
  from_role?: string;
  job_id?: string;
  to_agent: string | null;
  kind: string;
  body: string;
  branch: string | null;
  created_at_ms: number;
  thread_key?: string;
  msg_id?: string;
  read_by?: string[];
  hop?: number;
  max_hops?: number;
  /** What the sender had changed, when it asked for that to be sent. */
  change_brief?: ChangeBrief;
  /** Set when the message came in a packet from another host. */
  remote?: RemoteOrigin;
  /** The seqs of the asks this row ended on its thread. A row of an earlier build says nothing. */
  closes?: number[];
  /** The same on every copy of a message sent on a thread to several agents at once. */
  send_id?: string;
  /** The `msg_id` of the message this one answers. */
  caused_by?: string;
}

export type BusMessage = AgentBusMessage;

export interface AgentInboxThread {
  thread_key: string;
  title: string;
  status: "open" | "answered" | "withdrawn" | "settled" | string;
  ask_type: "decide" | "do" | "answer" | "review" | string | null;
  latest_msg: AgentBusMessage;
  messages: AgentBusMessage[];
  from_agent: string;
  to_agent: string | null;
  updated_at_ms: number;
}

export interface InboxSnapshot {
  ok: boolean;
  repo_path: string;
  threads: AgentInboxThread[];
  lanes: AgentLaneClaim[];
  /** The default listing: exited, dormant and day-old resumable sessions are counted in `peers_hidden`. */
  peers?: ReconciledPeer[];
  peers_hidden?: HiddenPeerCounts;
  handoffs?: AgentWorkHandoff[];
  /** How many threads matched; `truncated` says the list holds fewer. */
  total: number;
  truncated?: boolean;
}

/** How many peers the default listing left out, by why (Rust `HiddenPeerCounts`). */
export interface HiddenPeerCounts {
  exited: number;
  dormant: number;
  stale_resumable: number;
}

export interface AgentPeersSnapshot {
  ok: boolean;
  repo_path: string;
  peers: ReconciledPeer[];
  peers_hidden?: HiddenPeerCounts;
  handoffs: AgentWorkHandoff[];
}

export interface AgentHandoffReceipt {
  ok: boolean;
  handoff?: AgentWorkHandoff;
  handoffs: AgentWorkHandoff[];
  message?: AgentBusMessage;
}

export interface InboxMessageReceipt {
  ok: boolean;
  thread_key: string | null;
  message: AgentBusMessage;
  /** What became of the message, in the words of `waylode_agent_send`: `bus_only` reached nobody. */
  delivery_outcome?: string;
  /** What the person should know about it, when there is something. */
  note?: string;
}

export interface InboxDecomposeSubtask {
  item_id: string;
  title: string;
  status: string;
}

export interface InboxDecomposeReceipt {
  ok: boolean;
  item_id: string;
  thread_key: string;
  subtasks: InboxDecomposeSubtask[];
  inbox_message: AgentBusMessage;
}

export interface StructuredAsk {
  ask_type: "decide" | "do" | "answer" | "review";
  title?: string;
  question?: string;
  prompt?: string;
  options?: string[];
  recommendation?: string;
  default_option?: number;
  steps?: string[];
  action?: string;
  notes?: string;
  branch?: string;
  target?: string;
  summary?: string;
  diff?: string;
  task_id?: string;
}
