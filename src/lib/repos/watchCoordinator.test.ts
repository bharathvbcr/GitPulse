import { describe, expect, it, vi } from "vitest";
import { IpcError } from "../ipc/invoke";
import { createSessionBook } from "./sessionBook";
import type { RepoSession } from "./storeTypes";
import { createWatchCoordinator, type WatchCoordinatorDeps } from "./watchCoordinator";
import { WATCH_ACTIVE, WATCH_NOT_TRUSTED } from "./watchState";

function harness(scope?: () => "narrow" | "whole", refuse?: unknown) {
  const calls: [string, Record<string, unknown>][] = [];
  const invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => {
    calls.push([command, args ?? {}]);
    if (refuse !== undefined && command === "cmd_watch_repo") throw refuse;
    return undefined;
  });
  const sessions: Record<string, RepoSession> = {};
  const patches: Record<string, unknown>[] = [];
  const deps = {
    invoke,
    options: { caseInsensitive: false },
    sessionBook: createSessionBook((a, b) => a === b),
    sessionById: (id: string) => sessions[id],
    activeSession: () => undefined,
    findSessionByPath: () => undefined,
    applyToSession: (_id: string, _g: number, patch: unknown) => {
      patches.push(patch as Record<string, unknown>);
      return true;
    },
    refresh: async () => {},
    holdsPath: () => false,
    isHidden: () => false,
    watchScope: scope,
  } as unknown as WatchCoordinatorDeps;
  const coordinator = createWatchCoordinator(deps);
  const open = (id: string, path: string) => {
    sessions[id] = { id, path, generation: 1 } as RepoSession;
  };
  const watchCalls = () => calls.filter(([command]) => command === "cmd_watch_repo").map(([, args]) => args);
  return { coordinator, open, watchCalls, calls };
}

describe("watch scope on the watch invoke", () => {
  it("sends exactly { repoPath } when the dep is absent or narrow", async () => {
    for (const scope of [undefined, () => "narrow" as const]) {
      const h = harness(scope);
      await h.coordinator.watch("/r/a");
      expect(h.watchCalls()).toEqual([{ repoPath: "/r/a" }]);
      expect(Object.keys(h.watchCalls()[0])).toEqual(["repoPath"]);
    }
  });

  it("adds scope: whole when the dep says whole", async () => {
    const h = harness(() => "whole");
    await h.coordinator.watch("/r/a");
    expect(h.watchCalls()).toEqual([{ repoPath: "/r/a", scope: "whole" }]);
  });
});

describe("reassertWatches", () => {
  it("re-invokes the watch for every admitted repo with the scope now in force, and only those", async () => {
    let scope: "narrow" | "whole" = "narrow";
    const h = harness(() => scope);
    h.open("a", "/r/a");
    h.open("b", "/r/b");
    h.open("c", "/r/c");
    await h.coordinator.acquireWatch("a", "/r/a", true);
    await h.coordinator.acquireWatch("b", "/r/b", false);
    // "c" never held a slot, so it is not re-registered.
    expect(h.watchCalls()).toHaveLength(2);

    scope = "whole";
    await h.coordinator.reassertWatches();
    const after = h.watchCalls().slice(2);
    expect(after).toHaveLength(2);
    expect(after).toEqual(
      expect.arrayContaining([
        { repoPath: "/r/a", scope: "whole" },
        { repoPath: "/r/b", scope: "whole" },
      ]),
    );
  });

  it("does nothing when no watch is admitted", async () => {
    const h = harness(() => "whole");
    await h.coordinator.reassertWatches();
    expect(h.watchCalls()).toEqual([]);
  });
});

