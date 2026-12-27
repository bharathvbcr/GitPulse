// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { FilePreview } from "./types";

/** What one preview pane shows. */
export interface PreviewFeedState {
  /** Which file `preview` belongs to. */
  key: string | null;
  preview: FilePreview | null;
  error: string | null;
  /** A read is running; `preview`, if any, is the version before it. */
  loading: boolean;
}

export const EMPTY_FEED: PreviewFeedState = { key: null, preview: null, error: null, loading: false };

/**
 * Owns the reads behind one preview pane: the newest request wins, a late
 * answer is dropped, and a new version of the same file keeps the old preview
 * on screen until the new one lands instead of flashing an empty pane.
 */
export function createPreviewFeed(
  publish: (state: PreviewFeedState) => void,
  describe: (error: unknown) => string,
) {
  let state = EMPTY_FEED;
  let ticket = 0;
  const set = (next: PreviewFeedState) => {
    state = next;
    publish(next);
  };
  return {
    async load(key: string, read: () => Promise<FilePreview>): Promise<void> {
      const mine = ++ticket;
      set({ key, preview: state.key === key ? state.preview : null, error: null, loading: true });
      try {
        const preview = await read();
        if (mine === ticket) set({ key, preview, error: null, loading: false });
      } catch (error) {
        // The old version is not what is on disk any more: say so, do not show it.
        if (mine === ticket) set({ key, preview: null, error: describe(error), loading: false });
      }
    },
    cancel(): void {
      ticket += 1;
    },
  };
}
