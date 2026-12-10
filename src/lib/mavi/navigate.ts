/**
 * Every way into Mavi from elsewhere in the app goes through here, so a
 * toast, the palette, the dock and the Live pulse column all land the same
 * way: the repository surface, the Mavi view, and the thread (or the new
 * thread form, prefilled).
 */
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { maviStore } from "./store.svelte";
import type { ThreadRecord } from "./threads";

function normalizeRoot(path: string): string {
  return path.replace(/[\\/]+$/, "");
}

export function showMaviThread(key: string): Promise<void> {
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("mavi");
  return maviStore.open(key);
}

/**
 * Opens the thread a native banner was raised for, by the agent session id
 * the notifier knows it under (`mavi-…`). False when no thread here holds
 * that session any more.
 */
export async function showMaviSession(sessionId: string): Promise<boolean> {
  const record = maviStore.recordFor(sessionId);
  if (!record) return false;
  await showMaviThread(record.key);
  return true;
}

/** Opens the new-thread form, with `message` as the start of the first message. */
export function composeMaviThread(message = "", options: { newWorktree?: boolean } = {}): void {
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("mavi");
  maviStore.requestCompose(message, options);
}

/**
 * Resolves the active local Mavi thread matching `worktreeRoot`, preferring
 * the currently focused thread when it matches and otherwise choosing the most
 * recently active live thread for that worktree.
 */
export function findActiveThreadForWorktree(worktreeRoot: string | null | undefined): ThreadRecord | null {
  if (!worktreeRoot?.trim()) return null;
  const target = normalizeRoot(worktreeRoot.trim());
  const isActiveMatch = (record: ThreadRecord | undefined): record is ThreadRecord => {
    if (!record || record.target.kind !== "local" || !record.sessionId) return false;
    if (normalizeRoot(record.target.root) !== target) return false;
    const summary = maviStore.summaryOf(record);
    return !summary || summary.phase !== "ended";
  };

  const focused = maviStore.openKey ? maviStore.record(maviStore.openKey) : undefined;
  if (isActiveMatch(focused)) return focused;

  let best: ThreadRecord | null = null;
  for (const record of maviStore.records) {
    if (!isActiveMatch(record)) continue;
    if (!best || record.lastActivityAt > best.lastActivityAt) best = record;
  }
  return best;
}

export type MaviDispatchOutcome =
  | { readonly mode: "sent"; readonly threadKey: string }
  | { readonly mode: "prefilled"; readonly threadKey: string }
  | { readonly mode: "composed" };

/**
 * Sends `message` directly into the active local Mavi thread for `worktreeRoot`
 * when one exists (prefilling its composer draft if the agent is currently
 * working or waiting for approval). Falls back to `composeMaviThread` when no
 * active thread matches the worktree.
 */
export async function sendToMaviForWorktree(
  message: string,
  worktreeRoot?: string | null,
): Promise<MaviDispatchOutcome> {
  const active = findActiveThreadForWorktree(worktreeRoot);
  if (!active) {
    composeMaviThread(message);
    return { mode: "composed" };
  }
  await showMaviThread(active.key);
  const summary = maviStore.summaryOf(active);
  if (summary && (summary.phase === "working" || summary.phase === "approval")) {
    const existing = maviStore.drafts[active.key]?.trim();
    maviStore.setDraft(active.key, existing ? `${existing}\n\n${message}` : message);
    return { mode: "prefilled", threadKey: active.key };
  }
  await maviStore.send(active.key, message);
  return { mode: "sent", threadKey: active.key };
}
