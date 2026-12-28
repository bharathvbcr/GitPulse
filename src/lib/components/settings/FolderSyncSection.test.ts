// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { render } from "svelte/server";
import { writable } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { FolderSyncState } from "../../settings/folderSync";

const live = vi.hoisted(() => ({ folderSync: {} as Record<string, unknown> }));
vi.mock("../../settings/folderSyncLive", () => live);

import FolderSyncSection from "./FolderSyncSection.svelte";

const OFF: FolderSyncState = {
  folder: null, loaded: true, busy: false, conflicts: [], notUsed: [], problem: null, missing: false, lastSyncedAt: null,
};
const show = (state: Partial<FolderSyncState>, desktop = true) => {
  live.folderSync.subscribe = writable({ ...OFF, ...state }).subscribe;
  return render(FolderSyncSection, { props: { desktop } }).body.split(/<!--[^>]*-->/).join("").replace(/\s+/g, " ");
};

describe("the settings folder card", () => {
  beforeEach(() => { live.folderSync = {}; });

  it("is off until a folder is chosen, and says what is never in the file", () => {
    const body = show({});
    expect(body).toContain("Choose folder…");
    expect(body).not.toContain("Stop syncing");
    expect(body).toContain("Waylode never puts secrets, trusted repositories, approvals or protection modes in it.");
    expect(show({}, false)).toContain("Available in the desktop app.");
  });

  it("shows both sides of a conflict with a choice each, and does not call it in step", () => {
    const body = show({
      folder: "/shared", lastSyncedAt: 1,
      conflicts: [
        { key: "density", local: "compact", file: "spacious" },
        { key: "keybindings", local: { keys: {} }, file: { keys: { global: { j: "mavi.approve" } } }, onlyFile: true },
      ],
    });
    expect(body).toContain("2 settings differ between this computer and the folder. Neither was changed.");
    for (const text of ["Density", "compact", "spacious", "Keyboard shortcuts: changed on another computer", "global j", "mavi.approve", "Use all from the folder"]) {
      expect(body, text).toContain(text);
    }
    expect(body).not.toContain("In step");
  });

  it("says when nothing is syncing, and why", () => {
    const body = show({ folder: "/shared", problem: "The folder is not there now.", lastSyncedAt: 1 });
    expect(body).toContain("Not everything is syncing: The folder is not there now.");
    expect(body).not.toContain("In step");
    expect(show({ folder: "/shared", missing: true, lastSyncedAt: 1 })).toContain("Write it again");
    expect(show({ folder: "/shared", lastSyncedAt: 1 })).toContain("In step with the folder");
  });
});
