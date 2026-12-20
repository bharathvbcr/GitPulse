// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { listen } from "@tauri-apps/api/event";
import { modStore } from "./modStore";
import { modsFailureMessage } from "./failure";

/*
 * The mods side of startup, loaded after the first paint (App.svelte) so the
 * mods store and what it brings stay out of the entry chunk. Each step that can
 * fail reports through `report` instead of leaving the person with mods that
 * quietly never update.
 */

type Report = (message: string) => void;

/** Reads the mods, follows Settings → Features, and re-reads when the app says they changed. */
export function startMods(track: (dispose: () => void) => void, report: Report): void {
  void modStore.refresh();
  track(modStore.followFeatures());
  listen("waylode:mods-changed", () => void modStore.refresh()).then(
    (unlisten) => track(unlisten),
    (error) => report(modsFailureMessage("watch for changes to your mods", error)),
  );
}

export async function enterSafeMode(report: Report): Promise<void> {
  try {
    await modStore.setSafeMode(true, "Enabled from the Help menu");
  } catch (error) {
    report(modsFailureMessage("enter Safe Mode", error));
  }
}
