import { describe, expect, it, vi } from "vitest";
import { createSession } from "./projection";
import { createStatusPoller, STATUS_UNAVAILABLE_AFTER_FAILURES } from "./statusPoller";
import type { FileStatus, RepoSession } from "./storeTypes";
import { WATCH_ACTIVE, watchFailed } from "./watchState";
import type { CadenceDecision } from "../runtime/loadCadence";

function harness(options: {
  session?: RepoSession;
  hidden?: boolean;
  isMacOS?: boolean;
  invoke?: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
  hydrate?: () => Promise<void>;
  decideCadence?: (input: { baseMs: number; lagMs: number; paused: boolean }) => CadenceDecision;
} = {}) {
  let current: RepoSession | undefined =
    options.session ?? createSession({ id: "t1", path: "/repo/a", pinned: false }, { watch: WATCH_ACTIVE });
  const sessions = new Map<string, RepoSession>();
  if (current) sessions.set(current.id, current);
  const pollRuns = new Map<string, number>();
  let snapshotRun = 1;
  let clock = 1_000_000;

  const acquireWatch = vi.fn(async () => {});
  const hydrate = vi.fn(options.hydrate ?? (async () => {}));

  const poller = createStatusPoller({
    invoke: (options.invoke ?? (async () => [])) as never,
    activeSession: () => current,
    sessionById: (id) => sessions.get(id),
    applyToSession: (id, generation, patchOrFn) => {
      const live = sessions.get(id);
      if (!live || live.generation !== generation) return false;
      const patch = typeof patchOrFn === "function" ? patchOrFn(live) : patchOrFn;
      const next = { ...live, ...patch };
      sessions.set(id, next);
      if (current?.id === id) current = next;
      return true;
    },
    snapshotRunOf: () => snapshotRun,
    getPollRun: (id) => pollRuns.get(id),
    setPollRun: (id, run) => {
      pollRuns.set(id, run);
    },
    deletePollRun: (id) => {
      pollRuns.delete(id);
    },
    notePollApplied: () => {},
    acquireWatch,
    hydrate,
    decideCadence: options.decideCadence,
    isBackground: () => options.hidden ?? false,
    isMacOS: () => options.isMacOS ?? false,
    now: () => clock,
  });

  return {
    poller,
    acquireWatch,
    hydrate,
    getSession: () => current,
    bumpSnapshotRun: () => {
      snapshotRun += 1;
    },
    advanceClock: (ms: number) => {
      clock += ms;
    },
  };
}

