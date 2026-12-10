/**
 * The page's side of `src-tauri/src/mavi/mod.rs`. Every Mavi command crosses
 * IPC here and nowhere else.
 */
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import { toMaviError } from "./errors";
import type {
  MaviAttachmentInfo,
  MaviAttachmentInput,
  MaviConversationCheck,
  MaviEntry,
  MaviEventPayload,
  MaviFileDiff,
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
  resume?: string;
  /** The page's `ThreadRecord.key`: names the thread that owns terminal tabs its agent starts. */
  threadKey?: string;
}

export type Probe = MaviProbe;

function guard<T>(command: string, run: () => Promise<T>): Promise<T> {
  try {
    return run().catch((err: unknown) => {
      throw toMaviError(err, command);
    });
  } catch (err) {
    return Promise.reject(toMaviError(err, command));
  }
}

export const maviClient = {
  start: (request: StartRequest) => guard("cmd_mavi_start", () => invoke<MaviSummary>("cmd_mavi_start", { request })),
  send: (id: string, text: string, attachments?: readonly MaviAttachmentInput[]) =>
    guard("cmd_mavi_send", () =>
      invoke<number>("cmd_mavi_send", attachments?.length ? { id, text, attachments } : { id, text }),
    ),
  pickFiles: (defaultDir?: string | null) =>
    guard("cmd_mavi_pick_files", () => invoke<MaviAttachmentInfo[]>("cmd_mavi_pick_files", { defaultDir: defaultDir ?? null })),
  inspectAttachments: (paths: readonly string[]) =>
    guard("cmd_mavi_inspect_attachments", () => invoke<MaviAttachmentInfo[]>("cmd_mavi_inspect_attachments", { paths })),
  answer: (id: string, requestId: string, decision: "allow" | "deny", message?: string) =>
    guard("cmd_mavi_answer", () => invoke<void>("cmd_mavi_answer", { id, requestId, decision, message: message ?? null })),
  setMode: (id: string, mode: MaviModeId, acknowledged = false) =>
    guard("cmd_mavi_set_mode", () => invoke<MaviSummary>("cmd_mavi_set_mode", { id, mode, acknowledged })),
  interrupt: (id: string) => guard("cmd_mavi_interrupt", () => invoke<void>("cmd_mavi_interrupt", { id })),
  stop: (id: string) => guard("cmd_mavi_stop", () => invoke<void>("cmd_mavi_stop", { id })),
  list: () => guard("cmd_mavi_list", () => invoke<MaviSummary[]>("cmd_mavi_list")),
  events: (id: string, after: number) => guard("cmd_mavi_events", () => invoke<MaviReplay>("cmd_mavi_events", { id, after })),
  fileDiff: (id: string, path: string) => guard("cmd_mavi_file_diff", () => invoke<MaviFileDiff>("cmd_mavi_file_diff", { id, path })),
  sshHosts: () => guard("cmd_mavi_ssh_hosts", () => invoke<string[]>("cmd_mavi_ssh_hosts")),
  sshProbe: (host: string, dir: string) => guard("cmd_mavi_ssh_probe", () => invoke<MaviProbe>("cmd_mavi_ssh_probe", { host, dir })),
  conversationCheck: (repoPath: string, conversationId: string) =>
    guard("cmd_mavi_conversation_check", () => invoke<MaviConversationCheck>("cmd_mavi_conversation_check", { repoPath, conversationId })),
  summarize: (request: SummarizeRequest) => guard("cmd_mavi_summarize", () => invoke<MaviWorkSummary>("cmd_mavi_summarize", { request })),
};

export function onMaviEvents(handler: (id: string, entries: MaviEntry[]) => void): Promise<UnlistenFn> {
  return guard("mavi-event", () =>
    listen<MaviEventPayload>(MAVI_EVENT, (event) => handler(event.payload.id, event.payload.entries)),
  );
}

export function onMaviStatus(handler: (summary: MaviSummary) => void): Promise<UnlistenFn> {
  return guard("mavi-status", () =>
    listen<MaviSummary>(MAVI_STATUS_EVENT, (event) => handler(event.payload)),
  );
}
