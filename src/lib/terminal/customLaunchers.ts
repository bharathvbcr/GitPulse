// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The custom launchers saved for the terminal in Settings, as the dock's and
 * the status bar pill's launch menus offer them.
 *
 * Settings publishes what it saved. A menu also reads the list again when it
 * opens, because another window's Settings may have changed it.
 */

import { writable } from "svelte/store";
import { diagnostics } from "../diagnostics/diagnostics";
import { isTauri } from "../platform";
import { listCustomLaunchers, type CustomLauncherProfile } from "../settings/platformOps";
import { formatErrorRaw } from "../ui/formatError";
import type { CustomLauncherRef } from "./tabs";

export function createTerminalLaunchers(
  read: () => Promise<CustomLauncherProfile[]> = listCustomLaunchers,
  canRead: () => boolean = isTauri,
) {
  const store = writable<readonly CustomLauncherRef[]>([]);
  /** Bumped by every read and publish, so an older read cannot undo a newer answer. */
  let latest = 0;

  function publish(profiles: readonly CustomLauncherProfile[]): void {
    latest += 1;
    store.set(profiles.filter((profile) => profile.mode === "terminal").map(({ id, label }) => ({ id, label })));
  }

  return {
    subscribe: store.subscribe,
    /** Shows a list Settings has just read or saved. */
    publish,
    /** Reads the saved list. A read that fails is logged and leaves the last list up. */
    async refresh(): Promise<void> {
      if (!canRead()) return;
      latest += 1;
      const mine = latest;
      try {
        const profiles = await read();
        if (mine === latest) publish(profiles);
      } catch (error) {
        diagnostics.warn("terminal", `Couldn't read the saved custom launchers: ${formatErrorRaw(error)}`);
      }
    },
  };
}

export const terminalLaunchers = createTerminalLaunchers();
