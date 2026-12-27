// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Every way into Mavi from elsewhere in the app goes through here, so a
 * toast, the palette, the dock and the Live pulse column all land the same
 * way: the repository surface, the Mavi view, and the thread (or the new
 * thread form, prefilled).
 */
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { maviStore, type ComposeOptions } from "./store.svelte";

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
export function composeMaviThread(message = "", options: ComposeOptions = {}): void {
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("mavi");
  maviStore.requestCompose(message, options);
}

/**
 * Opens an existing thread with `text` in its message box, for the person to
 * send. False, going nowhere, when that thread is gone.
 */
export function continueMaviThread(key: string, text: string, options: Pick<ComposeOptions, "onSent"> = {}): boolean {
  // First the text: a composer reads its draft once, when the page opens.
  if (!maviStore.placeInDraft(key, text, options.onSent)) return false;
  void showMaviThread(key);
  return true;
}
