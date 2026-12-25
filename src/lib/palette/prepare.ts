// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Has the palette ready before it is asked for: its code loaded, and the open
 * repository's file index built, once each repository settles on screen.
 *
 * Only a repository's arrival prepares it. Later changes are picked up when
 * the palette opens, which answers from the index it has while a new one is
 * listed; re-listing on every save would spend a Git process on a palette
 * nobody has open.
 */
import type { Readable } from "svelte/store";
import { diagnostics } from "../diagnostics/diagnostics";

/** Long enough that flicking through tabs prepares only the one stopped on. */
export const PREPARE_DELAY_MS = 1200;

export interface PrepareDeps {
  warm: (repoPath: string) => Promise<void>;
  loadPalette: () => Promise<unknown>;
  onScreen: () => boolean;
}

export function preparePalette(
  source: Readable<{ currentPath: string | null; hasHydrated: boolean; trustRequired: boolean }>,
  deps: PrepareDeps,
): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let waitingFor: string | null = null;
  let loaded = false;
  const stop = source.subscribe(({ currentPath, hasHydrated, trustRequired }) => {
    const path = hasHydrated && !trustRequired ? currentPath : null;
    if (path === waitingFor) return;
    waitingFor = path;
    clearTimeout(timer);
    if (!path) return;
    timer = setTimeout(() => {
      if (!deps.onScreen()) {
        waitingFor = null;
        return;
      }
      if (!loaded) {
        loaded = true;
        deps.loadPalette().catch((error: unknown) => {
          loaded = false;
          diagnostics.warn("palette:prepare", error);
        });
      }
      void deps.warm(path);
    }, PREPARE_DELAY_MS);
  });
  return () => {
    clearTimeout(timer);
    stop();
  };
}
