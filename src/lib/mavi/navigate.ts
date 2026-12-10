/**
 * Every way into Mavi from elsewhere in the app goes through here, routing
 * into the unified master-detail Agents workspace and selecting the thread
 * (or opening the new-thread composer, prefilled).
 */
import { interfaceStore } from "../stores/interfaceStore";
import { requestAgentSelection } from "../agents/selection";
import { maviStore } from "./store.svelte";

export function showMaviThread(key: string): Promise<void> {
  interfaceStore.setGlobalSurface("agents");
  requestAgentSelection({ itemId: `mavi:${key}` });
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

/** Opens the new-thread form inside the unified Agents workspace, with `message` prefilled. */
export function composeMaviThread(message = "", options: { newWorktree?: boolean } = {}): void {
  interfaceStore.setGlobalSurface("agents");
  requestAgentSelection({ compose: true });
  maviStore.requestCompose(message, options);
}
