// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable, type Readable } from "svelte/store";

/** Whether the editor runs language checks. On unless the person turned them off. */
export const GUARDS_STORAGE_KEY = "waylode.editor.languageGuards";

type StorageLike = Pick<Storage, "getItem" | "setItem">;

function defaultStorage(): StorageLike | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

export interface GuardPref extends Readable<boolean> {
  set(on: boolean): void;
}

export function createGuardPref(storage: StorageLike | null = defaultStorage()): GuardPref {
  let saved: string | null = null;
  try {
    saved = storage?.getItem(GUARDS_STORAGE_KEY) ?? null;
  } catch {
    // Unreadable storage reads as the default.
  }
  const { subscribe, set } = writable(saved !== "off");
  return {
    subscribe,
    set(on) {
      set(on);
      try {
        storage?.setItem(GUARDS_STORAGE_KEY, on ? "on" : "off");
      } catch {
        // Quota or private mode: the choice holds until the window closes.
      }
    },
  };
}

export const guardPref = createGuardPref();
