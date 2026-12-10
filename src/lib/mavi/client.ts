/**
 * The page's side of `src-tauri/src/mavi/mod.rs`. Every Mavi command crosses
 * IPC here and nowhere else.
 */
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import type { FilePatch } from "../diff/patchBuilder";
import type { EffortLevel } from "../terminal/agentDefaults";
import type {
  HarnessDescriptor,
  MaviAttachmentInfo,
  MaviAttachmentInput,
  MaviBackend,
  MaviBackendCapabilities,
  MaviConversationCheck,
  MaviEntry,
  MaviEventPayload,
  MaviFileDiff,
  MaviHistory,
  MaviHistoryRequest,
  MaviProbe,
  MaviReplay,
  MaviSummary,
  MaviWorkSummary,
  SummarizeRequest,
} from "./types";

export const MAVI_EVENT = "mavi-event";
export const MAVI_STATUS_EVENT = "mavi-status";

/** Least authority first, as the shared policy table orders them. */
export const MAVI_MODES = [
  { id: "inspect", label: "Plan only", hint: "Reads and plans. Never edits or runs commands." },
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
  "Waylode's command gate does not run on this host, so a remote thread offers Plan only, Ask first and Edit files.";

/** Shown under an ungated local thread's mode list (Codex, ACP, or Claude without waylode-hook). */
export const MAVI_UNGATED_MODE_NOTE =
  "Waylode's command gate is not active for this thread, so it offers Plan only, Ask first and Edit files.";

/** Shown when the active isolation posture (Contained or Container) prohibits Bypass mode. */
export const MAVI_ISOLATION_BYPASS_NOTE =
  "Bypass is disabled while runtime isolation is Contained or Container.";

/** The modes a thread may choose from: all of them when command-gated locally, three when remote or ungated. */
export function maviModesFor(remote: boolean, ungated = false): readonly (typeof MAVI_MODES)[number][] {
  return remote || ungated ? MAVI_MODES.filter((m) => MAVI_SSH_MODES.includes(m.id)) : MAVI_MODES;
}

export interface StartRequest {
  repoPath?: string;
  host?: string;
  dir?: string;
  mode: MaviModeId;
  acknowledged?: boolean;
  model?: string;
  effort?: EffortLevel;
  resume?: string;
  /** The page's `ThreadRecord.key`: names the thread that owns terminal tabs its agent starts. */
  threadKey?: string;
  /** Registry harness id (`claude`, `codex`, `agy`, or `acp:<id>`). */
  harnessId?: string;
  /** Backend runtime (`claude` default, `codex`, or `acp`). */
  backend?: MaviBackend;
  /** Custom BYO ACP launcher profile id in `tools.json` when `backend === "acp"`. */
  launcherId?: string | null;
}

export type Probe = MaviProbe;

export const maviClient = {
  start: (request: StartRequest) => invoke<MaviSummary>("cmd_mavi_start", { request }),
  harnesses: () => invoke<HarnessDescriptor[]>("cmd_mavi_harnesses"),
  send: (id: string, text: string, attachments?: readonly MaviAttachmentInput[]) =>
    invoke<number>("cmd_mavi_send", attachments?.length ? { id, text, attachments } : { id, text }),
  pickFiles: (defaultDir?: string | null) =>
    invoke<MaviAttachmentInfo[]>("cmd_mavi_pick_files", { defaultDir: defaultDir ?? null }),
  inspectAttachments: (paths: readonly string[]) =>
    invoke<MaviAttachmentInfo[]>("cmd_mavi_inspect_attachments", { paths }),
  answer: (id: string, requestId: string, decision: "allow" | "deny", message?: string) =>
    invoke<void>("cmd_mavi_answer", { id, requestId, decision, message: message ?? null }),
  setMode: (id: string, mode: MaviModeId, acknowledged = false) =>
    invoke<MaviSummary>("cmd_mavi_set_mode", { id, mode, acknowledged }),
  setModel: (id: string, model: string | null) =>
    invoke<MaviSummary>("cmd_mavi_set_model", { id, model }),
  setEffort: (id: string, effort: EffortLevel) =>
    invoke<MaviSummary>("cmd_mavi_set_effort", { id, effort }),
  interrupt: (id: string) => invoke<void>("cmd_mavi_interrupt", { id }),
  steer: (id: string, text: string, attachments?: readonly MaviAttachmentInput[]) =>
    invoke<number>("cmd_mavi_steer", attachments?.length ? { id, text, attachments } : { id, text }),
  stop: (id: string) => invoke<void>("cmd_mavi_stop", { id }),
  resumeRateLimit: (id: string) => invoke<MaviSummary>("cmd_mavi_rate_limit_resume", { id }),
  cancelRateLimit: (id: string) => invoke<MaviSummary>("cmd_mavi_rate_limit_cancel", { id }),
  setAutoResume: (id: string, enabled: boolean) =>
    invoke<MaviSummary>("cmd_mavi_rate_limit_set_auto_resume", { id, enabled }),
  list: () => invoke<MaviSummary[]>("cmd_mavi_list"),
  events: (id: string, after: number) => invoke<MaviReplay>("cmd_mavi_events", { id, after }),
  history: (request: MaviHistoryRequest) => invoke<MaviHistory>("cmd_mavi_history", { request }),
  fileDiff: (id: string, path: string, turn?: number | null) =>
    invoke<MaviFileDiff>("cmd_mavi_file_diff", turn !== undefined && turn !== null ? { id, path, turn } : { id, path }),
  turnFileContent: (id: string, path: string, turn?: number | null) =>
    invoke<string | null>("cmd_mavi_turn_file_content", { id, path, turn: turn ?? null }),
  revertHunk: (id: string, filePatch: FilePatch) => invoke<void>("cmd_mavi_revert_hunk", { id, filePatch }),
  sshHosts: () => invoke<string[]>("cmd_mavi_ssh_hosts"),
  sshProbe: (host: string, dir: string, backend?: MaviBackend, launcherId?: string | null) =>
    invoke<MaviProbe>(
      "cmd_mavi_ssh_probe",
      backend !== undefined || launcherId !== undefined
        ? { host, dir, backend: backend ?? null, launcherId: launcherId ?? null }
        : { host, dir },
    ),
  backends: () => invoke<MaviBackendCapabilities[]>("cmd_mavi_backends"),
  conversationCheck: (repoPath: string, conversationId: string) =>
    invoke<MaviConversationCheck>("cmd_mavi_conversation_check", { repoPath, conversationId }),
  summarize: (request: SummarizeRequest) => invoke<MaviWorkSummary>("cmd_mavi_summarize", { request }),
  cachedEvents: (threadKey: string) => invoke<MaviEntry[]>("cmd_mavi_cached_events", { threadKey }),
  forgetCache: (threadKey: string) => invoke<void>("cmd_mavi_forget_cache", { threadKey }),
};

export function onMaviEvents(handler: (id: string, entries: MaviEntry[]) => void): Promise<UnlistenFn> {
  return listen<MaviEventPayload>(MAVI_EVENT, (event) => handler(event.payload.id, event.payload.entries));
}

export function onMaviStatus(handler: (summary: MaviSummary) => void): Promise<UnlistenFn> {
  return listen<MaviSummary>(MAVI_STATUS_EVENT, (event) => handler(event.payload));
}
