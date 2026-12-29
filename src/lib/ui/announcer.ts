// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Shared app-wide screen reader announcement service.
 *
 * Exposes polite and assertive channels rendered by `ScreenReaderAnnouncer.svelte`
 * inside persistent DOM live regions (mounted from first paint so assistive
 * technology observes every update). Consecutive identical announcements carry
 * an incrementing sequence number so repeated actions (such as staging two files
 * or retrying an operation) are still spoken.
 *
 * Guardrail: callers must announce discrete state transitions only (Git
 * mutations, conflict saves, agent turn/approval transitions) — never
 * high-frequency terminal output or streaming agent tokens.
 */
import { writable } from "svelte/store";

export type AnnouncementPoliteness = "polite" | "assertive";

export interface AnnouncementEntry {
  message: string;
  seq: number;
}

export interface AnnouncerState {
  polite: AnnouncementEntry;
  assertive: AnnouncementEntry;
}

const INITIAL_STATE: AnnouncerState = {
  polite: { message: "", seq: 0 },
  assertive: { message: "", seq: 0 },
};

let nextSeq = 1;

function createAnnouncerStore() {
  const { subscribe, update, set } = writable<AnnouncerState>(INITIAL_STATE);

  function announce(politeness: AnnouncementPoliteness, rawMessage: string): void {
    const message = rawMessage.trim();
    if (!message) return;
    const seq = nextSeq++;
    update((state) => ({
      ...state,
      [politeness]: { message, seq },
    }));
  }

  return {
    subscribe,
    polite: (message: string) => announce("polite", message),
    assertive: (message: string) => announce("assertive", message),
    clear: () => set(INITIAL_STATE),
  };
}

export const announcerStore = createAnnouncerStore();

/** Announces a non-interrupting status update (Git mutations, agent turn changes). */
export function announcePolite(message: string): void {
  announcerStore.polite(message);
}

/** Announces an urgent blocking or error condition that should interrupt speech. */
export function announceAssertive(message: string): void {
  announcerStore.assertive(message);
}

/** Clears both live regions (primarily for deterministic tests). */
export function clearAnnouncements(): void {
  announcerStore.clear();
}
