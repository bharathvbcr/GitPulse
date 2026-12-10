/**
 * Every way into Mavi from elsewhere in the app goes through here, so a
 * toast, the palette, the dock and the Live pulse column all land the same
 * way: the unified Agents hub in Conversations mode, and the thread (or the
 * new thread form, prefilled).
 */
import { openAgentsConversations } from "../agents/mode";
import { maviStore } from "./store.svelte";

export function showMaviThread(key: string): Promise<void> {
  openAgentsConversations({ preserveScope: true });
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
  openAgentsConversations({ preserveScope: true });
  maviStore.requestCompose(message, options);
}
