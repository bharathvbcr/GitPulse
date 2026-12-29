// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { identityKey, isCaseInsensitiveFs, type PathIdentityOptions } from "../repos/paths";
import { agentEvents, type TerminalAgentTouchedFilePayload } from "../terminal/agentEvents";
import { sessionByNativeId, terminalSessions } from "../terminal/sessionRegistry";

/**
 * The file tree's side of working with agents: which files one edited, and how
 * rows of the tree are handed to one.
 *
 * Edits come from one place, the touched-file event the panels already follow.
 * Its sources are an agent's own report after a tool call that changed a file:
 * the PostToolUse hook of a session Waylode hosts, and a Mavi thread. Nothing
 * is inferred from Git status or timing, so an edit nobody reported (an agent
 * outside Waylode, a shell command) has no marker, and a missing marker is
 * never evidence that no agent touched the file.
 */

export interface AgentFileEdit {
  /** Who reported it, as the tree names it: "Claude", "a Mavi thread". */
  agent: string;
  /** When the latest report arrived. */
  at: number;
}

export interface CheckoutEdits {
  /** By repository-relative path, the least recently edited first. */
  files: ReadonlyMap<string, AgentFileEdit>;
  /** Markers left out by `MAX_EDITED_FILES`, which the tree states. */
  dropped: number;
}

/** Most files marked per checkout; past it the oldest marker goes. */
export const MAX_EDITED_FILES = 2000;

const NO_EDITS: CheckoutEdits = { files: new Map(), dropped: 0 };

const pathOptions = (): PathIdentityOptions => ({ caseInsensitive: isCaseInsensitiveFs() });

function agentNamed(id: string): string {
  if (id.startsWith("mavi:")) return "a Manvi thread";
  const session = sessionByNativeId(get(terminalSessions), id);
  if (!session) return "an agent session";
  return session.title ? `${session.label} (${session.title})` : session.label;
}

export function createAgentFileActivity(
  subscribe: (onTouched: (payload: TerminalAgentTouchedFilePayload) => void) => () => void,
  nameOf: (id: string) => string = agentNamed,
  now: () => number = Date.now,
  limit = MAX_EDITED_FILES,
) {
  const store = writable<ReadonlyMap<string, CheckoutEdits>>(new Map());
  let started = false;

  function record(payload: TerminalAgentTouchedFilePayload) {
    // An artifact path is relative to the agent's own folder, not the checkout.
    if (payload.artifact) return;
    const key = identityKey(payload.repo_path, pathOptions());
    if (!key) return;
    store.update((all) => {
      const held = all.get(key);
      // The map is this store's own and edited in place, so a burst of edits
      // costs the same per event however many files are held; the wrapper is
      // new, which is what tells a reader something changed.
      const files = (held?.files as Map<string, AgentFileEdit> | undefined) ?? new Map<string, AgentFileEdit>();
      const path = payload.path.replaceAll("\\", "/");
      files.delete(path);
      files.set(path, { agent: nameOf(payload.id), at: now() });
      let dropped = held?.dropped ?? 0;
      if (files.size > limit) {
        files.delete(files.keys().next().value!);
        dropped += 1;
      }
      return new Map(all).set(key, { files, dropped });
    });
  }

  return {
    subscribe: store.subscribe as Readable<ReadonlyMap<string, CheckoutEdits>>["subscribe"],
    /** Starts following edits, once for the life of the window: closing the tree must not forget them. */
    start() {
      if (started) return;
      started = true;
      subscribe(record);
    },
  };
}

export const agentFileActivity = createAgentFileActivity((onTouchedFile) =>
  agentEvents.subscribePanelEvents({ onTouchedFile }),
);

/** The edits known for one checkout. One lookup for the whole tree, not one per row. */
export function editsIn(all: ReadonlyMap<string, CheckoutEdits>, checkout: string | null): CheckoutEdits {
  return (checkout && all.get(identityKey(checkout, pathOptions()))) || NO_EDITS;
}

