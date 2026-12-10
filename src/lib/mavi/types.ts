/**
 * Mavi's typed model. Components read these shapes only; the agent's wire
 * format (Claude Code stream-json) stays inside `reduce.ts`.
 */

import type { MaviModeId } from "./client";

/** Where a thread's agent runs (`Target` in src-tauri/src/mavi/session.rs). */
export type MaviTarget =
  | { readonly kind: "local"; readonly root: string }
  | { readonly kind: "ssh"; readonly host: string; readonly dir: string };

/** Backend agent runtime powering a Mavi thread (`MaviBackend` in session.rs). */
export type MaviBackend = "claude" | "codex" | "acp";

/** Host-reported capability flags for a Mavi harness (`HarnessCapabilities` in mavi/harnesses.rs). */
export interface HarnessCapabilities {
  readonly supportsSsh: boolean;
  readonly supportsLiveModeSwitch: boolean;
  readonly supportsResume: boolean;
  readonly supportsTerminalHandoff: boolean;
  readonly supportsModelCatalog: boolean;
}

/** Registry entry describing one harness available to Mavi (`HarnessDescriptor` in mavi/harnesses.rs). */
export interface HarnessDescriptor {
  readonly id: string;
  readonly label: string;
  readonly backend: MaviBackend;
  readonly launcherId: string | null;
  readonly available: boolean;
  readonly availabilityNote: string | null;
  readonly terminalFallback?: boolean;
  readonly capabilities: HarnessCapabilities;
}

/** The host's phase for a thread (`Phase` in session.rs). */
export type MaviPhase =
  | "ready"
  | "idle"
  | "working"
  | "approval"
  | "rate_limited"
  | "reconnecting"
  | "ended";

/** Host-owned rate-limit cooldown metadata (`MaviRateLimit` in session.rs). */
export interface MaviRateLimit {
  readonly resume_at_ms: number | null;
  readonly reset_at_ms: number | null;
  readonly attempt: number;
  readonly max_attempts: number;
  readonly auto_resume: boolean;
  readonly message: string | null;
}

/** Host-aggregated context saturation and rate-limit snapshot (`MaviContextTelemetry` in session.rs). */
export interface MaviContextTelemetry {
  readonly used_tokens?: number | null;
  readonly context_window?: number | null;
  readonly autocompact_threshold?: number | null;
  readonly autocompact_enabled?: boolean | null;
  readonly last_turn_input_tokens?: number | null;
  readonly last_turn_output_tokens?: number | null;
  readonly rate_limit_status?: string | null;
  readonly rate_limit_utilization?: number | null;
  readonly rate_limit_resets_at?: number | null;
}

/** `Summary` in session.rs: what the host keeps without a replay. */
export interface MaviSummary {
  readonly id: string;
  readonly backend: MaviBackend;
  readonly launcher_id?: string;
  readonly command_gated?: boolean;
  readonly target: MaviTarget;
  readonly mode: string;
  readonly model: string | null;
  readonly effort?: string | null;
  readonly per_turn_effort_active?: boolean | null;
  readonly phase: MaviPhase;
  readonly conversation_id: string | null;
  readonly pending: number;
  readonly turns: number;
  readonly cost_usd: number;
  readonly touched: string[];
  readonly background_tasks: number;
  readonly started_at_ms: number;
  readonly last_activity_ms: number;
  readonly exit: string | null;
  /** Ended cleanly: exit code 0, or stopped on the person's request. */
  readonly exit_ok: boolean;
  /** How the last turn ended: "ok", "failed", "interrupted", or "rate_limited"; null before any. */
  readonly last_turn: string | null;
  /** Active rate-limit cooldown metadata when `phase === "rate_limited"`. */
  readonly rate_limit?: MaviRateLimit;
  /** True while a transient SSH transport drop is actively reconnecting. */
  readonly reconnecting: boolean;
  /** Host-aggregated context saturation and rate-limit telemetry. */
  readonly context_telemetry?: MaviContextTelemetry;
}

export interface MaviEntry {
  readonly seq: number;
  readonly line: string;
  /** When the host received the line (Unix ms); absent from an older host. */
  readonly at_ms?: number;
}

/** `MaviReplay` in src-tauri/src/mavi/mod.rs (`cmd_mavi_events`). */
export interface MaviReplay {
  readonly entries: MaviEntry[];
  readonly next_seq: number;
  readonly summary: MaviSummary;
}

