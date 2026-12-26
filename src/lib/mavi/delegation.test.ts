// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { IpcError } from "../ipc/invoke";
import {
  acpRefusal,
  childStatus,
  countResults,
  delegateModes,
  delegationsHeadline,
  impactLine,
  inheritedMode,
  isForceable,
  parseDelegateFiles,
  recordLine,
  refusalText,
  reviewBlocked,
  reviewLine,
  sortDelegations,
  undelivered,
} from "./delegation";
import { delegation, outcome } from "./delegationFixture";

describe("what a delegation says", () => {
  it("counts by state, and puts what needs the person first", () => {
    const list = [
      delegation({ id: "done", status: "completed", finished_at_ms: 5 }),
      delegation({ id: "w1", status: "working", created_at_ms: 2 }),
      delegation({ id: "w0", status: "starting", created_at_ms: 1 }),
      delegation({ id: "ask", status: "needs_you", created_at_ms: 9 }),
      delegation({ id: "later", status: "failed", finished_at_ms: 8 }),
    ];
    expect(delegationsHeadline(list)).toBe("2 working · 1 needs you · 1 done · 1 failed");
    expect(sortDelegations(list).map((d) => d.id)).toEqual(["ask", "w1", "w0", "later", "done"]);
  });

  it("never reads unknown impact as no impact, and says why it is unknown", () => {
    expect(impactLine(null)).toContain("unknown");
    const unknown = impactLine(outcome({ impact_available: false, impact_reason: "no index", impacted: 0 }));
    expect(unknown).toBe("Impact unknown: no index. Run the full test suite.");
    expect(unknown).not.toMatch(/\b0\b/);
    expect(impactLine(outcome({ impact_available: false, impact_reason: null }))).toContain("the code index had no answer");
    expect(impactLine(outcome({ run_full_suite: true }))).toContain("run the full test suite");
    expect(impactLine(outcome({ impacted: 1 }))).toBe("1 symbol reached.");
  });

  it("calls a result verified only on a passing verdict", () => {
    const review = { reviewer_id: "r", commit: "abcdef1234567", detail: "" };
    expect(reviewLine({ review: null })).toBe("Not verified");
    expect(reviewLine({ review: { ...review, verdict: "inconclusive" } })).toContain("not verified");
    expect(reviewLine({ review: { ...review, verdict: "passed" } })).toBe("Review passed at abcdef12");
    expect(recordLine({ state: "not_recorded", task_id: null, run_id: null, reason: "Work is off" })).toContain("Work is off");
  });

  it("says when a run's end did not reach the board it is recorded on", () => {
    const record = { state: "recorded" as const, task_id: "T-1", run_id: "R-1" };
    expect(recordLine({ ...record, reason: null })).toBe("On the Work board as T-1.");
    expect(recordLine({ ...record, reason: "Its end could not be written to the board: locked" })).toBe(
      "On the Work board as T-1. Its end could not be written to the board: locked",
    );
  });

  it("counts a result as undelivered until the parent's agent has it", () => {
    const list = (["none", "pending", "held", "delivered", "acknowledged"] as const).map((delivery) => delegation({ id: delivery, delivery }));
    expect(undelivered(list).map((d) => d.id)).toEqual(["pending", "held"]);
  });

  it("offers a review only of finished, committed work", () => {
    expect(reviewBlocked(delegation())).toContain("running");
    const settled = { status: "completed" as const };
    expect(reviewBlocked(delegation({ ...settled }))).toContain("not been read");
    expect(reviewBlocked(delegation({ ...settled, outcome: outcome({ commits: 0 }) }))).toContain("committed nothing");
    expect(reviewBlocked(delegation({ ...settled, outcome: outcome({ uncommitted: 2 }) }))).toContain("uncommitted");
    expect(reviewBlocked(delegation({ ...settled, outcome: outcome() }))).toBeNull();
  });

  it("counts the results in a delivered message by the host's own headings", () => {
    expect(countResults("intro\n### A (delegation d1)\nx\n### Notes\n### B (delegation d2)\n")).toBe(2);
    expect(countResults("plain")).toBe(0);
  });
});

describe("a child's status", () => {
  it("folds in how it settled, since its agent is stopped on purpose", () => {
    const done = { status: "completed" as const, finished_at_ms: 50 };
    expect(childStatus("not_running", done, 10, false)).toBe("done");
    expect(childStatus("not_running", done, 60, false)).toBe("not_running");
    expect(childStatus("not_running", { status: "failed", finished_at_ms: 50 }, 10, false)).toBe("failed");
    expect(childStatus("idle", { status: "needs_you", finished_at_ms: null }, 10, true)).toBe("needs_you");
    expect(childStatus("not_running", null, 0, false)).toBe("not_running");
    // Its own open request is never hidden by an older delegation state.
    expect(childStatus("needs_you", done, 0, false)).toBe("needs_you");
  });
});

describe("the delegate form's rules", () => {
  it("offers no mode above the parent's and never bypass", () => {
    expect(delegateModes("ask").map((m) => m.id)).toEqual(["inspect", "ask"]);
    expect(delegateModes("bypass").map((m) => m.id)).not.toContain("bypass");
    expect(delegateModes("something-new").map((m) => m.id)).toEqual(["inspect"]);
    expect(inheritedMode("bypass")).toBe("auto_review");
    expect(inheritedMode("edit")).toBe("edit");
  });

  it("rules a custom ACP agent out where the host does: Inspect, Ask first and any review", () => {
    expect(acpRefusal("ask", false)).toContain("Ask first");
    expect(acpRefusal("inspect", false)).toContain("Waylode can't hold it");
    for (const mode of ["edit", "auto_review", "preapproved"]) expect(acpRefusal(mode, false)).toBeNull();
    expect(acpRefusal("edit", true)).toContain("Can't review");
  });

  it("reads files as repository paths and refuses any outside it", () => {
    expect(parseDelegateFiles("src/a.ts\n ./src/b/ , src/a.ts\n\n")).toEqual({ files: ["src/a.ts", "src/b/"] });
    for (const bad of ["/etc/passwd", "../x", "src/../../x", "C:\\x", "..\\x"]) expect(parseDelegateFiles(bad)).toHaveProperty("error");
    expect(parseDelegateFiles(Array.from({ length: 33 }, (_, i) => `f${i}`).join("\n"))).toHaveProperty("error");
  });

  it("lets only a scope refusal be overridden", () => {
    expect(isForceable(new IpcError("preflight_blocked", "Lane x holds src/a.rs"))).toBe(true);
    expect(isForceable(new IpcError("preflight_blocked", "Restack holds it", { code: "branch_held", override_hint: null }))).toBe(false);
    expect(isForceable(new IpcError("repository_trust_required", "This repository is not trusted"))).toBe(false);
    expect(isForceable(new Error("boom"))).toBe(false);
    expect(refusalText("Lane x holds a. Resolve the preflight issue or pass override_conflicts=true / force=true.")).toBe("Lane x holds a.");
  });
});