/** The marker's hover text. A clock time, not an age: the row would need a timer to keep an age true. */
export function editTitle(edit: AgentFileEdit): string {
  const at = new Date(edit.at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return `Edited by ${edit.agent} at ${at}`;
}

/** A row the reader picked to hand over. */
export interface PickedRow {
  kind: "dir" | "file";
  path: string;
}

/**
 * Sends `@path` references to the agent the terminal would choose. A folder ends
 * in a slash so the agent reads it as one. Loaded on use: neither the sidebar's
 * nor the page's tree needs the send code to draw. Text too long to send whole
 * is refused there with the reason, never shortened.
 */
export async function sendRowsToAgent(rows: readonly PickedRow[], checkout: string): Promise<boolean> {
  if (rows.length === 0) return false;
  const [{ sendToAgentFromPage }, { formatSelectionRef }, { safeText }] = await Promise.all([
    import("../terminal/sendFromPage"),
    import("../terminal/selectionContent"),
    import("../terminal/agentPromptText"),
  ]);
  const text = rows
    .map((row) => formatSelectionRef(`${safeText(row.path)}${row.kind === "dir" ? "/" : ""}`, null, null))
    .join("");
  return sendToAgentFromPage(text, checkout);
}

/** Lines in a file as an editor numbers them: a final line break starts no new line. */
export function lineCount(text: string): number {
  if (text === "") return 0;
  return text.split("\n").length - (text.endsWith("\n") ? 1 : 0);
}

export interface TrayOutcome {
  added: number;
  already: number;
  /** One sentence per file that was not added. */
  refused: string[];
}

/**
 * Adds whole files to the context tray. A tray entry is a range of lines, so
 * each file is read for its last line; one with no lines to name (binary, empty,
 * unreadable) is refused with the reason.
 */
export async function addFilesToTray(
  paths: readonly string[],
  repoPath: string,
  checkout: string,
): Promise<TrayOutcome> {
  const { addToTray } = await import("../terminal/contextTray");
  const outcome: TrayOutcome = { added: 0, already: 0, refused: [] };
  for (const path of paths) {
    let endLine: number;
    try {
      endLine = lineCount(
        await invoke<string>("cmd_get_file_content", { repoPath: checkout, filePath: path, commitId: null }),
      );
    } catch (error) {
      outcome.refused.push(`${path}: ${error instanceof Error ? error.message : String(error)}`);
      continue;
    }
    if (endLine === 0) {
      outcome.refused.push(`${path}: the file is empty`);
      continue;
    }
    const added = addToTray(repoPath, { checkout, path, startLine: 1, endLine });
    if (!added.ok) outcome.refused.push(`${path}: ${added.reason}`);
    else if (added.added) outcome.added += 1;
    else outcome.already += 1;
  }
  return outcome;
}

const files = (n: number) => (n === 1 ? "1 file" : `${n} files`);

/** What the toast says, with every file that was not added counted and the first reasons given. */
export function describeTray(outcome: TrayOutcome): string {
  const parts: string[] = [];
  if (outcome.added > 0) parts.push(`Added ${files(outcome.added)} to the context tray.`);
  if (outcome.already > 0) parts.push(`${files(outcome.already)} already there.`);
  if (outcome.refused.length > 0) {
    const more = outcome.refused.length - 3;
    parts.push(
      `${files(outcome.refused.length)} not added. ${outcome.refused.slice(0, 3).join("; ")}${more > 0 ? `; and ${more} more` : ""}.`,
    );
  }
  return parts.join(" ");
}

/**
 * The rows a Shift click or Shift arrow picks: everything between the anchor and
 * the target. Without an anchor still on screen the target stands alone.
 */
export function rangeKeys(rows: readonly { key: string }[], anchorKey: string | null, target: number): Set<string> {
  const anchor = anchorKey === null ? -1 : rows.findIndex((row) => row.key === anchorKey);
  const from = anchor < 0 ? target : Math.min(anchor, target);
  const to = Math.max(anchor, target);
  return new Set(rows.slice(from, to + 1).map((row) => row.key));
}
