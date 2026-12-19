// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { memoryStorage } from "../repos/persist";
import { notificationRoutingStore, routeNotification } from "./routing";

const KEY = "waylode.notifications.routing.v1";

describe("notification routing preferences in storage", () => {
  let storage: ReturnType<typeof memoryStorage>;

  beforeEach(() => {
    storage = memoryStorage({});
    vi.stubGlobal("localStorage", storage);
  });

  afterEach(() => {
    notificationRoutingStore.clearMutes();
    notificationRoutingStore.setFocusDnd(false);
    notificationRoutingStore.setAllowBlockingInFocus(false);
    vi.unstubAllGlobals();
  });

  it("reads saved mutes, dropping blank and non-string entries and normalizing repository paths", () => {
    storage.setItem(
      KEY,
      JSON.stringify({
        focusDnd: true,
        allowBlockingInFocus: "yes",
        mutedRepos: ["/work/app/", "   ", 7, "/work/lib//"],
        mutedLanes: [" lane-1 ", "", null, "lane-2"],
      }),
    );
    notificationRoutingStore.reloadForTest();
    expect(get(notificationRoutingStore)).toEqual({
      focusDnd: true,
      allowBlockingInFocus: false,
      mutedRepos: ["/work/app", "/work/lib"],
      mutedLanes: ["lane-1", "lane-2"],
    });
  });

  it("falls back to defaults for an unreadable or non-object record", () => {
    for (const raw of ["not json", "[1,2]", "null"]) {
      storage.setItem(KEY, raw);
      notificationRoutingStore.reloadForTest();
      expect(get(notificationRoutingStore), raw).toEqual({
        focusDnd: false,
        allowBlockingInFocus: false,
        mutedRepos: [],
        mutedLanes: [],
      });
    }
  });

  it("toggles a repository mute on and off by its normalized path", () => {
    notificationRoutingStore.toggleMuteRepo("/work/app/");
    notificationRoutingStore.toggleMuteRepo("/work/lib");
    expect(get(notificationRoutingStore).mutedRepos).toEqual(["/work/app", "/work/lib"]);
    notificationRoutingStore.toggleMuteRepo("/work/app");
    expect(get(notificationRoutingStore).mutedRepos).toEqual(["/work/lib"]);
    expect(JSON.parse(storage.getItem(KEY) ?? "{}").mutedRepos).toEqual(["/work/lib"]);
  });

  it("toggles a lane mute on and off, persists it, and ignores a blank lane", () => {
    notificationRoutingStore.toggleMuteLane("  lane-9 ");
    expect(get(notificationRoutingStore).mutedLanes).toEqual(["lane-9"]);
    expect(JSON.parse(storage.getItem(KEY) ?? "{}").mutedLanes).toEqual(["lane-9"]);
    notificationRoutingStore.toggleMuteLane("   ");
    expect(get(notificationRoutingStore).mutedLanes).toEqual(["lane-9"]);
    notificationRoutingStore.toggleMuteLane("lane-9");
    expect(get(notificationRoutingStore).mutedLanes).toEqual([]);
    expect(JSON.parse(storage.getItem(KEY) ?? "{}").mutedLanes).toEqual([]);
  });
});

describe("profile repository mutes", () => {
  it("silence a repository named by the synced profile, spelled with or without a trailing slash", () => {
    const prefs = { focusDnd: false, allowBlockingInFocus: false, mutedRepos: [], mutedLanes: [] };
    expect(
      routeNotification({ severity: "error", repoPath: "/work/app", prefs, profileMutedRepos: ["/other", "/work/app/"] }),
    ).toEqual({ deliver: false, reason: "muted_repo" });
    expect(routeNotification({ severity: "error", repoPath: "/work/app", prefs, profileMutedRepos: ["/other"] })).toEqual({
      deliver: true,
      reason: "ok",
    });
  });
});