// A watch the backend refuses must show as a tab that is not watched, with the
// reason, and never as one that is: the poll compensates only for a state it
// can see. The refusal's own sentence points at the app the person is in.
describe("a watch refused for want of trust", () => {
  it("is a visible not-watching state that says why, from the refusal's kind", async () => {
    const refusal = new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED: Open /r/a in Waylode and trust it", { path: "/r/a" });
    const h = harness(undefined, refusal);
    await expect(h.coordinator.watch("/r/a")).resolves.toEqual({ status: "degraded", reason: WATCH_NOT_TRUSTED });
  });

  it("keeps any other failure's own reason", async () => {
    const h = harness(undefined, new Error("the watch table is full"));
    await expect(h.coordinator.watch("/r/a")).resolves.toEqual({ status: "degraded", reason: "the watch table is full" });
  });

  it("does not read the message: the same words under another kind are an ordinary failure", async () => {
    const h = harness(undefined, new IpcError("unclassified", "REPOSITORY_TRUST_REQUIRED: Open /r/a"));
    const state = await h.coordinator.watch("/r/a");
    expect(state.status).toBe("degraded");
    expect(state.reason).not.toBe(WATCH_NOT_TRUSTED);
  });
});

describe("reconcileAfterWake", () => {
  it("adopts backend-resumed paths into watchPool without issuing duplicate cmd_watch_repo calls", async () => {
    const calls: [string, Record<string, unknown>][] = [];
    const invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => {
      calls.push([command, args ?? {}]);
      return undefined;
    });
    const sessions: Record<string, RepoSession> = {
      a: { id: "a", path: "/r/a", generation: 1 } as RepoSession,
      b: { id: "b", path: "/r/b", generation: 1 } as RepoSession,
      c: { id: "c", path: "/r/c", generation: 1 } as RepoSession,
    };
    const patches: Array<[string, Record<string, unknown>]> = [];
    const coordinator = createWatchCoordinator({
      invoke,
      options: { caseInsensitive: false },
      sessionBook: createSessionBook((x, y) => x === y),
      sessionById: (id) => sessions[id],
      activeSession: () => sessions.a,
      findSessionByPath: (path) => Object.values(sessions).find((s) => s.path === path),
      applyToSession: (id, _g, patch) => {
        patches.push([id, patch as Record<string, unknown>]);
        return true;
      },
      refresh: async () => {},
      holdsPath: () => false,
      isHidden: () => false,
    } as unknown as WatchCoordinatorDeps);

    await coordinator.reconcileAfterWake(["/r/a", "/r/b"]);
    expect(coordinator.hasWatch("a")).toBe(true);
    expect(coordinator.hasWatch("b")).toBe(true);
    expect(coordinator.hasWatch("c")).toBe(false);
    expect(calls.filter(([cmd]) => cmd === "cmd_watch_repo")).toEqual([]);
    expect(patches).toEqual([
      ["a", { watch: WATCH_ACTIVE }],
      ["b", { watch: WATCH_ACTIVE }],
    ]);

    // Calling reconcileAfterWake again with the same resumed paths is idempotent.
    await coordinator.reconcileAfterWake(["/r/a", "/r/b"]);
    expect(calls.filter(([cmd]) => cmd === "cmd_watch_repo")).toEqual([]);
  });

  it("watches only admitted tabs missing from backend resumed paths", async () => {
    const calls: [string, Record<string, unknown>][] = [];
    const invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => {
      calls.push([command, args ?? {}]);
      return undefined;
    });
    const sessions: Record<string, RepoSession> = {
      a: { id: "a", path: "/r/a", generation: 1 } as RepoSession,
      b: { id: "b", path: "/r/b", generation: 1 } as RepoSession,
    };
    const coordinator = createWatchCoordinator({
      invoke,
      options: { caseInsensitive: false },
      sessionBook: createSessionBook((x, y) => x === y),
      sessionById: (id) => sessions[id],
      activeSession: () => sessions.a,
      findSessionByPath: (path) => Object.values(sessions).find((s) => s.path === path),
      applyToSession: () => true,
      refresh: async () => {},
      holdsPath: () => false,
      isHidden: () => false,
    } as unknown as WatchCoordinatorDeps);

    // Pre-admit both tabs in the pool, then reconcile where only /r/a was resumed by backend.
    coordinator.admitWatch("a", true);
    coordinator.admitWatch("b", false);
    await coordinator.reconcileAfterWake(["/r/a"]);

    const watchCalls = calls
      .filter(([cmd]) => cmd === "cmd_watch_repo")
      .map(([, args]) => args);
    expect(watchCalls).toEqual([{ repoPath: "/r/b" }]);
  });
});
