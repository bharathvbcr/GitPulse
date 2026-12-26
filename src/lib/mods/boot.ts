// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { listen } from "@tauri-apps/api/event";
import { extensionStore, startExtensions } from "../vscode/extensionStore";
import { modStore } from "./modStore";
import { modsFailureMessage } from "./failure";

/*
 * The mods side of startup, loaded after the first paint (App.svelte) so the
 * mods store and what it brings stay out of the entry chunk. VS Code extensions
 * start here too: they are the other thing a person installs. Each step that can
 * fail reports through `report` instead of leaving the person with mods that
 * quietly never update.
 */

type Report = (message: string) => void;

/** Reads the mods and extensions, follows Settings → Features, and re-reads when the app says they changed. */
export function startMods(track: (dispose: () => void) => void, report: Report): void {
  void modStore.refresh();
  track(modStore.followFeatures());
  listen("waylode:mods-changed", () => void modStore.refresh()).then(
    (unlisten) => track(unlisten),
    (error) => report(modsFailureMessage("watch for changes to your mods", error)),
  );
  startExtensions(track, report);
  // Safe Mode belongs to the mods and turns extensions off too, but changing it
  // is not a change to an extension, so nothing else tells them.
  let safeMode: boolean | null = null;
  track(
    modStore.subscribe((mods) => {
      if (safeMode !== null && mods.safeMode !== safeMode) void extensionStore.refresh();
      safeMode = mods.safeMode;
    }),
  );
}

export async function enterSafeMode(report: Report): Promise<void> {
  try {
    await modStore.setSafeMode(true, "Enabled from the Help menu");
  } catch (error) {
    report(modsFailureMessage("enter Safe Mode", error));
  }
}
