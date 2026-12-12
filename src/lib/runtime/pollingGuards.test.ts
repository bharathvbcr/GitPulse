import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createAdaptiveTimer, type AdaptiveHost } from "./adaptiveTimer";

const here = dirname(fileURLToPath(import.meta.url));
const libRoot = join(here, "..");

function createFocusChurnHost() {
  const listeners = new Map<string, Set<() => void>>();
  let hidden = false;
  const host: AdaptiveHost = {
    setTimeout: (handler, ms) => globalThis.setTimeout(handler, ms),
    clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
    addEventListener: (type, listener) => {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type)!.add(listener);
    },
    removeEventListener: (type, listener) => {
      listeners.get(type)?.delete(listener);
    },
    isHidden: () => hidden,
  };
  const emit = (type: string) => {
    for (const listener of [...(listeners.get(type) ?? [])]) listener();
  };
  const churnFocus = (cycles = 3) => {
    for (let i = 0; i < cycles; i += 1) {
      hidden = true;
      emit("visibilitychange");
      emit("blur");
      hidden = false;
      emit("visibilitychange");
      emit("focus");
    }
  };
  return { host, churnFocus };
}

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (cause: unknown) => void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (cause: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

afterEach(() => {
  vi.useRealTimers();
});

describe("per-caller single-flight guards and sequence tokens", () => {
  it("before-and-after harness: unguarded adaptive timer loops stack concurrent IPC calls while guarded loops cap at 1", async () => {
    vi.useFakeTimers();

    // Before: unguarded callback spawns a new in-flight call on every tick and focus return.
    const unguardedHost = createFocusChurnHost();
    let unguardedActive = 0;
    let unguardedMax = 0;
    const unguardedPending: Array<Deferred<void>> = [];
    const unguardedInvoke = () => {
      unguardedActive += 1;
      unguardedMax = Math.max(unguardedMax, unguardedActive);
      const d = deferred<void>();
      unguardedPending.push(d);
      return d.promise.finally(() => {
        unguardedActive -= 1;
      });
    };
    const stopUnguarded = createAdaptiveTimer(() => void unguardedInvoke(), 5_000, unguardedHost.host, {
      readLag: () => 0,
    });
    void unguardedInvoke();
    await vi.advanceTimersByTimeAsync(15_000);
    unguardedHost.churnFocus(3);
    expect(unguardedMax).toBeGreaterThan(1);
    stopUnguarded();
    for (const d of unguardedPending) d.resolve();
    await vi.advanceTimersByTimeAsync(0);

    // After: guarded callback keeps concurrent invokes at 1 across ticks and focus churn.
    const guardedHost = createFocusChurnHost();
    let guardedActive = 0;
    let guardedMax = 0;
    const guardedPending: Array<Deferred<string>> = [];
    let latestState: string | null = null;
    let inFlight = false;
    let seq = 0;
    const guardedPoll = () => {
      if (inFlight) return;
      inFlight = true;
      const token = ++seq;
      guardedActive += 1;
      guardedMax = Math.max(guardedMax, guardedActive);
      const d = deferred<string>();
      guardedPending.push(d);
      void d.promise
        .then((value) => {
          if (token === seq) latestState = value;
        })
        .finally(() => {
          guardedActive -= 1;
          if (token === seq) inFlight = false;
        });
    };
    const stopGuarded = createAdaptiveTimer(guardedPoll, 5_000, guardedHost.host, {
      readLag: () => 0,
    });
    guardedPoll();
    await vi.advanceTimersByTimeAsync(15_000);
    guardedHost.churnFocus(3);
    expect(guardedMax).toBe(1);
    expect(guardedPending).toHaveLength(1);

    guardedPending[0].resolve("fresh-1");
    await vi.advanceTimersByTimeAsync(0);
    expect(latestState).toBe("fresh-1");
    expect(inFlight).toBe(false);

    // Once settled, the next tick starts a fresh request.
    await vi.advanceTimersByTimeAsync(5_000);
    expect(guardedPending).toHaveLength(2);
    expect(guardedMax).toBe(1);
    stopGuarded();
    guardedPending[1].resolve("fresh-2");
    await vi.advanceTimersByTimeAsync(0);
  });

  it("TerminalPanel split peers: coordinates immediate load, 1.5s setTimeout, and 30s adaptive timer to at most 1 in-flight call", async () => {
    vi.useFakeTimers();
    const { host, churnFocus } = createFocusChurnHost();
    const pending: Array<Deferred<string[]>> = [];
    let peers: string[] = [];
    let cancelled = false;
    let inFlight = false;
    let seq = 0;

    const load = () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      const token = ++seq;
      const d = deferred<string[]>();
      pending.push(d);
      void d.promise
        .then(
          (result) => {
            if (cancelled || token !== seq) return;
            peers = result;
          },
          () => {
            if (cancelled || token !== seq) return;
            peers = [];
          },
        )
        .finally(() => {
          if (token === seq) inFlight = false;
        });
    };

    const soon = setTimeout(load, 1_500);
    const stopEvery = createAdaptiveTimer(() => void load(), 30_000, host, { readLag: () => 0 });
    void load();

    // Immediate load is in flight when the 1.5s timeout, focus churn, and 30s timer fire.
    await vi.advanceTimersByTimeAsync(31_500);
    churnFocus(2);
    expect(pending).toHaveLength(1);

    // Cleanup invalidates the in-flight response.
    cancelled = true;
    seq += 1;
    clearTimeout(soon);
    stopEvery();

    pending[0].resolve(["stale-peer"]);
    await vi.advanceTimersByTimeAsync(0);
    expect(peers).toEqual([]);
  });

  it("HostLoadLeases: post-park chaining waits for an active pre-park refresh and ignores its stale response", async () => {
    const reads: Array<Deferred<string>> = [];
    let leasesState: string | null = "initial";
    let seq = 0;
    let activeRefresh: Promise<void> | null = null;
    const destroyed = false;

    const refresh = (): Promise<void> => {
      if (destroyed) return Promise.resolve();
      if (activeRefresh) return activeRefresh;
      const token = ++seq;
      const flight = (async () => {
        const d = deferred<string>();
        reads.push(d);
        const next = await d.promise;
        if (destroyed || token !== seq) return;
        leasesState = next;
      })().finally(() => {
        if (activeRefresh === flight) activeRefresh = null;
      });
      activeRefresh = flight;
      return flight;
    };

    const park = async () => {
      seq += 1;
      const pending = activeRefresh;
      if (pending) {
        await pending.catch(() => undefined);
      }
      if (!destroyed) void refresh();
    };

    // Start a slow periodic refresh before Park.
    void refresh();
    expect(reads).toHaveLength(1);

    // Overlapping periodic tick joins the active refresh rather than spawning another.
    void refresh();
    expect(reads).toHaveLength(1);

    // User clicks Park while pre-park refresh is still pending.
    const parkPromise = park();
    expect(reads).toHaveLength(1);

    // Pre-park refresh resolves with stale pre-park data: must be ignored and trigger post-park read.
    reads[0].resolve("stale-pre-park");
    await parkPromise;
    expect(leasesState).toBe("initial");
    expect(reads).toHaveLength(2);

    // Post-park refresh resolves with updated state.
    reads[1].resolve("fresh-post-park");
    await activeRefresh;
    expect(leasesState).toBe("fresh-post-park");
  });

  it("TaskVerification: manual Verify refresh supersedes an older in-flight background poll", async () => {
    const reads: Array<Deferred<string>> = [];
    let verification: string | null = "running";
    let inFlight = false;
    let seq = 0;

    const refresh = async (force = false) => {
      if (!force && inFlight) return;
      inFlight = true;
      const token = ++seq;
      const d = deferred<string>();
      reads.push(d);
      try {
        const next = await d.promise;
        if (token === seq) verification = next;
      } finally {
        if (token === seq) inFlight = false;
      }
    };

    // Background poll starts; another background tick skips.
    const bgPoll = refresh(false);
    void refresh(false);
    expect(reads).toHaveLength(1);

    // Manual Verify forces a fresh read that completes before the stale poll settles.
    const manualRefresh = refresh(true);
    expect(reads).toHaveLength(2);
    reads[1].resolve("passed-new");
    await manualRefresh;
    expect(verification).toBe("passed-new");
    expect(inFlight).toBe(false);

    // Older background poll settles late: must not overwrite newer state.
    reads[0].resolve("running-stale");
    await bgPoll;
    expect(verification).toBe("passed-new");
  });

  it("AwakeSettings: refreshStatusAndApps skips while loading or already refreshing and ignores stale settlements", async () => {
    const statusReads: Array<Deferred<string>> = [];
    let snapshot = "initial";
    let loading = false;
    let refreshingStatus = false;
    let statusSeq = 0;

    const refreshAll = async () => {
      if (loading) return;
      loading = true;
      const token = ++statusSeq;
      const d = deferred<string>();
      statusReads.push(d);
      try {
        const next = await d.promise;
        if (token === statusSeq) snapshot = next;
      } finally {
        loading = false;
      }
    };

    const refreshStatusAndApps = async () => {
      if (loading || refreshingStatus) return;
      refreshingStatus = true;
      const token = ++statusSeq;
      const d = deferred<string>();
      statusReads.push(d);
      try {
        const next = await d.promise;
        if (token === statusSeq) snapshot = next;
      } finally {
        refreshingStatus = false;
      }
    };

    // Periodic poll starts; overlapping poll is skipped.
    const poll = refreshStatusAndApps();
    void refreshStatusAndApps();
    expect(statusReads).toHaveLength(1);

    // Manual refreshAll runs while poll is pending; another poll during loading is skipped.
    const manual = refreshAll();
    void refreshStatusAndApps();
    expect(statusReads).toHaveLength(2);

    // Manual refreshAll finishes first with newest snapshot.
    statusReads[1].resolve("manual-newest");
    await manual;
    expect(snapshot).toBe("manual-newest");

    // Older poll settles late: ignored, and refreshingStatus resets cleanly.
    statusReads[0].resolve("poll-stale");
    await poll;
    expect(snapshot).toBe("manual-newest");
    expect(refreshingStatus).toBe(false);
  });

  it("verifies all six production callers implement the single-flight and sequence token guards", () => {
    const terminalPanel = readFileSync(join(libRoot, "components/TerminalPanel.svelte"), "utf8");
    const hostLoadLeases = readFileSync(join(libRoot, "components/health/HostLoadLeases.svelte"), "utf8");
    const hostLoadStore = readFileSync(join(libRoot, "stores/hostLoadStore.ts"), "utf8");
    const hostRelief = readFileSync(join(libRoot, "health/hostRelief.ts"), "utf8");
    const taskVerification = readFileSync(join(libRoot, "components/TaskVerification.svelte"), "utf8");
    const awakeSettings = readFileSync(join(libRoot, "components/AwakeSettings.svelte"), "utf8");

    // TerminalPanel: both split peers and collision risk effects guard with inFlight + seq.
    expect(terminalPanel.match(/if \(cancelled \|\| inFlight\) return;/g)?.length).toBeGreaterThanOrEqual(2);
    expect(terminalPanel.match(/const token = \+\+seq;/g)?.length).toBeGreaterThanOrEqual(2);

    // hostLoadStore: single-flight keyed by queueOnly for loadLeaseStatus and single-flight for loadIdleReport.
    expect(hostLoadStore).toContain("loadingLeaseStatus");
    expect(hostLoadStore).toContain('const key = queueOnly ? "queueOnly" : "full";');
    expect(hostLoadStore).toContain("loadingIdleReport");

    // HostLoadLeases: seq check + activeRefresh post-park chaining.
    expect(hostLoadLeases).toContain("let activeRefresh: Promise<void> | null = null;");
    expect(hostLoadLeases).toContain("const token = ++seq;");
    expect(hostLoadLeases).toContain("await pending.catch(() => undefined);");

    // hostRelief: inFlight + seq inside readable store.
    expect(hostRelief).toContain("if (!live || inFlight) return;");
    expect(hostRelief).toContain("if (live && token === seq)");

    // TaskVerification: inFlight + seq + forced refresh on manual verify.
    expect(taskVerification).toContain("if (!force && inFlight) return;");
    expect(taskVerification).toContain("await refresh(taskId, true);");

    // AwakeSettings: refreshingStatus + loading skip + statusSeq.
    // The platform gate is the host capability (`keep_awake`), not an OS name.
    expect(awakeSettings).toContain("if (!keepAwakeSupported || !isTauri() || loading || refreshingStatus) return;");
    expect(awakeSettings).toContain("const token = ++statusSeq;");
  });
});
