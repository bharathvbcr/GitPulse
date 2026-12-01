import { describe, expect, it, vi } from "vitest";
import { createSplitPublisher, isPlainId, panelKeyFor, reachableAgentsByGroup, splitPublishPayload } from "./splitPeers";
import type { SplitBranch, SplitGroup, SplitNode } from "./splitTree";

/** A right-leaning chain of branches over `panes`, in order. */
function chain(id: string, panes: string[]): SplitNode {
  const [first, ...rest] = panes;
  const leaf: SplitNode = { kind: "leaf", paneId: first };
  if (rest.length === 0) return leaf;
  return { kind: "branch", id: `${id}-${rest.length}`, direction: "row", ratio: 0.5, a: leaf, b: chain(id, rest) };
}

function group(id: string, panes: string[]): SplitGroup {
  return { id, tree: chain(`b-${id}`, panes) as SplitBranch };
}

describe("splitPublishPayload", () => {
  it("lists every session once and each group's panes in order", () => {
    const payload = splitPublishPayload(
      [group("g1", ["t1", "t2", "t3"]), group("g2", ["t4", "t5"])],
      { t1: "term-1", t2: "term-2", t3: undefined, t4: "term-4", t5: "bad id", t6: "term-6", t7: "term-1" },
    );
    expect(payload.sessions).toEqual(["term-1", "term-2", "term-4", "term-6"]);
    expect(payload.groups).toEqual([{ groupId: "g1", members: ["term-1", "term-2"] }]);
  });

  it("drops groups with an unusable id", () => {
    expect(splitPublishPayload([group("g 1", ["t1", "t2"])], { t1: "a", t2: "b" }).groups).toEqual([]);
  });
});

describe("isPlainId", () => {
  it("accepts peer and terminal ids and refuses prose", () => {
    expect(isPlainId("term-123-abc")).toBe(true);
    expect(isPlainId("claude:3f1c")).toBe(true);
    expect(isPlainId("a b")).toBe(false);
    expect(isPlainId("")).toBe(false);
    expect(isPlainId(undefined)).toBe(false);
  });
});

describe("panelKeyFor", () => {
  it("is stable per repository and differs between them", () => {
    expect(panelKeyFor("/r/a")).toBe(panelKeyFor("/r/a"));
    expect(panelKeyFor("/r/a")).not.toBe(panelKeyFor("/r/b"));
    expect(panelKeyFor("/r/a")).toMatch(/^panel-[0-9a-f]{8}$/);
  });
});

describe("reachableAgentsByGroup", () => {
  it("counts live peers registered from a group's panes", () => {
    const counts = reachableAgentsByGroup(
      [{ groupId: "g1", members: ["term-1", "term-2"] }],
      [
        { terminal_session_id: "term-1", liveness: "live" },
        { terminal_session_id: "term-2", liveness: "live" },
        { terminal_session_id: "term-2", liveness: "exited" },
        { terminal_session_id: "term-9", liveness: "live" },
        { liveness: "live" },
      ],
    );
    expect(counts).toEqual({ g1: 2 });
  });
});

describe("createSplitPublisher", () => {
  it("sends the latest payload once, skips repeats, retries after a failure, and withdraws on dispose", async () => {
    vi.useFakeTimers();
    try {
      const invoke = vi.fn().mockRejectedValueOnce(new Error("busy")).mockResolvedValue({});
      const onError = vi.fn();
      const publisher = createSplitPublisher({ repoPath: "/r", invoke, delayMs: 10, onError });
      const one = { sessions: ["term-1"], groups: [] };
      publisher.update({ sessions: ["term-0"], groups: [] });
      publisher.update(one);
      await vi.advanceTimersByTimeAsync(20);
      expect(invoke).toHaveBeenCalledTimes(1);
      expect(invoke).toHaveBeenLastCalledWith("cmd_terminal_publish_split_groups", {
        repoPath: "/r",
        panelKey: publisher.panelKey,
        sessions: ["term-1"],
        groups: [],
      });
      expect(onError).toHaveBeenCalledTimes(1);
      publisher.update(one);
      await vi.advanceTimersByTimeAsync(20);
      expect(invoke).toHaveBeenCalledTimes(2);
      publisher.update(one);
      await vi.advanceTimersByTimeAsync(20);
      expect(invoke).toHaveBeenCalledTimes(2);
      await publisher.dispose();
      expect(invoke).toHaveBeenLastCalledWith("cmd_terminal_publish_split_groups", expect.objectContaining({ sessions: [], groups: [] }));
      publisher.update(one);
      await vi.advanceTimersByTimeAsync(20);
      expect(invoke).toHaveBeenCalledTimes(3);
    } finally {
      vi.useRealTimers();
    }
  });
});