describe("createStatusPoller", () => {
  it("delegates degraded-watch sessions to full hydrate instead of status-only poll", async () => {
    const session = createSession({ id: "t1", path: "/repo/a", pinned: false }, { watch: watchFailed("watch unavailable") });
    const invoke = vi.fn(async () => []);
    const h = harness({ session, invoke });

    await h.poller.run();

    expect(h.hydrate).toHaveBeenCalledTimes(1);
    expect(invoke).not.toHaveBeenCalled();
  });

  it("tracks consecutive status poll failures up to threshold and resets on success", async () => {
    let fail = true;
    const statuses: FileStatus[] = [
      { path: "src/a.ts", status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 },
    ];
    const h = harness({
      invoke: async () => {
        if (fail) throw new Error("git status failed");
        return statuses;
      },
    });
    const polledChanges: string[] = [];
    const unsubscribe = h.poller.onPolledChange((repoPath) => {
      polledChanges.push(repoPath);
    });

    for (let i = 1; i < STATUS_UNAVAILABLE_AFTER_FAILURES; i += 1) {
      await h.poller.run();
      expect(h.getSession()?.statusPollFailures).toBe(i);
      expect(h.getSession()?.statusUnavailableSince).toBeNull();
    }

    await h.poller.run();
    expect(h.getSession()?.statusPollFailures).toBe(STATUS_UNAVAILABLE_AFTER_FAILURES);
    expect(h.getSession()?.statusUnavailableSince).not.toBeNull();

    fail = false;
    await h.poller.run();
    expect(h.getSession()?.statusPollFailures).toBe(0);
    expect(h.getSession()?.statusUnavailableSince).toBeNull();
    expect(h.getSession()?.statuses).toEqual(statuses);
    expect(polledChanges).toEqual(["/repo/a"]);
    unsubscribe();
  });

  it("discards a poll whose snapshotRun advanced while cmd_get_status was in flight", async () => {
    let h!: ReturnType<typeof harness>;
    h = harness({
      invoke: async () => {
        h.bumpSnapshotRun();
        return [{ path: "stale.ts", status_code: "M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 }];
      },
    });

    await h.poller.run();
    expect(h.getSession()?.statuses).toEqual([]);
  });

  it("skips polling while hidden or trustRequired", async () => {
    const hiddenInvoke = vi.fn(async () => []);
    const hiddenHarness = harness({ hidden: true, invoke: hiddenInvoke });
    await hiddenHarness.poller.run();
    expect(hiddenInvoke).not.toHaveBeenCalled();

    const untrustedSession = createSession({ id: "t1", path: "/repo/a", pinned: false }, { trustRequired: true });
    const untrustedInvoke = vi.fn(async () => []);
    const untrustedHarness = harness({ session: untrustedSession, invoke: untrustedInvoke });
    await untrustedHarness.poller.run();
    expect(untrustedInvoke).not.toHaveBeenCalled();
  });

  it("backs off progressively on unchanged polls (30 s Linux/Windows cap, 60 s macOS cap) and resets immediately on change or resetBackoff", async () => {
    vi.useFakeTimers();
    try {
      let rows: FileStatus[] = [];
      const observedBases: number[] = [];
      const h = harness({
        isMacOS: false,
        invoke: async () => rows,
        decideCadence: ({ baseMs, paused }) => {
          observedBases.push(baseMs);
          return { run: !paused, delayMs: baseMs, reason: "test cadence" };
        },
      });

      h.poller.ensure();
      expect(observedBases.at(-1)).toBe(6_000);

      // Consecutive unchanged polls step 6 s -> 12 s -> 24 s -> 30 s -> 30 s.
      for (const expectedNext of [12_000, 24_000, 30_000, 30_000]) {
        await h.poller.run();
        h.poller.rearm();
        expect(observedBases.at(-1)).toBe(expectedNext);
      }

      // resetBackoff (e.g. repo-changed / user mutation) resets immediately to 6 s.
      h.poller.resetBackoff();
      expect(observedBases.at(-1)).toBe(6_000);

      // Back off again, then observe a nested unstaged edit: resets to 6 s and notifies listeners.
      await h.poller.run();
      h.poller.rearm();
      expect(observedBases.at(-1)).toBe(12_000);

      const polledPaths: string[] = [];
      h.poller.onPolledChange((_repo, change) => polledPaths.push(...change.paths));
      rows = [
        {
          path: "src/nested/deep/file.ts",
          status_code: "M",
          is_staged: false,
          is_conflicted: false,
          additions: 2,
          deletions: 0,
        },
      ];
      await h.poller.run();
      h.poller.rearm();
      expect(observedBases.at(-1)).toBe(6_000);
      expect(polledPaths).toEqual(["src/nested/deep/file.ts"]);

      h.poller.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("caps idle backoff at 60 s on macOS and never triggers 60 s acquireWatch re-assertions while healthy", async () => {
    vi.useFakeTimers();
    try {
      const observedBases: number[] = [];
      const h = harness({
        isMacOS: true,
        invoke: async () => [],
        decideCadence: ({ baseMs, paused }) => {
          observedBases.push(baseMs);
          return { run: !paused, delayMs: baseMs, reason: "test cadence" };
        },
      });

      h.poller.ensure();
      for (const expectedNext of [12_000, 24_000, 48_000, 60_000, 60_000]) {
        h.advanceClock(70_000);
        await h.poller.run();
        h.poller.rearm();
        expect(observedBases.at(-1)).toBe(expectedNext);
      }

      // Healthy watches are no longer re-asserted every 60 s.
      expect(h.acquireWatch).not.toHaveBeenCalled();

      // Tab switch (resetDuration) resets back to 6 s.
      h.poller.resetDuration();
      h.poller.rearm();
      expect(observedBases.at(-1)).toBe(6_000);

      h.poller.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("resets idle backoff immediately on window focus", async () => {
    vi.useFakeTimers();
    const docListeners = new Map<string, Set<() => void>>();
    const winListeners = new Map<string, Set<() => void>>();
    const origDoc = globalThis.document;
    const origWin = globalThis.window;
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: {
        hidden: false,
        visibilityState: "visible",
        hasFocus: () => true,
        addEventListener: (type: string, fn: () => void) => {
          const set = docListeners.get(type) ?? new Set();
          set.add(fn);
          docListeners.set(type, set);
        },
        removeEventListener: (type: string, fn: () => void) => {
          docListeners.get(type)?.delete(fn);
        },
      },
    });
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: {
        addEventListener: (type: string, fn: () => void) => {
          const set = winListeners.get(type) ?? new Set();
          set.add(fn);
          winListeners.set(type, set);
        },
        removeEventListener: (type: string, fn: () => void) => {
          winListeners.get(type)?.delete(fn);
        },
      },
    });
    try {
      const observedBases: number[] = [];
      const h = harness({
        isMacOS: false,
        invoke: async () => [],
        decideCadence: ({ baseMs, paused }) => {
          observedBases.push(baseMs);
          return { run: !paused, delayMs: baseMs, reason: "test cadence" };
        },
      });
      h.poller.ensure();
      await h.poller.run();
      h.poller.rearm();
      await h.poller.run();
      h.poller.rearm();
      expect(observedBases.at(-1)).toBe(24_000);

      // Dispatch window focus event -> backoff resets to 6 s immediately.
      for (const fn of winListeners.get("focus") ?? []) fn();
      expect(observedBases.at(-1)).toBe(6_000);

      h.poller.stop();
    } finally {
      Object.defineProperty(globalThis, "document", { configurable: true, value: origDoc });
      Object.defineProperty(globalThis, "window", { configurable: true, value: origWin });
      vi.useRealTimers();
    }
  });
});