/** Where a Mavi file diff came from (`MaviFileDiff::source` in mod.rs). */
export type MaviFileDiffSource = "turn_tree" | "live_tree" | "head" | "remote_head";

/** `MaviFileDiff` in mod.rs (`cmd_mavi_file_diff`). */
export interface MaviFileDiff {
  readonly patch: string;
  readonly truncated: boolean;
  readonly source?: MaviFileDiffSource;
}

/** `MaviProbeKind` in src-tauri/src/mavi/ssh.rs. */
export type MaviProbeKind =
  | "ok"
  | "auth_failed"
  | "host_key"
  | "unreachable"
  | "no_such_dir"
  | "agent_missing"
  | "not_a_repo"
  | "timeout"
  | "ssh_missing"
  | "failed";

/** `MaviProbe` in ssh.rs (`cmd_mavi_ssh_probe`). */
export interface MaviProbe {
  readonly kind: MaviProbeKind;
  readonly message: string;
  readonly root: string | null;
  readonly millis: number;
}

/** `MaviBackendCapabilities` in mod.rs (`cmd_mavi_backends`). */
export interface MaviBackendCapabilities {
  readonly backend: MaviBackend;
  readonly id: string;
  readonly label: string;
  readonly launcher_id?: string | null;
  readonly installed: boolean;
  readonly binary: string;
  readonly supports_local: boolean;
  readonly supports_ssh: boolean;
  readonly supports_resume: boolean;
  readonly supports_live_mode_switch: boolean;
  readonly supports_attachments: boolean;
  readonly local_modes: readonly string[];
  readonly ssh_modes: readonly string[];
}

/** `MaviTranscriptState` in src-tauri/src/mavi/history.rs. */
export type MaviTranscriptState = "found" | "elsewhere" | "absent" | "unknown";

/** `MaviConversationCheck` in history.rs (`cmd_mavi_conversation_check`). */
export interface MaviConversationCheck {
  readonly state: MaviTranscriptState;
  readonly reason: string | null;
  /** The canonical worktree root it would resume in, when found there. */
  readonly root: string | null;
}

/** `MaviHistoryStatus` in src-tauri/src/mavi/mod.rs (`cmd_mavi_history`). */
export type MaviHistoryStatus = "found" | "elsewhere" | "absent" | "unavailable";

/** `HistoryRequest` in src-tauri/src/mavi/mod.rs (`cmd_mavi_history`). */
export interface MaviHistoryRequest {
  readonly conversationId: string;
  readonly repoPath?: string;
  readonly host?: string;
  readonly dir?: string;
}

/** `MaviHistory` in src-tauri/src/mavi/mod.rs (`cmd_mavi_history`). */
export interface MaviHistory {
  readonly status: MaviHistoryStatus;
  readonly lines: string[];
  readonly turns: number;
  readonly truncated: boolean;
  readonly reason: string | null;
}

/** The `mavi-event` payload: a batch of one thread's lines. */
export interface MaviEventPayload {
  readonly id: string;
  readonly entries: MaviEntry[];
}

/** One hunk of an edit, as Claude Code reports it in `structuredPatch`. */
export interface MaviHunk {
  readonly oldStart: number;
  readonly oldLines: number;
  readonly newStart: number;
  readonly newLines: number;
  /** Each line starts with " ", "-" or "+". */
  readonly lines: readonly string[];
}

export type ToolStatus = "running" | "ok" | "error" | "denied" | "interrupted";

export type ApprovalState = "open" | "allowed" | "denied" | "void";

export type MaviAttachmentKind = "image" | "file" | "directory" | "element_context";

export interface MaviElementPickContext {
  readonly selector: string;
  readonly shortSelector?: string | null;
  readonly tag: string;
  readonly url?: string | null;
  readonly text?: string | null;
  readonly testId?: string | null;
  readonly role?: string | null;
  readonly accessibleName?: string | null;
  readonly width?: number | null;
  readonly height?: number | null;
  readonly inShadowDom?: boolean | null;
  readonly shadowHost?: string | null;
  readonly inIframe?: boolean | null;
  readonly frameUrl?: string | null;
  readonly ancestors?: readonly string[];
  readonly styles?: readonly string[];
}

