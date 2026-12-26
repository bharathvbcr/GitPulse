// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { applyLine, emptyThread } from "./reduce";
import { buildClientTranscript, buildHandoffRecap, hasConversation } from "./transcript";
import { toRows } from "./rows";
import type { ThreadState } from "./types";

function thread(lines: unknown[]): ThreadState {
  const state = emptyThread();
  lines.forEach((line, i) => applyLine(state, JSON.stringify(line), i + 1));
  return state;
}
const said = (n: number, text: string) => ({ type: "mavi_user", text, turn: n });
const facts = { fromAgent: "Claude Code", worktree: "/repo-wt", branch: "mavi/x", files: ["src/a.ts"] };

describe("results from delegated threads", () => {
  // The host marks them automatic too: they are not a background task's report.
  const state = thread([said(1, "go"), { type: "mavi_user", origin: "delegation", automatic: true, turn: 2, text: "### A (delegation d1)\nDone." }]);

  it("are their own item, not the person's message or a background-task notice", () => {
    expect(state.items.map((i) => i.kind)).toEqual(["user", "delegation_results"]);
    expect(toRows(state.items, null)).toHaveLength(2);
  });

  it("are named as other agents' output in what another agent reads", () => {
    const text = buildClientTranscript(state);
    expect(text).toContain("Results from delegated threads (other agents' output)");
    expect(text).not.toContain("User: ### A");
  });
});

describe("buildHandoffRecap", () => {
  it("says it is background and where the work is", () => {
    const recap = buildHandoffRecap(thread([said(1, "Fix the parser")]), facts);
    expect(recap).toContain("not a new request");
    expect(recap).toContain("Worktree: /repo-wt");
    expect(recap).toContain("Branch: mavi/x");
    expect(recap).toContain("src/a.ts");
    expect(recap).toContain("User: Fix the parser");
    expect(recap).not.toContain("earlier turns are left out");
  });

  it("keeps the newest turns when it does not fit, and says so", () => {
    const long = thread(Array.from({ length: 40 }, (_, i) => said(i + 1, `message-${i + 1} ${"x".repeat(100)}`)));
    const recap = buildHandoffRecap(long, facts, 2000);
    expect(recap.length).toBeLessThanOrEqual(2000);
    expect(recap).toContain("message-40 ");
    expect(recap).not.toContain("message-1 ");
    expect(recap).toContain("earlier turns are left out");
    expect(recap.indexOf("message-39 ")).toBeLessThan(recap.indexOf("message-40 "));
  });

  it("does not pass off what it could not read as nothing", () => {
    const recap = buildHandoffRecap(null, { ...facts, branch: null, files: [] });
    expect(recap).toContain("Branch: unknown");
    expect(recap).toContain("none recorded");
    expect(hasConversation(null)).toBe(false);
    expect(hasConversation(thread([said(1, "hi")]))).toBe(true);
  });
});
