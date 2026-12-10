import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  COLLISION_RISK_EVENT,
  createCollisionStream,
  normalizeRepoKey,
  subscribeTerminalCollisionRisk,
  type CollisionRiskEvent,
} from "./collisionStream";
import type { CollisionRisk } from "./types";
import { validateWorkResponse } from "../work/contracts";

function makeRisk(overrides: Partial<CollisionRisk> = {}): CollisionRisk {
  return {
    ok: true,
    error: "",
    overlapping_files: 0,
    worktrees_involved: 0,
    scanned_worktrees: 2,
    unscanned_worktrees: 0,
    failed_worktrees: 0,
    truncated: false,
    items: [],
    sessions_ok: true,
    sessions_error: "",
    shared_worktree_files: 0,
    shared_worktrees: [],
    missing_worktrees: [],
    file_claims: [],
    claims_error: "",
    claims_total: 0,
    claims_truncated: false,
    ...overrides,
  };
}

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

describe("collisionStream (TerminalPanel pushed collision updates)", () => {
  it("hydrates once on mount, applies matching insights:collision-risk events, ignores other repos, and cleans up on unmount", async () => {
    const handlers = new Map<string, (event: { payload: CollisionRiskEvent }) => void>();
    const unlisten = vi.fn();
    const listen = vi.fn(async <T,>(event: string, handler: (e: { payload: T }) => void) => {
      handlers.set(event, handler as (e: { payload: CollisionRiskEvent }) => void);
      return unlisten;
    });
    const hydrated = makeRisk({ overlapping_files: 0 });
    const getRisk = vi.fn(async () => hydrated);

    let onVisible: (() => void) | null = null;
    const stopVisibility = vi.fn();
    const stream = createCollisionStream({
      listen,
      getRisk,
      onVisibilityVisible: (cb) => {
        onVisible = cb;
        return stopVisibility;
      },
    });

    const received: Array<CollisionRisk | null> = [];
    const detach = stream.attach("/repos/alpha", (risk) => {
      if (risk) validateWorkResponse("cmd_collision_risk", risk);
      received.push(risk);
    });
    await flush();

    // Mounting triggers exactly one hydration call and registers one Tauri listener.
    expect(getRisk).toHaveBeenCalledTimes(1);
    expect(getRisk).toHaveBeenCalledWith("/repos/alpha");
    expect(listen).toHaveBeenCalledTimes(1);
    expect(listen).toHaveBeenCalledWith(COLLISION_RISK_EVENT, expect.any(Function));
    expect(received).toEqual([hydrated]);

    // Pushed event for another repository is ignored.
    const pushedOther = makeRisk({ overlapping_files: 3, worktrees_involved: 2 });
    handlers.get(COLLISION_RISK_EVENT)?.({
      payload: { repoPath: "/repos/beta", risk: pushedOther },
    });
    expect(received).toHaveLength(1);

    // Pushed event for the matching repository (even with trailing slash) is applied.
    const pushedMatch = makeRisk({
      overlapping_files: 1,
      worktrees_involved: 2,
      items: [
        {
          path: "src/app.ts",
          worktrees: [
            { path: "/repos/alpha", branch: "main", agent_kind: "" },
            { path: "/repos/alpha-wt", branch: "feat", agent_kind: "claude" },
          ],
        },
      ],
    });
    handlers.get(COLLISION_RISK_EVENT)?.({
      payload: { repoPath: "/repos/alpha/", risk: pushedMatch },
    });
    expect(received).toEqual([hydrated, pushedMatch]);

    // Visibility transition from hidden to visible triggers re-hydration.
    const rehydrated = makeRisk({ overlapping_files: 2, worktrees_involved: 2 });
    getRisk.mockResolvedValueOnce(rehydrated);
    onVisible?.();
    await flush();
    expect(getRisk).toHaveBeenCalledTimes(2);
    expect(received).toEqual([hydrated, pushedMatch, rehydrated]);

    // Reconnection re-subscribes and re-hydrates active subscribers.
    const afterReconnect = makeRisk({ overlapping_files: 0 });
    getRisk.mockResolvedValueOnce(afterReconnect);
    stream.reconnect();
    await flush();
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(listen).toHaveBeenCalledTimes(2);
    expect(getRisk).toHaveBeenCalledTimes(3);
    expect(received[received.length - 1]).toEqual(afterReconnect);

    // Unmount cleans up both the visibility listener and the Tauri event listener.
    detach();
    expect(stopVisibility).toHaveBeenCalledTimes(1);
    expect(unlisten).toHaveBeenCalledTimes(2);
    expect(stream.subscriberCount()).toBe(0);
  });

  it("rejects malformed pushed payloads and clears state on hydration failure", async () => {
    let pushedHandler: ((e: { payload: CollisionRiskEvent }) => void) | null = null;
    const stream = createCollisionStream({
      listen: async <T,>(_event: string, handler: (e: { payload: T }) => void) => {
        pushedHandler = handler as (e: { payload: CollisionRiskEvent }) => void;
        return () => {};
      },
      getRisk: async () => {
        throw new Error("backend unavailable");
      },
      onVisibilityVisible: () => () => {},
    });

    const received: Array<CollisionRisk | null> = [];
    const detach = stream.attach("/repos/alpha", (risk) => received.push(risk));
    await flush();
    expect(received).toEqual([null]);

    // Malformed payload fails validateWorkResponse and is dropped.
    pushedHandler?.({
      payload: { repoPath: "/repos/alpha", risk: { ok: "not-a-bool" } as unknown as CollisionRisk },
    });
    // Missing repoPath is dropped.
    pushedHandler?.({
      payload: null as unknown as CollisionRiskEvent,
    });
    expect(received).toEqual([null]);
    detach();
  });

  it("handles late-resolving listen promise when unmounted before listen resolves", async () => {
    let resolveListen!: (stop: () => void) => void;
    const stop = vi.fn();
    const stream = createCollisionStream({
      listen: () => new Promise<() => void>((resolve) => { resolveListen = resolve; }),
      getRisk: async () => makeRisk(),
      onVisibilityVisible: () => () => {},
    });

    const detach = stream.attach("/repos/alpha", () => {});
    detach();
    resolveListen(stop);
    await flush();
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it("handles listen rejection cleanly and normalizes root and trailing-slash paths", async () => {
    expect(normalizeRepoKey("/")).toBe("/");
    expect(normalizeRepoKey("C:\\")).toBe("C:\\");
    expect(normalizeRepoKey("/tmp/repo///")).toBe("/tmp/repo");

    const stream = createCollisionStream({
      listen: async () => {
        throw new Error("no tauri runtime");
      },
      getRisk: async () => makeRisk(),
      onVisibilityVisible: () => () => {},
    });
    const received: Array<CollisionRisk | null> = [];
    const detach = stream.attach("/repos/alpha", (r) => received.push(r));
    await flush();
    expect(received).toHaveLength(1);
    stream.reconnect();
    await flush();
    detach();
    // Reconnect when empty is a no-op.
    stream.reconnect();
  });

  it("wires TerminalPanel.svelte to subscribeTerminalCollisionRisk without 15s polling or direct Tauri event imports", () => {
    const here = dirname(fileURLToPath(import.meta.url));
    const panelSource = readFileSync(join(here, "..", "components", "TerminalPanel.svelte"), "utf8");
    expect(panelSource).toContain("subscribeTerminalCollisionRisk");
    expect(panelSource).not.toContain("createAdaptiveTimer(poll, 15_000)");
    expect(panelSource).not.toContain('from "@tauri-apps/api/event"');
    expect(typeof subscribeTerminalCollisionRisk).toBe("function");
  });
});
