/**
 * Every way into Mavi from elsewhere in the app goes through here, so a
 * toast, the palette, the dock and the Live pulse column all land the same
 * way: the repository surface, the Mavi view, and the thread (or the new
 * thread form, prefilled).
 */
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { maviStore, type MaviComposeOptions, type SendToMaviThreadResult } from "./store.svelte";

export function showMaviThread(key: string): Promise<void> {
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("mavi");
  return maviStore.open(key);
}

/** Records the originating Mavi thread when handing off to the Diff tab. */
export function setDiffMaviOrigin(threadKey: string, repoPath: string): void {
  maviStore.setDiffOrigin(threadKey, repoPath);
}

export function clearDiffMaviOrigin(): void {
  maviStore.clearDiffOrigin();
}

/**
 * Switches to `threadKey` and delivers `text` into that thread (or prefills its
 * composer if the agent has ended or sending fails). Returns `{ ok: false, mode: "missing" }`
 * without navigating if the thread no longer exists.
 */
export async function sendToMaviThread(
  threadKey: string,
  text: string,
): Promise<SendToMaviThreadResult> {
  if (!maviStore.record(threadKey)) {
    return { ok: false, mode: "missing" };
  }
  await showMaviThread(threadKey);
  return maviStore.sendToMaviThread(threadKey, text);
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
export function composeMaviThread(message = "", options: MaviComposeOptions = {}): void {
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("mavi");
  maviStore.requestCompose(message, options);
}
