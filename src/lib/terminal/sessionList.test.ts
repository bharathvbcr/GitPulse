// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { DETACHED_STATUS, ENDING_STATUS } from "./detachedSessions";
import { sessionCountLabel, sessionListCommand, sessionListNotice, sessionStatusLabel } from "./sessionList";

describe("sessionCountLabel", () => {
  it("names the open sessions and the limit", () => {
    expect(sessionCountLabel(22, 50)).toBe("22 open / 50 limit");
    expect(sessionCountLabel(Number.NaN, -3)).toBe("0 open / 0 limit");
  });
});

describe("sessionStatusLabel", () => {
  it("keeps a detached or ending session's own sentence", () => {
    expect(sessionStatusLabel("running")).toBe("Running");
    expect(sessionStatusLabel(DETACHED_STATUS)).toBe(DETACHED_STATUS);
    expect(sessionStatusLabel(ENDING_STATUS)).toBe(ENDING_STATUS);
    expect(sessionStatusLabel("idle")).toBe("Idle");
    expect(sessionStatusLabel("   ")).toBe("Unknown");
  });
});

describe("session list words and keys", () => {
  it.each([
    [0, 0, 0, "No terminal sessions are open."],
    [2, 0, 1, "No sessions match."],
    [2, 0, 0, "No sessions match."],
    [2, 2, 0, "No session is running."],
    [2, 2, 1, null],
  ])("with %i open, %i shown and %i live says %s", (total, shown, live, notice) => {
    expect(sessionListNotice(total, shown, live)).toBe(notice);
  });

  it("maps only the list's keys to commands", () => {
    expect(["ArrowDown", "ArrowUp", "Enter", "Escape", "a"].map(sessionListCommand)).toEqual(["down", "up", "enter", "escape", "none"]);
  });
});
