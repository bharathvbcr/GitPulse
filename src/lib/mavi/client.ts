// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The page's side of `src-tauri/src/mavi/mod.rs`. Every Mavi command crosses
 * IPC here and nowhere else.
 */
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import type { ManviReviewTarget } from "../github/manviReview";
import type { EffortLevel } from "../terminal/agentDefaults";
import { readAnswerHandle } from "./answerHandle";
import type { MessageSearchRequest } from "./messageSearch";
import type { ProviderChoice } from "./providers";
import type {
  MaviApprovalDecision,
  MaviAttachmentInfo,
  MaviAttachmentInput,
  MaviBackend,
  MaviConversationCheck,
  MaviDiscoveredSessions,
  MaviDiscoverSessionsRequest,
  MaviEntry,
  MaviEventPayload,
  MaviFileDiff,
  MaviHistory,
  MaviHistoryRequest,
  MaviManviStatus,
  MaviMcpActionResult,
  MaviMcpContext,
  MaviMessageSearch,
  MaviProbe,
  MaviProjectCommand,
  MaviRemoteFileList,
  MaviRemoteFilePreview,
  MaviReplay,
  MaviSearchSessionsRequest,
  MaviSessionSearchHit,
  MaviSummary,
  MaviWorkSummary,
  SessionRule,
  SummarizeRequest,
} from "./types";

export const MAVI_EVENT = "mavi-event";
export const MAVI_STATUS_EVENT = "mavi-status";

/** Least authority first, as the shared policy table orders them. */
export const MAVI_MODES = [
  { id: "inspect", label: "Plan only", hint: "Reads and plans. Asks before commands your settings do not already allow." },
  { id: "ask", label: "Ask first", hint: "Asks before edits and commands your settings do not already allow." },
  { id: "edit", label: "Edit files", hint: "Edits files without asking. Still asks before other commands." },
  { id: "auto_review", label: "Auto", hint: "The agent's own classifier decides what needs asking." },
  { id: "preapproved", label: "Preapproved only", hint: "Runs only what your settings preapprove; refuses the rest." },
  { id: "bypass", label: "Bypass", hint: "Runs everything without asking. Needs acknowledgement." },
] as const;

export type MaviModeId = (typeof MAVI_MODES)[number]["id"];

/**
 * The only modes a thread running over ssh may use (`SSH_MODES` in
 * `src-tauri/src/mavi/mod.rs`, which refuses every other one at start and on a
 * live switch): Waylode's command gate does not run on that host (spec 004 T-06).
 */
export const MAVI_SSH_MODES: readonly MaviModeId[] = ["inspect", "ask", "edit"];

/** Shown under a remote thread's mode list, saying why it is shorter. */
export const MAVI_SSH_MODE_NOTE =
  "Waylode's command gate does not run on this host, so a remote thread offers Plan only, Ask first and Edit files. Codex asks before each edit there, also in Edit files.";

/** The modes a thread may choose from: all of them on this Mac, three over ssh. */
export function maviModesFor(remote: boolean): readonly (typeof MAVI_MODES)[number][] {
  return remote ? MAVI_MODES.filter((m) => MAVI_SSH_MODES.includes(m.id)) : MAVI_MODES;
}

/** What Codex does over ssh where that differs from the mode's own hint (`codex_policy_over_ssh`). */
const CODEX_SSH_HINTS: Partial<Record<MaviModeId, string>> = {
  inspect: "Reads and plans. Asks nothing and changes no files.",
  edit: "Asks before each edit and each command Codex does not already trust.",
};

/** What a mode means for this thread's agent, where it runs. */
export function maviModeHint(mode: (typeof MAVI_MODES)[number], backend: MaviBackend | "agy", onHost: boolean): string {
  return (onHost && backend === "codex" && CODEX_SSH_HINTS[mode.id]) || mode.hint;
}

export interface StartRequest {
  repoPath?: string;
  host?: string;
  dir?: string;
  /** Optional RunnerService runner id linked to this SSH target. */
  runnerId?: string;
  /** Optional Mac sign-in account label for `runner/mac_signin.rs` token delivery. */
  signinAccount?: string;
  mode: MaviModeId;
  acknowledged?: boolean;
  model?: string;
  /** Claude Code threads only; the agent's own default when absent. */
  effort?: EffortLevel;
  resume?: string;
  /** The page's `ThreadRecord.key`: names the thread that owns terminal tabs its agent starts. */
  threadKey?: string;
  /** The agent runtime; the host starts Claude Code when this is absent. */
  backend?: MaviBackend;
  /** The custom launcher (an ACP profile in Settings) an `acp` thread runs. */
  launcherId?: string;
  /** The model a `manvi` thread runs on, as the person agreed to it. */
  manviTarget?: ManviReviewTarget;
}

export type Probe = MaviProbe;

