// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable, type Readable } from "svelte/store";

/**
 * A file or folder the explorer renamed or moved. A pane that shows a file by
 * path (the dock's) has no other way to learn that the file is somewhere else.
 */
export interface PathMove {
  /** Counts moves, so the same rename made twice is two. */
  n: number;
  /** The checkout both paths are in. */
  checkout: string;
  from: string;
  to: string;
}

const moves = writable<PathMove | null>(null);
let count = 0;

export const pathMoved: Readable<PathMove | null> = { subscribe: moves.subscribe };

export function publishPathMove(checkout: string, from: string, to: string): void {
  if (!checkout || !from || !to || from === to) return;
  count += 1;
  moves.set({ n: count, checkout, from, to });
}
