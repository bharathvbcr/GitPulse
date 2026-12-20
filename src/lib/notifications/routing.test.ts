// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  isWithinQuietHours,
  notificationRoutingStore,
  routeNotification,
  severityFromToastKind,
} from "./routing";

describe("isWithinQuietHours", () => {
  it("handles same-day and overnight quiet-hour ranges", () => {
    const late = new Date(2026, 0, 1, 23, 15);
    const morning = new Date(2026, 0, 1, 6, 30);
    const noon = new Date(2026, 0, 1, 12, 0);

    // 22:00 (1320) -> 07:00 (420)
    expect(isWithinQuietHours(1320, 420, late)).toBe(true);
    expect(isWithinQuietHours(1320, 420, morning)).toBe(true);
    expect(isWithinQuietHours(1320, 420, noon)).toBe(false);

    // 09:00 (540) -> 17:00 (1020)
    expect(isWithinQuietHours(540, 1020, noon)).toBe(true);
    expect(isWithinQuietHours(540, 1020, morning)).toBe(false);
    expect(isWithinQuietHours(null, null, noon)).toBe(false);
  });
});

describe("routeNotification", () => {
  const basePrefs = {
    focusDnd: false,
    allowBlockingInFocus: false,
    mutedRepos: [],
    mutedLanes: [],
  };

  it("respects quiet hours, Focus/DND, per-repo and per-lane mutes", () => {
    const night = new Date(2026, 0, 1, 23, 0);

    expect(
      routeNotification({
        severity: "error",
        repoPath: "/repo/a",
        quietStart: 1320,
        quietEnd: 420,
        now: night,
        prefs: basePrefs,
      }),
    ).toEqual({ deliver: false, reason: "quiet_hours" });

    expect(
      routeNotification({
        severity: "blocking",
        repoPath: "/repo/a",
        quietStart: 1320,
        quietEnd: 420,
        now: night,
        prefs: { ...basePrefs, allowBlockingInFocus: true },
      }),
    ).toEqual({ deliver: true, reason: "ok" });

    expect(
      routeNotification({
        severity: "error",
        repoPath: "/repo/a/",
        prefs: { ...basePrefs, mutedRepos: ["/repo/a"] },
      }),
    ).toEqual({ deliver: false, reason: "muted_repo" });

    expect(
      routeNotification({
        severity: "blocking",
        repoPath: "/repo/a",
        laneId: "thread-1",
        prefs: { ...basePrefs, mutedLanes: ["thread-1"] },
      }),
    ).toEqual({ deliver: false, reason: "muted_lane" });

    expect(
      routeNotification({
        severity: "complete",
        prefs: { ...basePrefs, focusDnd: true },
      }),
    ).toEqual({ deliver: false, reason: "focus_dnd" });
  });

  it("maps toast kinds to severity tiers and toggles Focus/DND", () => {
    expect(severityFromToastKind("warning")).toBe("blocking");
    expect(severityFromToastKind("error")).toBe("error");
    expect(severityFromToastKind("info")).toBe("complete");
    expect(severityFromToastKind("success")).toBe("complete");

    notificationRoutingStore.setFocusDnd(false);
    expect(notificationRoutingStore.toggleFocusDnd()).toBe(true);
    expect(notificationRoutingStore.toggleFocusDnd()).toBe(false);
  });
});
