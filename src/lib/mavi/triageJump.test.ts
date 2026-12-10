import { describe, expect, it } from "vitest";
import { nextNeedsYouThread, stepRailThreadKey } from "./triageJump";
import type { ThreadRecord, ThreadStatus } from "./threads";

function rec(key: string, lastActivityAt: number): ThreadRecord {
  return {
    key,
    title: key,
    target: { kind: "local", root: `/repo/${key}` },
    mode: "ask",
    model: null,
    sessionId: null,
    conversationId: null,
    createdAt: 0,
    lastActivityAt,
    seenAt: 0,
    movedToTerminalAt: null,
  };
}

describe("nextNeedsYouThread", () => {
  const records = [rec("a", 100), rec("b", 300), rec("c", 200), rec("d", 400)];
  const statuses: Record<string, ThreadStatus> = {
    a: "needs_you",
    b: "working",
    c: "needs_you",
    d: "needs_you",
  };

  it("jumps forward and backward across needs_you threads ordered by recency", () => {
    // Ordered by lastActivityAt desc: d (400), c (200), a (100)
    const statusOf = (r: ThreadRecord) => statuses[r.key];
    expect(nextNeedsYouThread(records, statusOf, null, 1)?.key).toBe("d");
    expect(nextNeedsYouThread(records, statusOf, "d", 1)?.key).toBe("c");
    expect(nextNeedsYouThread(records, statusOf, "c", 1)?.key).toBe("a");
    expect(nextNeedsYouThread(records, statusOf, "a", 1)?.key).toBe("d");
    expect(nextNeedsYouThread(records, statusOf, "d", -1)?.key).toBe("a");
    expect(nextNeedsYouThread(records, statusOf, "b", 1)?.key).toBe("d");
  });

  it("returns null when no threads need attention", () => {
    expect(nextNeedsYouThread(records, () => "working", null, 1)).toBeNull();
  });

  it("reaches threads whose status is needs_you due to waiting child tabs", () => {
    const waitingChildren: Record<string, number> = { b: 1 };
    const statusOf = (r: ThreadRecord): ThreadStatus => (waitingChildren[r.key] ? "needs_you" : "working");
    expect(nextNeedsYouThread(records, statusOf, null, 1)?.key).toBe("b");
    expect(nextNeedsYouThread(records, statusOf, "a", 1)?.key).toBe("b");
    expect(nextNeedsYouThread(records, statusOf, "d", -1)?.key).toBe("b");
  });
});

describe("stepRailThreadKey", () => {
  it("steps cleanly up and down clamped to the visible rail list", () => {
    const keys = ["t1", "t2", "t3"];
    expect(stepRailThreadKey(keys, null, 1)).toBe("t1");
    expect(stepRailThreadKey(keys, "t1", 1)).toBe("t2");
    expect(stepRailThreadKey(keys, "t3", 1)).toBe("t3");
    expect(stepRailThreadKey(keys, "t2", -1)).toBe("t1");
    expect(stepRailThreadKey(keys, "t1", -1)).toBe("t1");
    expect(stepRailThreadKey([], "t1", 1)).toBeNull();
  });
});
