import { invoke } from "./invoke";

/** Normalized agent runtime kind tracked by the host-wide execution supervisor. */
export type AgentKind =
  | "mavi_claude"
  | "mavi_codex"
  | "mavi_acp"
  | "acp_direct"
  | "orchestrated_terminal"
  | "managed_run";

/** Interactive approval / lifecycle phase of a supervised session. */
export type ApprovalState = "active" | "waiting_approval" | "idle" | "paused" | "ended";

/** Unified local guardrail policy governing single agents and parent-child trees. */
export interface GuardrailPolicy {
  enabled: boolean;
  daily_cap_usd: number | null;
  session_cap_usd: number | null;
  tree_cap_usd: number | null;
  session_max_turns: number | null;
  tree_max_turns: number | null;
  repeated_tool_threshold: number;
  repeated_tool_window: number;
  burn_rate_usd_per_min: number | null;
  burn_rate_window_secs: number;
  stall_timeout_secs: number;
}

/** Exact guardrail rule that tripped a session or execution tree. */
export type TripCause =
  | { kind: "session_turn_cap"; turns: number; cap: number }
  | { kind: "tree_turn_cap"; root_session_id: string; tree_turns: number; cap: number }
  | { kind: "session_spend_cap"; cost_usd: number; cap_usd: number }
  | { kind: "tree_spend_cap"; root_session_id: string; tree_cost_usd: number; cap_usd: number }
  | { kind: "daily_spend_cap"; today_cost_usd: number; cap_usd: number }
  | {
      kind: "repeated_tool_loop";
      tool_name: string;
      tool_hash: string;
      occurrences: number;
      threshold: number;
    }
  | { kind: "burn_rate_spike"; usd_per_min: number; cap_usd_per_min: number }
  | { kind: "silent_stall"; idle_secs: number; timeout_secs: number };

/** Durable record of a guardrail trip event. */
export interface TripRecord {
  trip_id: string;
  session_id: string;
  root_session_id: string;
  agent_kind: AgentKind;
  cause: TripCause;
  reason: string;
  tripped_at_ms: number;
  paused: boolean;
  turns_at_trip: number;
  cost_usd_at_trip: number;
  tree_turns_at_trip: number;
  tree_cost_usd_at_trip: number;
  resolved: boolean;
  override_id?: string | null;
}

/** Scoped one-time or additive override approved by the user. */
export type OverrideScope =
  | { kind: "extra_turns"; additional_turns: number }
  | { kind: "extra_budget_usd"; additional_usd: number }
  | { kind: "reset_loop_detector" }
  | { kind: "extend_stall_timeout"; additional_secs: number }
  | {
      kind: "resume_once";
      additional_turns?: number | null;
      additional_usd?: number | null;
    };

/** Durable user approval granting a scoped guardrail override. */
export interface OverrideApproval {
  override_id: string;
  trip_id: string;
  session_id: string;
  root_session_id: string;
  scope: OverrideScope;
  reason: string;
  approved_by?: string | null;
  approved_at_ms: number;
  consumed: boolean;
}

/** Live telemetry snapshot for a single supervised session. */
export interface SupervisedSessionView {
  session_id: string;
  root_session_id: string;
  parent_session_id?: string | null;
  agent_kind: AgentKind;
  launcher: string;
  repo_path?: string | null;
  ledger_row_id?: string | null;
  approval_state: ApprovalState;
  turns: number;
  cost_usd: number;
  total_tool_calls: number;
  max_repeated_tool_count: number;
  last_tool_name?: string | null;
  burn_rate_usd_per_min: number;
  last_heartbeat_ms: number;
  registered_at_ms: number;
  paused: boolean;
  active_trip_id?: string | null;
  pause_reason?: string | null;
  extra_turns_granted: number;
  extra_usd_granted: number;
  extra_stall_secs_granted: number;
}

/** Aggregate tree-level spend, turns, and loop telemetry. */
export interface TreeTelemetryView {
  root_session_id: string;
  active_sessions: number;
  total_sessions: number;
  combined_turns: number;
  combined_cost_usd: number;
  effective_tree_turn_cap: number | null;
  effective_tree_usd_cap: number | null;
  paused: boolean;
  sessions: SupervisedSessionView[];
  trips: TripRecord[];
  overrides: OverrideApproval[];
}

/** High-level execution supervisor status snapshot. */
export interface SupervisorStatusView {
  policy: GuardrailPolicy;
  watchdog_running: boolean;
  registered_sessions: number;
  active_sessions: number;
  paused_sessions: number;
  today_cost_usd: number;
  dropped_telemetry_events: number;
  sessions: SupervisedSessionView[];
}

/** Tripped/paused session view combining live state and persisted ledger snapshots. */
export interface TrippedSessionView {
  session_id: string;
  root_session_id: string;
  agent_kind: AgentKind;
  launcher: string;
  repo_path?: string | null;
  ledger_row_id?: string | null;
  trip_id: string;
  cause: TripCause;
  reason: string;
  paused_at_ms: number;
  turns: number;
  cost_usd: number;
  tree_turns: number;
  tree_cost_usd: number;
  live: boolean;
  overrides: OverrideApproval[];
}

/** Request payload for granting a scoped guardrail override. */
export interface GrantOverrideRequest {
  session_id: string;
  trip_id?: string | null;
  scope: OverrideScope;
  reason: string;
  approved_by?: string | null;
}

/** Outcome of resuming a paused session. */
export interface ResumeSessionResult {
  session_id: string;
  root_session_id: string;
  resumed_live: boolean;
  restored_from_ledger: boolean;
  override_id?: string | null;
  ledger_row_id?: string | null;
  extra_turns_granted: number;
  extra_usd_granted: number;
}

/** Fetches the current host-wide execution supervisor status and active policy. */
export function getSupervisorStatus(): Promise<SupervisorStatusView> {
  return invoke<SupervisorStatusView>("cmd_supervisor_status");
}

/** Lists all tripped/paused sessions across live runtimes and persisted restarts. */
export function listTrippedSessions(): Promise<TrippedSessionView[]> {
  return invoke<TrippedSessionView[]>("cmd_supervisor_list_tripped");
}

/** Inspects aggregate tree-level spend, turns, loop telemetry, trips, and overrides. */
export function inspectSupervisorTree(sessionId: string): Promise<TreeTelemetryView> {
  return invoke<TreeTelemetryView>("cmd_supervisor_inspect_tree", { sessionId });
}

/** Updates and persists the unified guardrail policy in the local policy ledger. */
export function updateSupervisorPolicy(policy: GuardrailPolicy): Promise<GuardrailPolicy> {
  return invoke<GuardrailPolicy>("cmd_supervisor_update_policy", { policy });
}

/** Grants and persists a scoped user override approval for a tripped session or tree. */
export function grantSupervisorOverride(
  request: GrantOverrideRequest,
): Promise<OverrideApproval> {
  return invoke<OverrideApproval>("cmd_supervisor_grant_override", { request });
}

/** Resumes a paused session (or its paused execution tree) after an override is approved. */
export function resumeSupervisorSession(
  sessionId: string,
  overrideId?: string | null,
): Promise<ResumeSessionResult> {
  return invoke<ResumeSessionResult>("cmd_supervisor_resume_session", {
    sessionId,
    overrideId: overrideId ?? null,
  });
}
