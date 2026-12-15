/**
 * Unit tests for Best-of-N fan-out orchestration, reload reattachment,
 * verification, promotion, and cancellation in `maviStore`.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BestOfNRaceView, ComparisonMatrix } from "../campaigns/client";
import type { MaviSummary } from "./types";

const host = vi.hoisted(() => ({
  live: [] as MaviSummary[],
  races: [] as BestOfNRaceView[],
  startRace: vi.fn(),
  listRaces: vi.fn(),
  compareRace: vi.fn(),
  verifyCandidate: vi.fn(),
  promoteWinner: vi.fn(),
  cancelRace: vi.fn(),
}));

vi.mock("./client", () => ({
  MAVI_MODES: [],
  onMaviEvents: async () => () => {},
  onMaviStatus: async () => () => {},
  maviClient: {
    list: vi.fn(async () => host.live),
    start: vi.fn(),
    events: vi.fn(async (id: string) => ({
      entries: [],
      summary: host.live.find((s) => s.id === id) ?? summary(id),
    })),
    send: vi.fn(async () => 1),
    answer: vi.fn(async () => {}),
    setMode: vi.fn(async () => summary("s1")),
    interrupt: vi.fn(async () => {}),
    stop: vi.fn(async () => {}),
  },
}));

vi.mock("../campaigns/client", () => ({
  listBestOfNRaces: (...args: unknown[]) => host.listRaces(...args),
  startBestOfNRace: (...args: unknown[]) => host.startRace(...args),
  compareBestOfNRace: (...args: unknown[]) => host.compareRace(...args),
  verifyBestOfNCandidate: (...args: unknown[]) => host.verifyCandidate(...args),
  promoteBestOfNWinner: (...args: unknown[]) => host.promoteWinner(...args),
  cancelBestOfNRace: (...args: unknown[]) => host.cancelRace(...args),
}));

vi.mock("./childTabs.svelte", () => ({
  childTabs: { forget: () => {} },
  closeThreadChildren: vi.fn(async () => ({ closed: 0, skippedProtected: 0 })),
}));

function summary(id: string, extra: Partial<MaviSummary> = {}): MaviSummary {
  return {
    id,
    backend: "claude",
    target: { kind: "local", root: "/repo/.worktrees/cand" },
    mode: "ask",
    model: null,
    phase: "working",
    conversation_id: null,
    pending: 0,
    turns: 0,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 100,
    last_activity_ms: 100,
    exit: null,
    exit_ok: true,
    last_turn: null,
    ...extra,
  };
}

function makeRace(overrides: Partial<BestOfNRaceView> = {}): BestOfNRaceView {
  return {
    id: "race-1",
    repo_path: "/repo",
    title: "Refactor auth",
    prompt: "Refactor auth cleanly",
    base_branch: "main",
    status: "running",
    winner_id: null,
    created_at_ms: 1000,
    updated_at_ms: 1000,
    candidates: [
      {
        id: "cand-1",
        label: "Claude Sonnet",
        provider: "claude",
        model: "sonnet",
        worktree_path: "/repo/.worktrees/cand-1",
        branch: "best-of-n/race-1/cand-1",
        status: "running",
        ci_passed: null,
        ci_summary: "Not verified yet",
        files_changed: 0,
        insertions: 0,
        deletions: 0,
        duration_ms: 0,
        cost_usd: 0,
        session_id: "mavi-1",
        thread_key: "key-1",
      },
      {
        id: "cand-2",
        label: "Codex",
        provider: "codex",
        model: "o3",
        worktree_path: "/repo/.worktrees/cand-2",
        branch: "best-of-n/race-1/cand-2",
        status: "running",
        ci_passed: null,
        ci_summary: "Not verified yet",
        files_changed: 0,
        insertions: 0,
        deletions: 0,
        duration_ms: 0,
        cost_usd: 0,
        session_id: "mavi-2",
        thread_key: "key-2",
      },
    ],
    ...overrides,
  };
}

function makeMatrix(raceId: string): ComparisonMatrix {
  return {
    race_id: raceId,
    recommended_winner_id: "cand-1",
    rows: [
      {
        rank: 1,
        candidate_id: "cand-1",
        label: "Claude Sonnet",
        provider: "claude",
        model: "sonnet",
        branch: "best-of-n/race-1/cand-1",
        status: "completed",
        ci_passed: true,
        ci_summary: "Passed",
        files_changed: 2,
        insertions: 30,
        deletions: 5,
        duration_ms: 12000,
        cost_usd: 0.08,
        score: 94.5,
      },
      {
        rank: 2,
        candidate_id: "cand-2",
        label: "Codex",
        provider: "codex",
        model: "o3",
        branch: "best-of-n/race-1/cand-2",
        status: "completed",
        ci_passed: false,
        ci_summary: "1 test failed",
        files_changed: 4,
        insertions: 60,
        deletions: 10,
        duration_ms: 18000,
        cost_usd: 0.12,
        score: 52.0,
      },
    ],
  };
}

class MemoryStorage {
  map = new Map<string, string>();
  getItem(key: string) {
    return this.map.get(key) ?? null;
  }
  setItem(key: string, value: string) {
    this.map.set(key, value);
  }
  removeItem(key: string) {
    this.map.delete(key);
  }
}

describe("maviStore Best-of-N fan-out and compare orchestration", () => {
  beforeEach(() => {
    vi.resetModules();
    host.live = [];
    host.races = [];
    host.startRace.mockReset();
    host.listRaces.mockReset();
    host.compareRace.mockReset();
    host.verifyCandidate.mockReset();
    host.promoteWinner.mockReset();
    host.cancelRace.mockReset();
    vi.stubGlobal("localStorage", new MemoryStorage());
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("starts a race, attaches candidate threads, and opens split panes", async () => {
    const race = makeRace();
    host.live = [
      summary("mavi-1", { target: { kind: "local", root: "/repo/.worktrees/cand-1" } }),
      summary("mavi-2", { backend: "codex", target: { kind: "local", root: "/repo/.worktrees/cand-2" } }),
    ];
    host.startRace.mockResolvedValue(race);

    const { maviStore } = await import("./store.svelte");
    await maviStore.init();

    const { race: started, keys } = await maviStore.startRace({
      repoPath: "/repo",
      title: "Refactor auth",
      prompt: "Refactor auth cleanly",
      mode: "edit",
      candidates: [
        { label: "Claude Sonnet", provider: "claude", model: "sonnet" },
        { label: "Codex", provider: "codex", model: "o3" },
      ],
    });

    expect(started.id).toBe("race-1");
    expect(keys).toEqual(["key-1", "key-2"]);
    expect(maviStore.races).toHaveLength(1);
    expect(maviStore.records).toHaveLength(2);
    expect(maviStore.records.every((r) => r.raceId === "race-1")).toBe(true);
    expect(maviStore.panes.map((p) => p.key)).toEqual(["key-1", "key-2"]);
  });

  it("reattaches persisted races and candidate threads on loadRaces after reload", async () => {
    const race = makeRace();
    host.live = [
      summary("mavi-1", { target: { kind: "local", root: "/repo/.worktrees/cand-1" } }),
    ];
    host.listRaces.mockResolvedValue([race]);

    const { maviStore } = await import("./store.svelte");
    await maviStore.init();
    await maviStore.loadRaces("/repo");

    expect(maviStore.raceFor("race-1")?.title).toBe("Refactor auth");
    expect(maviStore.record("key-1")?.sessionId).toBe("mavi-1");
    expect(maviStore.record("key-2")?.raceId).toBe("race-1");
    expect(maviStore.record("key-2")?.candidateId).toBe("cand-2");
  });

  it("verifies, compares, promotes winner, and cancels a race cleanly", async () => {
    const race = makeRace();
    const verifiedRace = makeRace({
      candidates: race.candidates.map((c) =>
        c.id === "cand-1" ? { ...c, status: "completed", ci_passed: true, ci_summary: "Passed" } : c,
      ),
    });
    const promotedRace = makeRace({
      status: "promoted",
      winner_id: "cand-1",
      candidates: verifiedRace.candidates.map((c) =>
        c.id === "cand-1" ? { ...c, status: "promoted" } : { ...c, status: "retired" },
      ),
    });
    const cancelledRace = makeRace({
      id: "race-2",
      status: "cancelled",
    });

    host.startRace.mockResolvedValue(race);
    host.verifyCandidate.mockResolvedValue(makeMatrix("race-1"));
    host.compareRace.mockResolvedValue(makeMatrix("race-1"));
    host.promoteWinner.mockResolvedValue(promotedRace);
    host.cancelRace.mockResolvedValue(cancelledRace);

    const { maviStore } = await import("./store.svelte");
    await maviStore.init();
    await maviStore.startRace({
      repoPath: "/repo",
      title: "Refactor auth",
      prompt: "Refactor auth cleanly",
      mode: "ask",
      candidates: [
        { label: "Claude Sonnet", provider: "claude", model: "sonnet" },
        { label: "Codex", provider: "codex", model: "o3" },
      ],
    });

    maviStore.openCompareDrawer("race-1");
    expect(maviStore.activeCompareRaceId).toBe("race-1");

    await maviStore.verifyRaceCandidate("race-1", "cand-1");
    expect(host.verifyCandidate).toHaveBeenCalledWith("race-1", "cand-1");
    expect(maviStore.raceMatrices["race-1"]?.recommended_winner_id).toBe("cand-1");

    await maviStore.promoteRaceWinner("/repo", "race-1", "cand-1", { squash: true, requireCiPass: true });
    expect(host.promoteWinner).toHaveBeenCalledWith("/repo", "race-1", "cand-1", {
      squash: true,
      requireCiPass: true,
    });
    expect(maviStore.raceFor("race-1")?.status).toBe("promoted");
    expect(maviStore.record("key-1")?.sessionId).toBeNull();
    expect(maviStore.record("key-2")?.sessionId).toBeNull();

    await maviStore.cancelRace("/repo", "race-2");
    expect(host.cancelRace).toHaveBeenCalledWith("/repo", "race-2");
    expect(maviStore.raceFor("race-2")?.status).toBe("cancelled");
  });
});
