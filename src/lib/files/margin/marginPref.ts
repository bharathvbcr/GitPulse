// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What stands beside the code, kept across restarts and shared by every open viewer. */

import { writable, type Readable } from "svelte/store";

export type MarginSide = "off" | "changes" | "blame-strip" | "blame-names";

export interface MarginPref {
  side: MarginSide;
  /** The whole-file overview on the opposite edge. */
  overview: boolean;
}

export const MARGIN_STORAGE_KEY = "waylode.editor.margin";
export const DEFAULT_MARGIN: MarginPref = { side: "changes", overview: true };

export const MARGIN_SIDES: readonly { id: MarginSide; label: string; short: string }[] = [
  { id: "off", label: "Nothing", short: "off" },
  { id: "changes", label: "Changes", short: "changes" },
  { id: "blame-strip", label: "Blame, colour strip", short: "blame" },
  { id: "blame-names", label: "Blame, author and age", short: "blame" },
];

type StorageLike = Pick<Storage, "getItem" | "setItem">;

function defaultStorage(): StorageLike | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** Anything unreadable falls back to the default, part by part. */
export function parseMarginPref(saved: string | null): MarginPref {
  let value: Partial<Record<keyof MarginPref, unknown>> | null = null;
  try {
    value = saved === null ? null : JSON.parse(saved);
  } catch {
    // Not ours, or cut short.
  }
  const side = MARGIN_SIDES.find((option) => option.id === value?.side)?.id ?? DEFAULT_MARGIN.side;
  return { side, overview: typeof value?.overview === "boolean" ? value.overview : DEFAULT_MARGIN.overview };
}

export interface MarginPrefStore extends Readable<MarginPref> {
  change(part: Partial<MarginPref>): void;
}

export function createMarginPref(storage: StorageLike | null = defaultStorage()): MarginPrefStore {
  let saved: string | null = null;
  try {
    saved = storage?.getItem(MARGIN_STORAGE_KEY) ?? null;
  } catch {
    // Unreadable storage reads as the default.
  }
  let current = parseMarginPref(saved);
  const { subscribe, set } = writable(current);
  return {
    subscribe,
    change(part) {
      current = { ...current, ...part };
      set(current);
      try {
        storage?.setItem(MARGIN_STORAGE_KEY, JSON.stringify(current));
      } catch {
        // Quota or private mode: the choice holds until the window closes.
      }
    },
  };
}

export const marginPref = createMarginPref();