export interface MaviElementContext {
  readonly url?: string | null;
  readonly note?: string | null;
  readonly picks: readonly MaviElementPickContext[];
}

export interface MaviAttachmentInput {
  readonly path?: string | null;
  readonly name: string;
  readonly kind: MaviAttachmentKind;
  readonly mimeType?: string | null;
  readonly dataBase64?: string | null;
  readonly sizeBytes?: number | null;
  readonly elementContext?: MaviElementContext | null;
}

export interface MaviAttachmentInfo {
  readonly path: string | null;
  readonly name: string;
  readonly kind: MaviAttachmentKind;
  readonly mimeType: string | null;
  readonly sizeBytes: number | null;
  readonly previewDataUrl?: string | null;
  readonly warning?: string | null;
  readonly elementContext?: MaviElementContext | null;
}

export interface MaviAttachmentDraft {
  readonly id: string;
  readonly path: string | null;
  readonly relativePath: string | null;
  readonly name: string;
  readonly kind: MaviAttachmentKind;
  readonly mimeType: string | null;
  readonly sizeBytes: number | null;
  readonly previewDataUrl?: string | null;
  readonly dataBase64?: string | null;
  readonly warning?: string | null;
  readonly elementContext?: MaviElementContext | null;
}

export interface UserItem {
  readonly kind: "user";
  readonly id: string;
  readonly turn: number;
  text: string;
  at: number | null;
  attachments?: readonly MaviAttachmentInfo[];
}

export interface AssistantItem {
  readonly kind: "assistant";
  readonly id: string;
  readonly turn: number;
  readonly messageId: string;
  text: string;
  /** Still receiving deltas. */
  streaming: boolean;
  /** The complete block has arrived (not just deltas). */
  final: boolean;
}

export interface ThinkingItem {
  readonly kind: "thinking";
  readonly id: string;
  readonly turn: number;
  readonly messageId: string;
  streaming: boolean;
  final: boolean;
  /** Visible reasoning text, when the model shares any (often empty). */
  text: string;
}

export interface ToolItem {
  readonly kind: "tool";
  /** The agent's `tool_use` id. */
  readonly id: string;
  readonly turn: number;
  name: string;
  input: Record<string, unknown>;
  /** Partial input JSON while it streams. */
  partialInput: string;
  status: ToolStatus;
  result: string;
  /** Exact hunks for an edit, from `tool_use_result.structuredPatch`. */
  patch: MaviHunk[] | null;
  /** Subagent tool calls name the tool call they belong to. */
  parentId: string | null;
  approval: {
    requestId: string;
    state: ApprovalState;
    reason: string | null;
    /** Set when the host withheld the request's input (its size in bytes). */
    hiddenBytes?: number;
    /** Optional policy rule identifier (e.g. `shell.rm_rf`). */
    ruleId?: string | null;
    /** Optional severity label (e.g. `low`, `medium`, `high`, `critical`). */
    severity?: string | null;
    /** When the approval was requested (Unix ms); omitted when unknown. */
    requestedAtMs?: number | null;
    /** Read-only mode-switch hints parsed from `permission_suggestions`. */
    suggestedModes?: readonly MaviModeId[];
  } | null;
  /** Running in the background after its call returned. */
  background: boolean;
  /** When the host received the call (Unix ms); null when unknown (an older host, a transcript turn). */
  startedAt: number | null;
}

/** One task Claude Code reports running in the background. */
export interface BackgroundTask {
  readonly id: string;
  readonly description: string;
  /** `task_type`: `local_bash`, `local_agent`, … */
  readonly type: string;
  /** When this thread first saw it listed (host time, Unix ms); null when unknown. */
  readonly since: number | null;
}

export interface NoticeItem {
  readonly kind: "notice";
  readonly id: string;
  readonly turn: number;
  readonly tone: "info" | "warn" | "error";
  readonly text: string;
}

export interface TurnSummary {
  /** `post_turn_summary.status_category`: completed, review_ready, blocked… */
  readonly category: string;
  readonly detail: string;
  readonly needsAction: string;
}

