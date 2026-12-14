import { afterEach, describe, expect, it, vi } from "vitest";
import type { AdaptiveHost } from "../runtime/adaptiveTimer";
import type { CollisionRisk } from "./types";
import {
  COLLISION_DEBOUNCE_MS,
  COLLISION_FALLBACK_INTERVAL_MS,
  createCollisionRefreshController,
  notifyCollisionRepoChanged,
  resolveFamilyForPath,
  subscribeCollisionRepoChanged,
  type FocusEventHost,
} from "./collisionRefresh";

function emptyRisk(): CollisionRisk {
  return {
    ok: true,
    error: "",
    overlapping_files: 0,
    worktrees_involved: 0,
    scanned_worktrees: 1,
    unscanned_worktrees: 0,
    failed_worktrees: 0,
    missing_worktrees: [],
    truncated: false,
    items: [],
    shared_worktree_files: 0,
    shared_worktrees: [],
    sessions_ok: true,
    sessions_error: "",
    file_claims: [],
    claims_error: "",
    claims_total: 0,
    claims_truncated: false,
  };
}

function fakeAdaptiveHost(): AdaptiveHost & { setHidden(hidden: boolean): void } {
  let hidden = false;
  const listeners = new Map<string, Set<() => void>>();
  return {
    setTimeout: (handler, ms) => setTimeout(handler, ms),
    clearTimeout: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
    addEventListener: (type, listener) => {
      let set = listeners.get(type);
      if (!set) {
        set = new Set();
        listeners.set(type, set);
      }
      set.add(listener);
    },
    removeEventListener: (type, listener) => {
      listeners.get(type)?.delete(listener);
    },
    isHidden: () => hidden,
    setHidden(next: boolean) {
      hidden = next;
      for (const listener of listeners.get("visibilitychange") ?? []) listener();
    },
  };
}

function fakeFocusHost(): FocusEventHost & { emitFocus(): void } {
  const listeners = new Set<() => void>();
  return {
    addEventListener: (_type, listener) => {
      listeners.add(listener);
    },
    removeEventListener: (_type, listener) => {
      listeners.delete(listener);
    },
    emitFocus() {
      for (const listener of listeners) listener();
    },
  };
}

describe("collisionRefresh", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("runs one initial fetch and zero additional calls during a 60-second idle period, then runs slow fallback at 120s", async () => {
    vi.useFakeTimers();
    const fetchRisk = vi.fn(async () => emptyRisk());
    const onResult = vi.fn();
    const adaptiveHost = fakeAdaptiveHost();
    const focusHost = fakeFocusHost();

    const controller = createCollisionRefreshController({
      repoPath: "/repos/app",
      fetchRisk,
      onResult,
      adaptiveHost,
      focusHost,
    });

    expect(fetchRisk).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(fetchRisk).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(COLLISION_FALLBACK_INTERVAL_MS - 60_000 + COLLISION_DEBOUNCE_MS);
    expect(fetchRisk).toHaveBeenCalledTimes(2);

    controller.dispose();
  });

  it("coalesces a burst of 20 rapid file events within 1 second into a single getCollisionRisk call", async () => {
    vi.useFakeTimers();
    const fetchRisk = vi.fn(async () => emptyRisk());
    const onResult = vi.fn();
    const adaptiveHost = fakeAdaptiveHost();
    const focusHost = fakeFocusHost();

    const controller = createCollisionRefreshController({
      repoPath: "/repos/app",
      fetchRisk,
      onResult,
      adaptiveHost,
      focusHost,
    });
    expect(fetchRisk).toHaveBeenCalledTimes(1);

    for (let i = 0; i < 20; i++) {
      controller.schedule();
      await vi.advanceTimersByTimeAsync(50);
    }
    // 20 events spaced 50ms apart = 1000ms total; debounce hasn't elapsed since the last one.
    expect(fetchRisk).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(COLLISION_DEBOUNCE_MS);
    expect(fetchRisk).toHaveBeenCalledTimes(2);

    controller.dispose();
  });

  it("routes repo-changed notifications by repository family so sibling worktree edits refresh open panels", async () => {
    vi.useFakeTimers();
    const pathOpts = { caseInsensitive: false };
    const tabs = [
      { path: "/repos/app", family: "/repos/app/.git" },
      { path: "/repos/app/.claude/worktrees/lane-a", family: "/repos/app/.git" },
      { path: "/repos/other", family: "/repos/other/.git" },
    ];
    const fetchRisk = vi.fn(async () => emptyRisk());
    const controller = createCollisionRefreshController({
      repoPath: "/repos/app",
      fetchRisk,
      onResult: () => {},
      adaptiveHost: fakeAdaptiveHost(),
      focusHost: fakeFocusHost(),
    });
    const unsub = subscribeCollisionRepoChanged(
      {
        repoPath: "/repos/app",
        getFamily: () => resolveFamilyForPath("/repos/app", tabs, pathOpts),
        pathOpts,
      },
      controller.schedule,
    );

    expect(fetchRisk).toHaveBeenCalledTimes(1);

    // Unrelated repository does not trigger refresh.
    notifyCollisionRepoChanged("/repos/other", resolveFamilyForPath("/repos/other", tabs, pathOpts));
    await vi.advanceTimersByTimeAsync(COLLISION_DEBOUNCE_MS + 50);
    expect(fetchRisk).toHaveBeenCalledTimes(1);

    // Sibling worktree in the same family triggers a debounced refresh.
    notifyCollisionRepoChanged(
      "/repos/app/.claude/worktrees/lane-a",
      resolveFamilyForPath("/repos/app/.claude/worktrees/lane-a", tabs, pathOpts),
    );
    await vi.advanceTimersByTimeAsync(COLLISION_DEBOUNCE_MS);
    expect(fetchRisk).toHaveBeenCalledTimes(2);

    unsub();
    controller.dispose();
  });

  it("triggers a debounced refresh on window focus and ignores late responses after dispose", async () => {
    vi.useFakeTimers();
    let resolveSecond: ((risk: CollisionRisk) => void) | null = null;
    let call = 0;
    const fetchRisk = vi.fn(async () => {
      call += 1;
      if (call === 1) return emptyRisk();
      return await new Promise<CollisionRisk>((resolve) => {
        resolveSecond = resolve;
      });
    });
    const onResult = vi.fn();
    const focusHost = fakeFocusHost();
    const controller = createCollisionRefreshController({
      repoPath: "/repos/app",
      fetchRisk,
      onResult,
      adaptiveHost: fakeAdaptiveHost(),
      focusHost,
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(onResult).toHaveBeenCalledTimes(1);

    focusHost.emitFocus();
    await vi.advanceTimersByTimeAsync(COLLISION_DEBOUNCE_MS);
    expect(fetchRisk).toHaveBeenCalledTimes(2);

    controller.dispose();
    resolveSecond?.(emptyRisk());
    await vi.advanceTimersByTimeAsync(0);
    expect(onResult).toHaveBeenCalledTimes(1);
  });
});
