import { describe, expect, it } from "vitest";
import { classifyRailKeyAction, nextNeedsYouThread, stepRailThreadKey } from "./triageJump";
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
    expect(stepRailThreadKey(keys, null, -1)).toBe("t3");
    expect(stepRailThreadKey(keys, "missing", 1)).toBe("t1");
    expect(stepRailThreadKey(keys, "missing", -1)).toBe("t3");
    expect(stepRailThreadKey(keys, "t1", 1)).toBe("t2");
    expect(stepRailThreadKey(keys, "t3", 1)).toBe("t3");
    expect(stepRailThreadKey(keys, "t2", -1)).toBe("t1");
    expect(stepRailThreadKey(keys, "t1", -1)).toBe("t1");
    expect(stepRailThreadKey([], "t1", 1)).toBeNull();
  });
});

describe("classifyRailKeyAction", () => {
  const base = {
    renaming: false,
    isInput: false,
    targetThreadKey: null as string | null,
    flatKeys: ["t1", "t2", "t3"],
    focusedKey: "t1",
    openKey: "t2",
  };

  it("moves focus with ArrowDown, ArrowUp, j, and k", () => {
    expect(classifyRailKeyAction({ ...base, key: "ArrowDown" })).toEqual({ kind: "focus", key: "t2" });
    expect(classifyRailKeyAction({ ...base, key: "j" })).toEqual({ kind: "focus", key: "t2" });
    expect(classifyRailKeyAction({ ...base, key: "J" })).toEqual({ kind: "focus", key: "t2" });
    expect(classifyRailKeyAction({ ...base, focusedKey: "t2", key: "ArrowUp" })).toEqual({ kind: "focus", key: "t1" });
    expect(classifyRailKeyAction({ ...base, focusedKey: "t2", key: "k" })).toEqual({ kind: "focus", key: "t1" });
    expect(classifyRailKeyAction({ ...base, focusedKey: null, key: "ArrowDown" })).toEqual({ kind: "focus", key: "t3" });
  });

  it("ignores j/k inside inputs but allows ArrowDown/ArrowUp", () => {
    expect(classifyRailKeyAction({ ...base, isInput: true, key: "j" })).toEqual({ kind: "none" });
    expect(classifyRailKeyAction({ ...base, isInput: true, key: "k" })).toEqual({ kind: "none" });
    expect(classifyRailKeyAction({ ...base, isInput: true, key: "ArrowDown" })).toEqual({ kind: "focus", key: "t2" });
    expect(classifyRailKeyAction({ ...base, isInput: true, key: "Enter", targetThreadKey: "t1" })).toEqual({ kind: "none" });
  });

  it("opens a thread on Enter only when targetThreadKey matches a visible thread row", () => {
    expect(classifyRailKeyAction({ ...base, key: "Enter", targetThreadKey: "t2" })).toEqual({ kind: "open", key: "t2" });
    expect(classifyRailKeyAction({ ...base, key: "Enter", targetThreadKey: "missing" })).toEqual({ kind: "none" });
    // Non-thread buttons (New, Clear filter, Split, Rename, Remove) have targetThreadKey === null
    // and must NOT fall back to focusedKey or openKey.
    expect(classifyRailKeyAction({ ...base, key: "Enter", targetThreadKey: null })).toEqual({ kind: "none" });
  });

  it("returns none when defaultPrevented, composing, renaming, modified, empty, or unrelated key", () => {
    expect(classifyRailKeyAction({ ...base, key: "ArrowDown", defaultPrevented: true })).toEqual({ kind: "none" });
    expect(classifyRailKeyAction({ ...base, key: "ArrowDown", isComposing: true })).toEqual({ kind: "none" });
    expect(classifyRailKeyAction({ ...base, key: "ArrowDown", renaming: true })).toEqual({ kind: "none" });
    expect(classifyRailKeyAction({ ...base, key: "ArrowDown", metaKey: true })).toEqual({ kind: "none" });
    expect(classifyRailKeyAction({ ...base, key: "ArrowDown", ctrlKey: true })).toEqual({ kind: "none" });
    expect(classifyRailKeyAction({ ...base, key: "ArrowDown", altKey: true })).toEqual({ kind: "none" });
    expect(classifyRailKeyAction({ ...base, key: "ArrowDown", flatKeys: [] })).toEqual({ kind: "none" });
    expect(classifyRailKeyAction({ ...base, key: "Space", targetThreadKey: "t1" })).toEqual({ kind: "none" });
  });
});