export const maviClient = {
  start: (request: StartRequest) => invoke<MaviSummary>("cmd_mavi_start", { request }),
  /** Starts nothing while the setting is off. */
  manviStatus: () => invoke<MaviManviStatus>("cmd_mavi_manvi_status"),
  send: (id: string, text: string, attachments?: readonly MaviAttachmentInput[]) =>
    invoke<number>("cmd_mavi_send", attachments?.length ? { id, text, attachments } : { id, text }),
  steer: (id: string, text: string, attachments?: readonly MaviAttachmentInput[]) =>
    invoke<number>("cmd_mavi_steer", attachments?.length ? { id, text, attachments } : { id, text }),
  pickFiles: (defaultDir?: string | null) =>
    invoke<MaviAttachmentInfo[]>("cmd_mavi_pick_files", { defaultDir: defaultDir ?? null }),
  inspectAttachments: (paths: readonly string[]) =>
    invoke<MaviAttachmentInfo[]>("cmd_mavi_inspect_attachments", { paths }),
  /** `handle` is an `answerHandle`, or a bare request id. */
  answer: (id: string, handle: string, decision: MaviApprovalDecision, message?: string) => {
    const { requestId, ask } = readAnswerHandle(handle);
    return invoke<void>("cmd_mavi_answer", { id, requestId, ask, decision, message: message ?? null });
  },
  revokeRule: (id: string, ruleId: string) =>
    invoke<SessionRule[]>("cmd_mavi_revoke_rule", { id, ruleId }),
  clearRules: (id: string) => invoke<SessionRule[]>("cmd_mavi_clear_rules", { id }),
  setMode: (id: string, mode: MaviModeId, acknowledged = false) =>
    invoke<MaviSummary>("cmd_mavi_set_mode", { id, mode, acknowledged }),
  /** `null` is the agent's own default. */
  setModel: (id: string, model: string | null) => invoke<MaviSummary>("cmd_mavi_set_model", { id, model }),
  /** `null` is the agent's own default. */
  setEffort: (id: string, effort: EffortLevel | null) => invoke<MaviSummary>("cmd_mavi_set_effort", { id, effort }),
  interrupt: (id: string) => invoke<void>("cmd_mavi_interrupt", { id }),
  /** Continues by itself once its usage limit has reset, this once. */
  scheduleResume: (id: string) => invoke<MaviSummary>("cmd_mavi_schedule_resume", { id }),
  cancelResume: (id: string) => invoke<MaviSummary>("cmd_mavi_cancel_resume", { id }),
  stop: (id: string) => invoke<void>("cmd_mavi_stop", { id }),
  reconnect: (id: string) => invoke<MaviSummary>("cmd_mavi_reconnect", { id }),
  list: () => invoke<MaviSummary[]>("cmd_mavi_list"),
  events: (id: string, after: number) => invoke<MaviReplay>("cmd_mavi_events", { id, after }),
  history: (request: MaviHistoryRequest) => invoke<MaviHistory>("cmd_mavi_history", { request }),
  /** Reads saved transcripts; a later search ends an earlier one. */
  searchMessages: (request: MessageSearchRequest) => invoke<MaviMessageSearch>("cmd_mavi_search_messages", { request }),
  fileDiff: (id: string, path: string) => invoke<MaviFileDiff>("cmd_mavi_file_diff", { id, path }),
  sshHosts: () => invoke<string[]>("cmd_mavi_ssh_hosts"),
  /** `agent` is the one to look for there; Claude Code when absent. */
  sshProbe: (host: string, dir: string, runnerId?: string | null, agent?: ProviderChoice | null) =>
    invoke<MaviProbe>("cmd_mavi_ssh_probe", {
      host,
      dir,
      ...(runnerId ? { runnerId } : {}),
      ...(agent ? { backend: agent.backend } : {}),
      ...(agent?.launcherId ? { launcherId: agent.launcherId } : {}),
    }),
  listRemoteFiles: (host: string, dir: string, runnerId?: string | null) =>
    invoke<MaviRemoteFileList>("cmd_mavi_list_remote_files", {
      host,
      dir,
      runnerId: runnerId ?? null,
    }),
  /** One file below the folder of the ssh thread whose session is `id`. */
  readRemoteFile: (id: string, path: string) =>
    invoke<MaviRemoteFilePreview>("cmd_mavi_read_remote_file", { id, path }),
  conversationCheck: (repoPath: string, conversationId: string) =>
    invoke<MaviConversationCheck>("cmd_mavi_conversation_check", { repoPath, conversationId }),
  listCommands: (repoPath: string) => invoke<MaviProjectCommand[]>("cmd_mavi_list_commands", { repoPath }),
  mcpAction: (id: string, action: "reconnect" | "reload_plugins", serverName?: string | null) =>
    invoke<MaviMcpActionResult>("cmd_mavi_mcp_action", {
      id,
      action,
      serverName: serverName ?? null,
    }),
  mcpContext: (repoPath: string | null) => invoke<MaviMcpContext>("cmd_mavi_mcp_context", { repoPath }),
  summarize: (request: SummarizeRequest) => invoke<MaviWorkSummary>("cmd_mavi_summarize", { request }),
  discoverSessions: (request: MaviDiscoverSessionsRequest) =>
    invoke<MaviDiscoveredSessions>("cmd_mavi_discover_sessions", { request }),
  searchSessions: (request: MaviSearchSessionsRequest) =>
    invoke<MaviSessionSearchHit[]>("cmd_mavi_search_sessions", { request }),
  deleteSessionIndex: () => invoke<boolean>("cmd_mavi_delete_session_index"),
};

export function onMaviEvents(handler: (id: string, entries: MaviEntry[]) => void): Promise<UnlistenFn> {
  return listen<MaviEventPayload>(MAVI_EVENT, (event) => handler(event.payload.id, event.payload.entries));
}

export function onMaviStatus(handler: (summary: MaviSummary) => void): Promise<UnlistenFn> {
  return listen<MaviSummary>(MAVI_STATUS_EVENT, (event) => handler(event.payload));
}
