// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Mavi's typed model. Components read these shapes only; the agent's wire
 * format (Claude Code stream-json) stays inside `reduce.ts`.
 */

import type { ManviReviewTarget } from "../github/manviReview";

/** Where a thread's agent runs (`Target` in src-tauri/src/mavi/session.rs). */
export type MaviTarget =
  | { readonly kind: "local"; readonly root: string }
  | { readonly kind: "ssh"; readonly host: string; readonly dir: string; readonly runner_id?: string | null };

/** Backend agent runtime powering a Mavi thread (`MaviBackend` in session.rs). */
export type MaviBackend = "claude" | "codex" | "acp" | "manvi";

/** `MaviManviStatus` in mavi/manvi.rs: whether a Manvi thread can be started. */
export interface MaviManviStatus {
  /** Off in Settings: nothing was looked at. */
  readonly enabled: boolean;
  readonly ready: boolean;
  /** Why it is not ready. */
  readonly reason: string | null;
  /** Where its model runs and which it is. */
  readonly target: ManviReviewTarget | null;
}

/** The host's phase for a thread (`Phase` in session.rs). */
export type MaviPhase = "ready" | "idle" | "working" | "approval" | "disconnected" | "ended";

/** `MaviCapabilities` in session.rs: runtime capabilities advertised by a thread's backend. */
export interface MaviCapabilities {
  readonly attachments: boolean;
  readonly image_attachments: boolean;
  readonly live_mode: boolean;
  readonly live_model: boolean;
  readonly resume: boolean;
  readonly available_models?: readonly string[];
  readonly available_modes?: readonly string[];
}

/** `Summary` in session.rs: what the host keeps without a replay. */
export interface MaviSummary {
  readonly id: string;
  readonly backend: MaviBackend;
  readonly target: MaviTarget;
  readonly mode: string;
  readonly model: string | null;
  readonly effort: string | null;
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
  /** How the last turn ended: "ok", "failed" or "interrupted"; null before any. */
  readonly last_turn: string | null;
  /** The page's `ThreadRecord.key` this session runs for; null when it was started without one. */
  readonly thread_key: string | null;
  /** The thread that delegated this one, set by the host only. */
  readonly parent_key: string | null;
  /** The custom launcher profile an ACP thread runs. */
  readonly launcher_id: string | null;
  /** The last turn failed at a usage limit that resets then (Unix ms), and the thread can wait for it. */
  readonly limit_resets_at_ms?: number;
  /** The turn it will send itself after that. */
  readonly resume?: MaviResume;
  /** Runtime capabilities advertised by this thread's backend. */
  readonly capabilities?: MaviCapabilities;
  /** True when pre-execution command gating could not be attached (e.g., SSH or failed shim injection). */
  readonly commands_unchecked?: boolean;
}

