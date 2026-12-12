import { describe, expect, it, vi } from "vitest";
import {
  createSplitPublisher,
  isPlainId,
  livePeerIdsByTerminal,
  messageSplitAgent,
  newPanelKey,
  reachableAgentsByGroup,
  splitPublishPayload,
} from "./splitPeers";
import type { SplitBranch, SplitGroup, SplitNode } from "./splitTree";

/** A right-leaning chain of branches over `panes`, in order. */
function chain(id: string, panes: string[]): SplitNode {
  const [first, ...rest] = panes;
  const leaf: SplitNode = { kind: "leaf", paneId: first };
  if (rest.length === 0) return leaf;
  return {
    kind: "branch",
    id: `${id}-${rest.length}`,
    direction: "row",
    ratio: 0.5,
    a: leaf,
    b: chain(id, rest),
  };
}

function group(id: string, panes: string[]): SplitGroup {
  return { id, tree: chain(`b-${id}`, panes) as SplitBranch };
}

describe("splitPublishPayload", () => {
  it("lists every session once and each group's panes in order", () => {
    const payload = splitPublishPayload(
      [group("g1", ["t1", "t2", "t3"]), group("g2", ["t4", "t5"])],
      {
        t1: "term-1",
        t2: "term-2",
        t3: undefined,
        t4: "term-4",
        t5: "bad id",
        t6: "term-6",
        t7: "term-1",
      },
    );
    expect(payload.sessions).toEqual(["term-1", "term-2", "term-4", "term-6"]);
    expect(payload.groups).toEqual([{ groupId: "g1", members: ["term-1", "term-2"] }]);
  });

  it("drops groups with an unusable id", () => {
    expect(splitPublishPayload([group("g 1", ["t1", "t2"])], { t1: "a", t2: "b" }).groups).toEqual(
      [],
    );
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

describe("newPanelKey", () => {
  it("is a fresh, well-formed key per panel", () => {
    expect(newPanelKey()).toMatch(/^panel-[0-9a-f]{12}$/);
    expect(newPanelKey()).not.toBe(newPanelKey());
    expect(newPanelKey((b) => b.fill(0xab))).toBe("panel-abababababab");
  });
});

describe("reachableAgentsByGroup and livePeerIdsByTerminal", () => {
  it("counts panes with a live agent, not peer records", () => {
    const byTerminal = livePeerIdsByTerminal([
      { peer_id: "claude:a", terminal_session_id: "term-1", liveness: "live" },
      { peer_id: "claude:b", terminal_session_id: "term-1", liveness: "live" },
      { peer_id: "codex:c", terminal_session_id: "term-2", liveness: "live" },
      { peer_id: "agy:d", terminal_session_id: "term-3", liveness: "exited" },
      { peer_id: "bad id", terminal_session_id: "term-3", liveness: "live" },
      { peer_id: "claude:e", liveness: "live" },
    ]);
    expect(byTerminal).toEqual({ "term-1": ["claude:a", "claude:b"], "term-2": ["codex:c"] });
    expect(
      reachableAgentsByGroup(
        [{ groupId: "g1", members: ["term-1", "term-2", "term-3"] }],
        byTerminal,
      ),
    ).toEqual({ g1: 2 });
  });
});

describe("messageSplitAgent", () => {
  it("sends a person's note to the peer over the bus", async () => {
    const invoke = vi.fn().mockResolvedValue({ ok: true });
    await messageSplitAgent({ repoPath: "/r", peerId: "codex:c", body: "please rebase", invoke });
    expect(invoke).toHaveBeenCalledWith("cmd_worktree_send_message", {
      repoPath: "/r",
      fromAgent: "developer",
      toAgent: "codex:c",
      kind: "note",
      body: "please rebase",
    });
  });
});

describe("createSplitPublisher", () => {
  it("sends the latest payload once, skips repeats, retries after a failure, and stops on dispose without withdrawing", async () => {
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
      publisher.update({ sessions: ["term-2"], groups: [] });
      publisher.dispose();
      await vi.advanceTimersByTimeAsync(20);
      expect(invoke).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });
});