export interface TurnEndItem {
  readonly kind: "turn_end";
  readonly id: string;
  readonly turn: number;
  /** `result.subtype`: success, error_during_execution, error_max_turns… */
  readonly subtype: string;
  readonly ok: boolean;
  readonly interrupted: boolean;
  readonly durationMs: number | null;
  /** This turn's cost: the cumulative total minus the previous total. */
  readonly costUsd: number | null;
  /** Total input/context tokens reported for this turn, when known. */
  readonly inputTokens?: number | null;
  /** Output tokens reported for this turn, when known. */
  readonly outputTokens?: number | null;
  summary: TurnSummary | null;
  /** An earlier turn read from the transcript: no duration or cost is known. */
  readonly history: boolean;
}

export type TimelineItem = UserItem | AssistantItem | ThinkingItem | ToolItem | NoticeItem | TurnEndItem;

/** A path that moved in the worktree during a turn (`Moved` in worktree.rs). */
export interface MovedPath {
  readonly path: string;
  readonly code: string;
}

export interface TurnFiles {
  readonly available: boolean;
  readonly partial: boolean;
  readonly moved: readonly MovedPath[];
  readonly reason: string | null;
}

/** Structured rate-limit state observed in the timeline stream. */
export interface ThreadRateLimit {
  readonly status: string | null;
  readonly resetAtMs: number | null;
  readonly retryAfterMs: number | null;
  readonly message: string | null;
  readonly backend: string | null;
  readonly observedAtMs: number | null;
}

export interface TurnCheckpointRefs {
  startRef: string | null;
  endRef: string | null;
}

export type TurnWaitKind = "compacting" | "retrying" | "rate_limited" | "status";

/** Active wait or live status phase reported by `system/status` or `rate_limit_event`. */
export interface TurnWaitState {
  readonly kind: TurnWaitKind;
  readonly label: string;
  readonly detail: string | null;
  /** Host time the wait began (Unix ms), or null when unknown. */
  readonly since: number | null;
  /** Expected end / retry / reset time (Unix ms), or null when open-ended. */
  readonly until: number | null;
  readonly attempt: number | null;
  readonly maxAttempts: number | null;
  /** True for planned waits (compaction, retry backoff, rate limit reset) that should not trigger stall badges. */
  readonly expected: boolean;
}

export interface ThreadState {
  items: TimelineItem[];
  /** The newest turn number seen. */
  turn: number;
  conversationId: string | null;
  model: string | null;
  permissionMode: string | null;
  cwd: string | null;
  agentVersion: string | null;
  /** The agent's one-line account of what it is doing now. */
  activity: string | null;
  /** Structured rate-limit state from the stream; cleared on resume/cancel/exit. */
  rateLimit: ThreadRateLimit | null;
  /** Active wait phase (compaction, retry backoff, rate limit reset, or live status). */
  wait: TurnWaitState | null;
  /** When the active turn started (host Unix ms), or null when idle/unknown. */
  turnStartedAt: number | null;
  /** When the host last received a line for this thread (Unix ms), or null. */
  lastEventAt: number | null;
  /** Cumulative cost the agent last reported. */
  costUsd: number;
  /** Context saturation and rate-limit telemetry mirrored from stream events. */
  contextTelemetry?: MaviContextTelemetry | null;
  /** What Claude Code last listed as running in the background (`background_tasks_changed`). */
  backgroundTasks: BackgroundTask[];
  /** The host's receive time of the line being applied; null when unknown. Read while applying only. */
  lineAt: number | null;
  turnFiles: Record<number, TurnFiles>;
  /** Local turn checkpoints recorded at turn_start / turn_end boundaries. */
  turnCheckpoints?: Record<number, TurnCheckpointRefs>;
  stderr: string[];
  ended: string | null;
  lastSeq: number;
}

export type MaviSummaryEngine = "claude" | "ai";

export interface MaviWorkSummary {
  readonly text: string;
  readonly model: string;
  readonly engine: string;
  readonly elapsedMs: number;
  readonly truncated: boolean;
  readonly warnings: string[];
}

export interface SummarizeRequest {
  readonly sessionId?: string;
  readonly title?: string;
  readonly transcript?: string;
  readonly touched?: readonly string[];
  readonly repoPath?: string;
  readonly engine?: MaviSummaryEngine;
  readonly model?: string;
  readonly baseUrl?: string;
}

export interface ThreadWorkSummary {
  readonly text: string;
  readonly model: string;
  readonly engine: string;
  readonly createdAt: number;
  readonly truncated?: boolean;
  readonly warnings?: readonly string[];
}
