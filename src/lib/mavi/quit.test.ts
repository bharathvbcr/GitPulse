// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { maviQuitRisks } from "./quit";
import type { ThreadRecord } from "./threads";

const record = (key: string, extra: Partial<ThreadRecord> = {}): ThreadRecord => ({
  key,
  sessionId: `s-${key}`,
  title: `T ${key}`,
  target: { kind: "local", root: "/r" },
  mode: "ask",
  model: null,
  conversationId: null,
  createdAt: 0,
  lastActivityAt: 0,
  seenAt: 0,
  movedToTerminalAt: null,
  ...extra,
});

describe("maviQuitRisks", () => {
  it("names threads in the middle of a turn, not idle or ended ones", () => {
    const phases: Record<string, "working" | "approval" | "idle" | "ended"> = { a: "working", b: "approval", c: "idle", d: "ended" };
    const risks = maviQuitRisks(
      [record("a", { conversationId: "x" }), record("b", { target: { kind: "ssh", host: "h", dir: "~/d" } }), record("c"), record("d")],
      (r) => ({ phase: phases[r.key]! }),
    );
    expect(risks).toEqual([
      { label: "Manvi: T a", repoPath: "/r", resumable: true },
      { label: "Manvi: T b", repoPath: "h:~/d", resumable: false },
    ]);
  });

  it("says when queued messages will come back as a draft", () => {
    const [risk] = maviQuitRisks([record("a")], () => ({ phase: "working" }), () => 2);
    expect(risk!.label).toBe("Manvi: T a (2 queued messages, kept as a draft)");
  });
});
