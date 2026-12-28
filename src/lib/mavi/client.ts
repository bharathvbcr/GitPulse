// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The page's side of `src-tauri/src/mavi/mod.rs`. Every Mavi command crosses
 * IPC here and nowhere else.
 */
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import type { EffortLevel } from "../terminal/agentDefaults";
import { readAnswerHandle } from "./answerHandle";
import type {
  MaviAttachmentInfo,
  MaviAttachmentInput,
  MaviBackend,
  MaviConversationCheck,
  MaviEntry,
  MaviEventPayload,
  MaviFileDiff,
  MaviHistory,
  MaviHistoryRequest,
  MaviHostKeyTrustResult,
  MaviMacSigninAccounts,
  MaviProbe,
  MaviProjectCommand,
  MaviRemoteFileList,
  MaviRemoteFileRead,
  MaviReplay,
  MaviSummary,
  MaviWorkSummary,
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
  "Waylode's command gate does not run on this host, so a remote thread offers Plan only, Ask first and Edit files.";

/** The modes a thread may choose from: all of them on this Mac, three over ssh. */
export function maviModesFor(remote: boolean): readonly (typeof MAVI_MODES)[number][] {
  return remote ? MAVI_MODES.filter((m) => MAVI_SSH_MODES.includes(m.id)) : MAVI_MODES;
}

export interface StartRequest {
  repoPath?: string;
  host?: string;
  dir?: string;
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
  /** Opt-in: deliver this Mac's saved Claude sign-in token to the remote SSH Claude agent over a 0600 named pipe. */
  useMacSignin?: boolean;
  /** Named Mac sign-in account to deliver, or null/omitted for the default saved token. */
  macSigninAccount?: string | null;
}

export type Probe = MaviProbe;

export const maviClient = {
  start: (request: StartRequest) => invoke<MaviSummary>("cmd_mavi_start", { request }),
  send: (id: string, text: string, attachments?: readonly MaviAttachmentInput[]) =>
    invoke<number>("cmd_mavi_send", attachments?.length ? { id, text, attachments } : { id, text }),
  pickFiles: (defaultDir?: string | null) =>
    invoke<MaviAttachmentInfo[]>("cmd_mavi_pick_files", { defaultDir: defaultDir ?? null }),
  inspectAttachments: (paths: readonly string[]) =>
    invoke<MaviAttachmentInfo[]>("cmd_mavi_inspect_attachments", { paths }),
  /** `handle` is an `answerHandle`, or a bare request id. */
  answer: (id: string, handle: string, decision: "allow" | "deny", message?: string) => {
    const { requestId, ask } = readAnswerHandle(handle);
    return invoke<void>("cmd_mavi_answer", { id, requestId, ask, decision, message: message ?? null });
  },
  setMode: (id: string, mode: MaviModeId, acknowledged = false) =>
    invoke<MaviSummary>("cmd_mavi_set_mode", { id, mode, acknowledged }),
  /** `null` is the agent's own default. */
  setModel: (id: string, model: string | null) => invoke<MaviSummary>("cmd_mavi_set_model", { id, model }),
  interrupt: (id: string) => invoke<void>("cmd_mavi_interrupt", { id }),
  stop: (id: string) => invoke<void>("cmd_mavi_stop", { id }),
  list: () => invoke<MaviSummary[]>("cmd_mavi_list"),
  events: (id: string, after: number) => invoke<MaviReplay>("cmd_mavi_events", { id, after }),
  history: (request: MaviHistoryRequest) => invoke<MaviHistory>("cmd_mavi_history", { request }),
  fileDiff: (id: string, path: string) => invoke<MaviFileDiff>("cmd_mavi_file_diff", { id, path }),
  sshHosts: () => invoke<string[]>("cmd_mavi_ssh_hosts"),
  sshProbe: (host: string, dir: string, backend?: MaviBackend, launcherId?: string | null) =>
    invoke<MaviProbe>("cmd_mavi_ssh_probe", {
      host,
      dir,
      ...(backend !== undefined ? { backend } : {}),
      ...(launcherId !== undefined && launcherId !== null ? { launcherId } : {}),
    }),
  trustSshHost: (host: string, expectedFingerprint?: string | null) =>
    invoke<MaviHostKeyTrustResult>("cmd_mavi_trust_ssh_host", {
      host,
      expectedFingerprint: expectedFingerprint ?? null,
    }),
  macSigninAccounts: () => invoke<MaviMacSigninAccounts>("cmd_mavi_mac_signin_accounts"),
  listRemoteFiles: (host: string, dir: string) =>
    invoke<MaviRemoteFileList>("cmd_mavi_list_remote_files", { host, dir }),
  readRemoteFile: (host: string, dir: string, path: string) =>
    invoke<MaviRemoteFileRead>("cmd_mavi_read_remote_file", { host, dir, path }),
  conversationCheck: (repoPath: string, conversationId: string) =>
    invoke<MaviConversationCheck>("cmd_mavi_conversation_check", { repoPath, conversationId }),
  listCommands: (repoPath: string) => invoke<MaviProjectCommand[]>("cmd_mavi_list_commands", { repoPath }),
  summarize: (request: SummarizeRequest) => invoke<MaviWorkSummary>("cmd_mavi_summarize", { request }),
};

export function onMaviEvents(handler: (id: string, entries: MaviEntry[]) => void): Promise<UnlistenFn> {
  return listen<MaviEventPayload>(MAVI_EVENT, (event) => handler(event.payload.id, event.payload.entries));
}

export function onMaviStatus(handler: (summary: MaviSummary) => void): Promise<UnlistenFn> {
  return listen<MaviSummary>(MAVI_STATUS_EVENT, (event) => handler(event.payload));
}
