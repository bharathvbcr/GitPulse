import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { diagnostics } from "../diagnostics/diagnostics";
import { createRepoPanelCache } from "../panels/repoPanelCache";
import { createPulseStore, DEFAULT_PULSE_WINDOW } from "./pulseStore";
import type { DoraReport, KnowledgeReport, PulseReport } from "./types";

function createMockReport(overrides: Partial<PulseReport> = {}): PulseReport {
  return {
    commits: [],
    top_files_by_churn: [],
    extensions: [],
    has_mailmap: false,
    total_commits_scanned: 0,
    truncated: false,
    payload_truncated: false,
    payload_truncation_reason: null,
    duration_ms: 12,
    ...overrides,
  };
}

describe("pulseStore", () => {
  it("initializes with empty state", () => {
    const store = createPulseStore();
    let state!: ReturnType<typeof createPulseStore> extends {
      subscribe: (fn: (v: infer T) => void) => unknown;
    }
      ? T
      : never;
    store.subscribe((s) => (state = s))();
    expect(state.report).toBeNull();
    expect(state.loading).toBe(false);
    expect(state.error).toBeNull();
    expect(state.maxCommits).toBe(DEFAULT_PULSE_WINDOW);
  });

  it("loads report and updates state", async () => {
    const mockReport = createMockReport({ total_commits_scanned: 42 });
    const fetchReport = vi.fn().mockResolvedValue(mockReport);
    const store = createPulseStore({ fetchReport });

    let state!: ReturnType<typeof createPulseStore> extends {
      subscribe: (fn: (v: infer T) => void) => unknown;
    }
      ? T
      : never;
    const unsub = store.subscribe((s) => (state = s));

    await store.load("/path/to/repo", 1000);

    expect(fetchReport).toHaveBeenCalledWith("/path/to/repo", 1000);
    expect(state.loading).toBe(false);
    expect(state.error).toBeNull();
    expect(state.report).toEqual(mockReport);

    unsub();
  });

  it("hydrates from cache synchronously before fetching", async () => {
    const cachedReport = createMockReport({ total_commits_scanned: 10 });
    const freshReport = createMockReport({ total_commits_scanned: 20 });
    const cache = createRepoPanelCache<PulseReport>();
    cache.set("/path/to/repo", cachedReport);

    let resolveFetch: (r: PulseReport) => void;
    const fetchPromise = new Promise<PulseReport>((resolve) => {
      resolveFetch = resolve;
    });
    const fetchReport = vi.fn().mockReturnValue(fetchPromise);

    const store = createPulseStore({ fetchReport, cache });

    const emitted: (ReturnType<typeof createPulseStore> extends {
      subscribe: (fn: (v: infer T) => void) => unknown;
    }
      ? T
      : never)[] = [];
    const unsub = store.subscribe((s) => emitted.push(s));

    const loadPromise = store.load("/path/to/repo");

    // First emission after load call should have cached report with loading=true
    const loadingState = emitted[emitted.length - 1];
    expect(loadingState.loading).toBe(true);
    expect(loadingState.report).toEqual(cachedReport);

    resolveFetch!(freshReport);
    await loadPromise;

    const finalState = emitted[emitted.length - 1];
    expect(finalState.loading).toBe(false);
    expect(finalState.report).toEqual(freshReport);

    unsub();
  });

  it("drops stale responses when repository switches in-flight", async () => {
    let resolveFirst: (r: PulseReport) => void;
    const firstPromise = new Promise<PulseReport>((resolve) => {
      resolveFirst = resolve;
    });

    const secondReport = createMockReport({ total_commits_scanned: 99 });
    const fetchReport = vi.fn().mockImplementation((path: string) => {
      if (path === "/first") return firstPromise;
      return Promise.resolve(secondReport);
    });

    const store = createPulseStore({ fetchReport });
    let state!: ReturnType<typeof createPulseStore> extends {
      subscribe: (fn: (v: infer T) => void) => unknown;
    }
      ? T
      : never;
    const unsub = store.subscribe((s) => (state = s));

    const p1 = store.load("/first");
    const p2 = store.load("/second");

    await p2;
    expect(state.report).toEqual(secondReport);
    expect(state.currentRepoPath).toBe("/second");

    // Now resolve first promise late:
    const firstReport = createMockReport({ total_commits_scanned: 1 });
    resolveFirst!(firstReport);
    await p1;

    // Must NOT overwrite with first report:
    expect(state.report).toEqual(secondReport);
    expect(state.currentRepoPath).toBe("/second");

    unsub();
  });

  it("does not keep the previous repo's report while a new repo loads", async () => {
    const firstReport = createMockReport({ total_commits_scanned: 1 });
    let resolveSecond: (r: PulseReport) => void;
    const secondPromise = new Promise<PulseReport>((resolve) => {
      resolveSecond = resolve;
    });
    const fetchReport = vi.fn().mockImplementation((path: string) => {
      if (path === "/first") return Promise.resolve(firstReport);
      return secondPromise;
    });
    const store = createPulseStore({ fetchReport });
    let state!: ReturnType<typeof createPulseStore> extends {
      subscribe: (fn: (v: infer T) => void) => unknown;
    }
      ? T
      : never;
    const unsub = store.subscribe((s) => (state = s));

    await store.load("/first");
    expect(state.report).toEqual(firstReport);

    const pending = store.load("/second");
    expect(state.currentRepoPath).toBe("/second");
    expect(state.loading).toBe(true);
    expect(state.report).toBeNull();

    resolveSecond!(createMockReport({ total_commits_scanned: 99 }));
    await pending;
    expect(state.report?.total_commits_scanned).toBe(99);
    unsub();
  });

  it("reset cancels an in-flight fetch so it cannot write after teardown", async () => {
    let resolveFetch: (r: PulseReport) => void;
    const fetchPromise = new Promise<PulseReport>((resolve) => {
      resolveFetch = resolve;
    });
    const fetchReport = vi.fn().mockReturnValue(fetchPromise);
    const store = createPulseStore({ fetchReport });
    let state!: ReturnType<typeof createPulseStore> extends {
      subscribe: (fn: (v: infer T) => void) => unknown;
    }
      ? T
      : never;
    const unsub = store.subscribe((s) => (state = s));

    const pending = store.load("/path/to/repo");
    store.reset();
    expect(state.report).toBeNull();
    expect(state.currentRepoPath).toBeNull();

    resolveFetch!(createMockReport({ total_commits_scanned: 7 }));
    await pending;
    expect(state.report).toBeNull();
    expect(state.currentRepoPath).toBeNull();
    unsub();
  });

  it("captures fetch errors without crashing", async () => {
    const fetchReport = vi.fn().mockRejectedValue(new Error("Git log failed"));
    const store = createPulseStore({ fetchReport });

    let state!: ReturnType<typeof createPulseStore> extends {
      subscribe: (fn: (v: infer T) => void) => unknown;
    }
      ? T
      : never;
    const unsub = store.subscribe((s) => (state = s));

    await store.load("/bad/path");

    expect(state.loading).toBe(false);
    expect(state.error).toContain("Git log failed");

    unsub();
  });

  it("loads knowledge report and dora report", async () => {
    const mockKnowledge = {
      scanned_files: 10,
      candidate_files: 15,
      scanned_lines: 500,
      bus_factor: 2,
      primary_authors: [],
      orphaned_files: [],
      age_distribution: {
        fresh_lines: 100,
        recent_lines: 100,
        maturing_lines: 100,
        legacy_lines: 100,
        ancient_lines: 100,
        total_lines: 500,
      },
      half_life_days: 90,
      truncated: false,
      duration_ms: 15,
      areas: [],
      areas_total: 0,
      churn_window_capped: false,
      churn_unavailable: false,
      submodules_skipped: 0,
    };
    const mockDora = {
      deploy_frequency_per_week: 2.5,
      deploy_rating: "High",
      total_releases: 12,
      median_lead_time_hours: 4.5,
      lead_time_rating: "Elite",
      change_failure_rate_pct: 5.0,
      is_cfr_approximation: true,
      cfr_sample_commits: 160,
      commit_scan_truncated: false,
      commit_scan_window_commits: null,
      mttr_hours: 2.0,
      is_mttr_approximation: true,
      window_days: 90,
    };

    const fetchReport = vi.fn().mockResolvedValue(createMockReport());
    const fetchKnowledge = vi.fn().mockResolvedValue(mockKnowledge);
    const fetchDora = vi.fn().mockResolvedValue(mockDora);
    const store = createPulseStore({ fetchReport, fetchKnowledge, fetchDora });

    let state!: ReturnType<typeof createPulseStore> extends {
      subscribe: (fn: (v: infer T) => void) => unknown;
    }
      ? T
      : never;
    store.subscribe((s) => (state = s));

    await store.load("/path/to/repo");
    await store.loadKnowledge();
    await store.loadDora();

    expect(state.knowledge).toEqual(mockKnowledge);
    expect(state.dora).toEqual(mockDora);
  });
});