/** `MaviResume` in usage_limit.rs. */
export interface MaviResume {
  readonly at_ms: number;
  /** Which try this will be, from 1. */
  readonly attempt: number;
  readonly max: number;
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

/** `MaviFileDiff` in mod.rs (`cmd_mavi_file_diff`). */
export interface MaviFileDiff {
  readonly patch: string;
  readonly truncated: boolean;
}

/** `MaviRemoteFileList` in ssh.rs (`cmd_mavi_list_remote_files`). */
export interface MaviRemoteFileList {
  readonly files: string[];
  readonly truncated: boolean;
}

/** `MaviRemoteFilePreview` in ssh.rs (`cmd_mavi_read_remote_file`). */
export interface MaviRemoteFilePreview {
  readonly path: string;
  /** Empty for a binary file. */
  readonly content: string;
  readonly truncated: boolean;
  readonly binary: boolean;
  /** How many bytes were read. */
  readonly bytes: number;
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

/** `MaviTranscriptState` in src-tauri/src/mavi/history.rs. */
export type MaviTranscriptState = "found" | "elsewhere" | "absent" | "unknown";

/** `MaviConversationCheck` in history.rs (`cmd_mavi_conversation_check`). */
export interface MaviConversationCheck {
  readonly state: MaviTranscriptState;
  readonly reason: string | null;
  /** The canonical worktree root it would resume in, when found there. */
  readonly root: string | null;
}

/** `MaviMessageHit` in mavi/message_search.rs: a match in what the person wrote or the agent answered. */
export interface MaviMessageHit {
  readonly key: string;
  readonly turn: number;
  /** `user` or `assistant`. */
  readonly role: string;
  /** When its turn was sent (Unix ms), when that is known. */
  readonly at: number | null;
  readonly before: string;
  readonly matched: string;
  readonly after: string;
}

/** `MaviUnreadThread` in mavi/message_search.rs. */
export interface MaviUnreadThread {
  readonly key: string;
  readonly reason: string;
}

/** `MaviMessageSearch` in mavi/message_search.rs (`cmd_mavi_search_messages`). */
export interface MaviMessageSearch {
  readonly hits: MaviMessageHit[];
  readonly searched: number;
  readonly unread: MaviUnreadThread[];
  readonly partial: boolean;
}

/** `MaviProjectCommand` in mavi/commands.rs: a command or skill kept in the repository or, when turned on, the home folder. */
export interface MaviProjectCommand {
  /** What is typed after the slash. */
  readonly name: string;
  readonly description: string;
  readonly skill: boolean;
  /** Where it is kept: the repository or the home folder. Absent reads as "repo". */
  readonly source?: "repo" | "user";
}

/** One installed plugin reported by Claude Code on `system/init`. */
export interface MaviPluginInfo {
  readonly name: string;
  readonly source: string | null;
  readonly version: string | null;
}

/** One workspace MCP server declared in `.mcp.json` or `mcp.json` (`mavi/mcp.rs`). */
export interface MaviMcpWorkspaceServer {
  readonly name: string;
  readonly configFile: string;
  readonly transport: string;
}

/** One imported MCP server saved from another tool (`mavi/mcp.rs`). */
export interface MaviImportedMcpServer {
  readonly name: string;
  readonly source: string;
  /** `stdio` or `http`. The command stays in the host: it may hold a secret. */
  readonly transport: string;
  readonly enabled: boolean;
}

/** Control actions supported by `cmd_mavi_mcp_action`. */
export type MaviMcpAction =
  | "reconnect"
  | "reload_plugins"
  | "enable_imported"
  | "disable_imported";

/** What the MCP panel shows beside the agent's own report (`cmd_mavi_mcp_context`). */
export interface MaviMcpContext {
  /** Whether reconnecting and reloading are turned on; the host checks again. */
  readonly actionsAllowed: boolean;
  readonly workspaceServers: MaviMcpWorkspaceServer[];
  readonly importedServers?: MaviImportedMcpServer[];
}

/** Outcome of `cmd_mavi_mcp_action`. */
export interface MaviMcpActionResult {
  readonly ok: boolean;
  readonly requiresRestart: boolean;
  readonly message: string;
}

/** `MaviHistoryStatus` in mavi/mod.rs: whether a stopped thread's transcript could be read. */
export type MaviHistoryStatus = "found" | "elsewhere" | "absent" | "unavailable";

/** `HistoryRequest` in mavi/mod.rs: `repoPath` for a local thread, `host` and `dir` for an SSH one. */
export interface MaviHistoryRequest {
  readonly conversationId: string;
  readonly repoPath?: string;
  readonly host?: string;
  readonly dir?: string;
  readonly runnerId?: string;
}

/** `MaviHistory` in mavi/mod.rs (`cmd_mavi_history`). */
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
  /** How many lines of each kind the hunk has beyond the ones in `lines`. */
  readonly dropped?: { readonly context: number; readonly removed: number; readonly added: number };
  /** The change also adds or removes the line break at the end of its text. */
  readonly endBreak?: "added" | "removed";
}

export type ToolStatus = "running" | "ok" | "error" | "denied" | "interrupted";

export type ApprovalState = "open" | "allowed" | "denied" | "void";

export type MaviApprovalDecision = "allow" | "allow_session" | "deny";

export type SessionRuleKind = "bash_prefix" | "path_prefix";

/** Host-derived candidate session rule preview attached to an open permission request. */
export interface SessionRulePreview {
  readonly tool: string;
  readonly kind: SessionRuleKind;
  readonly pattern: string;
  readonly label: string;
}

/** One active session-scoped allowlist rule on the host (`SessionRule` in allowlist.rs). */
export interface SessionRule extends SessionRulePreview {
  readonly id: string;
}

export type MaviAttachmentKind = "image" | "file" | "directory";

export interface MaviAttachmentInput {
  readonly path?: string | null;
  readonly name: string;
  readonly kind: MaviAttachmentKind;
  readonly mimeType?: string | null;
  readonly dataBase64?: string | null;
  readonly sizeBytes?: number | null;
}

export interface MaviAttachmentInfo {
  readonly path: string | null;
  readonly name: string;
  readonly kind: MaviAttachmentKind;
  readonly mimeType: string | null;
  readonly sizeBytes: number | null;
  readonly previewDataUrl?: string | null;
  readonly warning?: string | null;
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
}

/** One MCP server Claude Code reported on `system/init` or in a `mavi_mcp_update`. */
export interface MaviMcpServer {
  readonly name: string;
  /** The agent's own word: `connected`, `failed`, `needs-auth`, `pending`, `disabled`. */
  readonly status: string;
  /** Where its definition came from, when the agent said. */
  readonly source?: string;
  /** Why it failed, redacted by the host. */
  readonly error?: string;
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
    /** The host's number for this request; without one it can't be answered. */
    ask?: number;
    /** The call's own input had not arrived when the request did. */
    awaitsCall?: boolean;
    state: ApprovalState;
    reason: string | null;
    /** What the agent says beside the input, such as a path it was held back from. */
    beside?: Record<string, unknown>;
    /** Set when the host withheld the request's input (its size in bytes). */
    hiddenBytes?: number;
    /** What Waylode's own checks said (Codex and ACP threads); absent until they answer. */
    policy?: { outcome: "passed" | "noted" | "refused"; text: string };
    /** Host-derived candidate rule preview when eligible for session allowlisting. */
    rulePreview?: SessionRulePreview;
    /** How this approval was resolved when annotated by the host. */
    source?: "manual" | "allow_session" | "session_rule";
    /** Matched or recorded session rule id, if any. */
    ruleId?: string;
    /** Human-readable label of the matched or recorded session rule. */
    ruleLabel?: string;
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

/**
 * Results of threads this one delegated, sent to its agent by the host. Not
 * the person's words, so never shown as their message.
 */
export interface DelegationResultsItem {
  readonly kind: "delegation_results";
  readonly id: string;
  readonly turn: number;
  readonly text: string;
  readonly at: number | null;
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
  summary: TurnSummary | null;
  /** An earlier turn read from the transcript: no duration or cost is known. */
  readonly history: boolean;
}

export type TimelineItem =
  | UserItem
  | AssistantItem
  | ThinkingItem
  | ToolItem
  | NoticeItem
  | DelegationResultsItem
  | TurnEndItem;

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

/** One step of the plan the agent keeps (Claude Code's todo or task list, an ACP agent's plan). */
export interface PlanStep {
  readonly id: string;
  readonly text: string;
  /** What to call it while it is worked on; null when the agent gave no such wording. */
  readonly activeText: string | null;
  readonly status: "pending" | "in_progress" | "completed";
}

/** A usage limit the agent reported and has not got past yet. */
export interface UsageLimit {
  /** `rate_limit_info.rateLimitType`: `five_hour`, `seven_day`, …; null when not named. */
  readonly type: string | null;
  /** When it resets (Unix ms); null when the agent did not say. */
  readonly resetsAt: number | null;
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
  /** Names Claude Code listed at its last turn, without the slash; the skills can be in both. */
  slashCommands: string[];
  terminalSlashCommands: string[];
  skills: string[];
  plugins: MaviPluginInfo[];
  /** The MCP servers Claude Code listed at its last turn. */
  mcpServers: MaviMcpServer[];
  /** The agent's one-line account of what it is doing now. */
  activity: string | null;
  /** The agent is compacting its context: it writes nothing until that is done. */
  compacting: boolean;
  usageLimit: UsageLimit | null;
  /** When the host received the turn now running (Unix ms); null between turns or when unknown. */
  turnStartedAt: number | null;
  /** Cumulative cost the agent last reported. */
  costUsd: number;
  /** What Claude Code last listed as running in the background (`background_tasks_changed`). */
  backgroundTasks: BackgroundTask[];
  /** The agent's plan, in its order; replaced whole. Empty when it keeps none. */
  plan: PlanStep[];
  /** Active host-side session allowlist rules for this live thread. */
  sessionRules: SessionRule[];
  /** The host's receive time of the line being applied; null when unknown. Read while applying only. */
  lineAt: number | null;
  turnFiles: Record<number, TurnFiles>;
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

/** `MaviDiscoverSessionsRequest` in `src-tauri/src/mavi/transcript_index.rs`. */
export interface MaviDiscoverSessionsRequest {
  readonly repoPath: string;
  readonly backend?: MaviBackend;
  readonly limit?: number;
  /** Read new and changed transcripts first; left out, only the index is asked. */
  readonly refresh?: boolean;
}

/** `MaviSearchSessionsRequest` in `src-tauri/src/mavi/transcript_index.rs`. */
export interface MaviSearchSessionsRequest {
  readonly query: string;
  readonly repoPath: string;
  readonly backend?: MaviBackend;
  readonly limit?: number;
}

/** `MaviDiscoveredSession` in `src-tauri/src/mavi/transcript_index.rs`. */
export interface MaviDiscoveredSession {
  readonly resumeId: string;
  readonly backend: MaviBackend;
  readonly repoRoot: string | null;
  readonly title: string;
  readonly sourcePath: string;
  readonly updatedAtMs: number;
  readonly turnCount: number;
  readonly model: string | null;
}

/** `MaviDiscoveredSessions` in `src-tauri/src/mavi/transcript_index.rs`. */
export interface MaviDiscoveredSessions {
  readonly sessions: MaviDiscoveredSession[];
  /** Not every transcript was read: there may be more. */
  readonly partial: boolean;
}

/** `MaviSessionSearchHit` in `src-tauri/src/mavi/transcript_index.rs`. */
export interface MaviSessionSearchHit extends MaviDiscoveredSession {
  readonly snippet: string;
  readonly score: number;
}
