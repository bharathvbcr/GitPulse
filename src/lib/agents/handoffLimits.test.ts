// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { handoffLimitText } from "./handoffLimits";
import type { HandoffAuthority, HandoffStatus } from "./inboxTypes";

const NOW = new Date(2026, 11, 30, 10, 0).getTime();
const LATER = new Date(2026, 11, 30, 12, 30).getTime();
const TOMORROW = new Date(2026, 11, 31, 12, 30).getTime();
const clock = (ms: number) => new Date(ms).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
const day = (ms: number) => new Date(ms).toLocaleDateString(undefined, { day: "numeric", month: "short" });

const limited = (authority: Partial<HandoffAuthority>, status: HandoffStatus = "accepted") => ({
  status,
  authority: { read_only: false, expires_at_ms: LATER, granted_by: "claude:lead", ...authority },
});

describe("handoffLimitText", () => {
  it("says what the receiver may edit and until when", () => {
    expect(handoffLimitText(limited({ read_only: true }), NOW)).toBe(`Read-only until ${clock(LATER)}`);
    expect(handoffLimitText(limited({ paths: ["src", "docs"] }, "offered"), NOW)).toBe(`May edit src, docs until ${clock(LATER)}`);
    expect(handoffLimitText(limited({ paths: ["a", "b", "c", "d", "e"] }), NOW)).toBe(`May edit a, b, c and 2 more until ${clock(LATER)}`);
    expect(handoffLimitText(limited({}), NOW)).toBe(`Limited until ${clock(LATER)}`);
    // Read-only wins over the paths, as it does in the edit guard.
    expect(handoffLimitText(limited({ read_only: true, paths: ["src"] }), NOW)).toBe(`Read-only until ${clock(LATER)}`);
  });

  it("shows the date when the end is not today", () => {
    expect(handoffLimitText(limited({ read_only: true, expires_at_ms: TOMORROW }), NOW)).toBe(
      `Read-only until ${day(TOMORROW)}, ${clock(TOMORROW)}`,
    );
  });

  it("says that the limits ended while the work is open, and that a blocked one allows no edit", () => {
    const ended = `Limits ended ${clock(NOW)}`;
    expect(handoffLimitText(limited({ paths: ["src"], expires_at_ms: NOW }), NOW)).toBe(ended);
    expect(handoffLimitText(limited({ paths: ["src"], expires_at_ms: NOW }, "blocked"), NOW)).toBe(ended);
    expect(handoffLimitText(limited({ paths: ["src"] }, "blocked"), NOW)).toBe(
      `May edit src until ${clock(LATER)}; no edits while blocked`,
    );
  });

  it("is silent without limits, once the handoff is closed, and for a lapsed offer", () => {
    expect(handoffLimitText({ status: "accepted" }, NOW)).toBeNull();
    for (const status of ["completed", "failed", "declined", "cancelled"] as const) {
      expect(handoffLimitText(limited({ read_only: true }, status), NOW), status).toBeNull();
    }
    expect(handoffLimitText({ ...limited({ read_only: true }, "offered"), lapsed: true }, NOW)).toBeNull();
  });
});