/**
 * Secondary Pulse sources used to swallow their errors outright, so a blame
 * walk or a tag walk that failed rendered as a repository with a bus factor of
 * zero and no releases. Each failure must now be both visible in state and
 * recorded under `pulse` in the diagnostics ring the Diagnostics modal reads.
 */
describe("pulseStore failure reporting", () => {
  const ok = () => Promise.resolve(createMockReport());

  it("records a primary walk failure and surfaces it as the banner text", async () => {
    diagnostics.clear();
    const store = createPulseStore({
      fetchReport: () => Promise.reject(new Error("backend task panicked")),
      cache: createRepoPanelCache(),
    });

    await store.load("/repo");

    expect(get(store).error).toContain("backend task panicked");
    const entries = get(diagnostics).filter((e) => e.source === "pulse");
    expect(entries.length).toBeGreaterThan(0);
    expect(entries.some((e) => e.message.includes("backend task panicked"))).toBe(true);
  });

  it("keeps a failed blame scan distinct from an empty one", async () => {
    diagnostics.clear();
    const store = createPulseStore({
      fetchReport: ok,
      fetchKnowledge: () => Promise.reject(new Error("blame timed out")),
      fetchDora: () => Promise.reject(new Error("no such ref")),
      fetchSnapshots: () => Promise.resolve([]),
      cache: createRepoPanelCache(),
    });

    await store.load("/repo");
    await store.loadKnowledge();
    await store.loadDora();

    const state = get(store);
    // The primary report succeeded, so the page is not blanked...
    expect(state.error).toBeNull();
    expect(state.report).not.toBeNull();
    // ...but neither secondary failure is allowed to read as "no data".
    expect(state.knowledge).toBeNull();
    expect(state.knowledgeError).toContain("blame timed out");
    expect(state.dora).toBeNull();
    expect(state.doraError).toContain("no such ref");
    expect(get(diagnostics).filter((e) => e.source === "pulse").length).toBeGreaterThanOrEqual(2);
  });

  it("clears a stale failure once the source succeeds", async () => {
    diagnostics.clear();
    let fail = true;
    const store = createPulseStore({
      fetchReport: ok,
      fetchKnowledge: () =>
        fail
          ? Promise.reject(new Error("transient"))
          : Promise.resolve({
              scanned_files: 1,
              candidate_files: 1,
              scanned_lines: 10,
              bus_factor: 1,
              primary_authors: [],
              orphaned_files: [],
              age_distribution: {
                fresh_lines: 10,
                recent_lines: 0,
                maturing_lines: 0,
                legacy_lines: 0,
                ancient_lines: 0,
                total_lines: 10,
              },
              half_life_days: 1,
              truncated: false,
              duration_ms: 1,
              areas: [],
              areas_total: 0,
              churn_window_capped: false,
              churn_unavailable: false,
              submodules_skipped: 0,
            }),
      cache: createRepoPanelCache(),
    });

    await store.load("/repo");
    await store.loadKnowledge();
    expect(get(store).knowledgeError).toContain("transient");

    fail = false;
    await store.loadKnowledge();
    expect(get(store).knowledgeError).toBeNull();
    expect(get(store).knowledge).not.toBeNull();
  });

  describe("a failed refresh after a success", () => {
    const knowledgeValue = { bus_factor: 3 } as unknown as KnowledgeReport;
    const doraValue = { deploy_rating: "High" } as unknown as DoraReport;

    function storeThatFailsSecond() {
      let fail = false;
      const store = createPulseStore({
        fetchReport: ok,
        fetchKnowledge: () =>
          fail ? Promise.reject(new Error("blame timed out")) : Promise.resolve(knowledgeValue),
        fetchDora: () =>
          fail ? Promise.reject(new Error("no such ref")) : Promise.resolve(doraValue),
        fetchSnapshots: () => Promise.resolve([]),
        cache: createRepoPanelCache(),
      });
      return { store, failFromNow: () => (fail = true) };
    }

    it("keeps the previous value and its timestamp, and records the error", async () => {
      diagnostics.clear();
      const { store, failFromNow } = storeThatFailsSecond();
      await store.load("/repo");
      await store.loadKnowledge();
      await store.loadDora();
      const first = get(store);
      expect(first.knowledgeMeasuredAt).toEqual(expect.any(Number));
      expect(first.doraMeasuredAt).toEqual(expect.any(Number));

      failFromNow();
      await store.loadKnowledge();
      await store.loadDora();

      const state = get(store);
      expect(state.knowledge).toBe(knowledgeValue);
      expect(state.knowledgeMeasuredAt).toBe(first.knowledgeMeasuredAt);
      expect(state.knowledgeError).toContain("blame timed out");
      expect(state.dora).toBe(doraValue);
      expect(state.doraMeasuredAt).toBe(first.doraMeasuredAt);
      expect(state.doraError).toContain("no such ref");
    });

    it("never stamps a value that did not arrive", async () => {
      const store = createPulseStore({
        fetchReport: ok,
        fetchKnowledge: () => Promise.reject(new Error("blame timed out")),
        fetchDora: () => Promise.reject(new Error("no such ref")),
        fetchSnapshots: () => Promise.resolve([]),
        cache: createRepoPanelCache(),
      });
      await store.load("/repo");
      await store.loadKnowledge();
      await store.loadDora();
      expect(get(store).knowledgeMeasuredAt).toBeNull();
      expect(get(store).doraMeasuredAt).toBeNull();
    });

    it("drops the timestamps together with the values when the repository changes", async () => {
      // repo-b's secondary scans never answer, so nothing but the reset can
      // explain an empty value there.
      const pending = new Promise<never>(() => {});
      const store = createPulseStore({
        fetchReport: ok,
        fetchKnowledge: (path) => (path === "/repo-a" ? Promise.resolve(knowledgeValue) : pending),
        fetchDora: (path) => (path === "/repo-a" ? Promise.resolve(doraValue) : pending),
        fetchSnapshots: () => Promise.resolve([]),
        cache: createRepoPanelCache(),
      });
      await store.load("/repo-a");
      await store.loadKnowledge();
      await store.loadDora();
      expect(get(store).knowledgeMeasuredAt).not.toBeNull();

      await store.load("/repo-b");
      const state = get(store);
      expect(state.knowledge).toBeNull();
      expect(state.knowledgeMeasuredAt).toBeNull();
      expect(state.doraMeasuredAt).toBeNull();
    });
  });
});
