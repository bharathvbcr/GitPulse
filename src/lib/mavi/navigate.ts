/**
 * Every way into Mavi from elsewhere in the app goes through here, so a
 * toast, the palette, the dock and the Live pulse column all land the same
 * way: the repository surface, the Mavi view, and the thread (or the new
 * thread form, prefilled).
 */
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";

const loadMaviStore = () => import("./store.svelte").then((mod) => mod.maviStore);

export async function showMaviThread(key: string): Promise<void> {
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("mavi");
  const maviStore = await loadMaviStore();
  return maviStore.open(key);
}

/**
 * Opens the thread a native banner was raised for, by the agent session id
 * the notifier knows it under (`mavi-…`). False when no thread here holds
 * that session any more.
 */
export async function showMaviSession(sessionId: string): Promise<boolean> {
  const maviStore = await loadMaviStore();
  const record = maviStore.recordFor(sessionId);
  if (!record) return false;
  await showMaviThread(record.key);
  return true;
}

/** Opens the new-thread form, with `message` as the start of the first message. */
export function composeMaviThread(message = "", options: { newWorktree?: boolean } = {}): void {
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("mavi");
  void loadMaviStore().then((maviStore) => maviStore.requestCompose(message, options));
}
