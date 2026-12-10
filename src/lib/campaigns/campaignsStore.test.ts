import { describe, expect, it, vi } from "vitest";
import { createCampaignsStore } from "./campaignsStore.svelte";
import type { BestOfNRaceView, CampaignDagView, ReplayBundleExport } from "./client";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeCampaign(repoPath: string, id: string, title = `Campaign ${id}`): CampaignDagView {
  return {
    id,
    repo_path: repoPath,
    title,
    status: "running",
    max_parallel: 2,
    created_at: "2026-12-09T00:00:00Z",
    nodes: [
      {
        id: "impl",
        title: "Implement",
        task_id: null,
        depends_on: [],
        launcher: "claude",
        role: "author",
        status: "running",
        error: null,
      },
    ],
  };
}

function makeRace(repoPath: string, id: string, winnerId: string | null = null): BestOfNRaceView {
  return {
    id,
    repo_path: repoPath,
    title: `Race ${id}`,
    prompt: "Solve task",
    status: winnerId ? "promoted" : "ready_for_selection",
    winner_id: winnerId,
    created_at: "2026-12-09T00:00:00Z",
    candidates: [
      {
        id: "cand-1",
        label: "Claude Sonnet",
        provider: "claude",
        model: "sonnet",
        branch: "race/c1",
        worktree_path: `${repoPath}/.worktrees/c1`,
        status: winnerId === "cand-1" ? "promoted" : "completed",
        ci_passed: true,
        files_changed: 2,
        insertions: 20,
        deletions: 5,
        duration_ms: 1500,
        cost_usd: 0.12,
        score: 0.95,
      },
    ],
  };
}

describe("campaignsStore", () => {
  it("hydrates cold-cache loads, caches revisits with background sync, and deduplicates concurrent refreshes", async () => {
    const firstCampaigns = deferred<CampaignDagView[]>();
    const firstRaces = deferred<BestOfNRaceView[]>();
    const secondCampaigns = deferred<CampaignDagView[]>();
    const secondRaces = deferred<BestOfNRaceView[]>();

    let call = 0;
    const listCampaigns = vi.fn(() => (++call === 1 ? firstCampaigns.promise : secondCampaigns.promise));
    let raceCall = 0;
    const listBestOfNRaces = vi.fn(() => (++raceCall === 1 ? firstRaces.promise : secondRaces.promise));

    const store = createCampaignsStore({ listCampaigns, listBestOfNRaces });

    // Empty / null repo returns a clean fallback without touching IPC.
    expect(store.getSlice(null).repoPath).toBe("");
    await store.refresh(null);
    expect(listCampaigns).not.toHaveBeenCalled();

    // Two simultaneous non-forced refreshes deduplicate into a single IPC pair.
    const p1 = store.refresh("/repo/a");
    const p2 = store.refresh("/repo/a");
    expect(listCampaigns).toHaveBeenCalledTimes(1);
    expect(listBestOfNRaces).toHaveBeenCalledTimes(1);

    const coldSlice = store.getSlice("/repo/a");
    expect(coldSlice.loading).toBe(true);
    expect(coldSlice.loaded).toBe(false);
    expect(coldSlice.syncing).toBe(false);

    firstCampaigns.resolve([makeCampaign("/repo/a", "c1")]);
    firstRaces.resolve([makeRace("/repo/a", "r1")]);
    await Promise.all([p1, p2]);

    const hydrated = store.getSlice("/repo/a");
    expect(hydrated.loaded).toBe(true);
    expect(hydrated.loading).toBe(false);
    expect(hydrated.syncing).toBe(false);
    expect(hydrated.campaigns.map((c) => c.id)).toEqual(["c1"]);
    expect(hydrated.races.map((r) => r.id)).toEqual(["r1"]);

    // Revisit triggers background sync while keeping cached data visible.
    const p3 = store.refresh("/repo/a");
    const revisiting = store.getSlice("/repo/a");
    expect(revisiting.loaded).toBe(true);
    expect(revisiting.loading).toBe(false);
    expect(revisiting.syncing).toBe(true);
    expect(revisiting.campaigns.map((c) => c.id)).toEqual(["c1"]);

    secondCampaigns.resolve([makeCampaign("/repo/a", "c2")]);
    secondRaces.resolve([makeRace("/repo/a", "r2")]);
    await p3;

    const updated = store.getSlice("/repo/a");
    expect(updated.syncing).toBe(false);
    expect(updated.campaigns.map((c) => c.id)).toEqual(["c2"]);
    expect(updated.races.map((r) => r.id)).toEqual(["r2"]);
  });

  it("discards stale out-of-order generation responses and isolates concurrent repositories", async () => {
    const repoAGen1C = deferred<CampaignDagView[]>();
    const repoAGen1R = deferred<BestOfNRaceView[]>();
    const repoAGen2C = deferred<CampaignDagView[]>();
    const repoAGen2R = deferred<BestOfNRaceView[]>();
    const repoBC = deferred<CampaignDagView[]>();
    const repoBR = deferred<BestOfNRaceView[]>();

    let aCalls = 0;
    const listCampaigns = vi.fn((repo: string) => {
      if (repo === "/repo/a") return ++aCalls === 1 ? repoAGen1C.promise : repoAGen2C.promise;
      return repoBC.promise;
    });
    let aRaceCalls = 0;
    const listBestOfNRaces = vi.fn((repo: string) => {
      if (repo === "/repo/a") return ++aRaceCalls === 1 ? repoAGen1R.promise : repoAGen2R.promise;
      return repoBR.promise;
    });

    const store = createCampaignsStore({ listCampaigns, listBestOfNRaces });

    const gen1 = store.refresh("/repo/a");
    const gen2 = store.refresh("/repo/a", { force: true });
    const repoBReq = store.refresh("/repo/b");

    // Newer generation for repo A resolves first.
    repoAGen2C.resolve([makeCampaign("/repo/a", "fresh-a")]);
    repoAGen2R.resolve([]);
    await gen2;

    // Repo B resolves independently.
    repoBC.resolve([makeCampaign("/repo/b", "only-b")]);
    repoBR.resolve([makeRace("/repo/b", "race-b")]);
    await repoBReq;

    // Stale generation 1 for repo A resolves late — must be discarded.
    repoAGen1C.resolve([makeCampaign("/repo/a", "stale-a")]);
    repoAGen1R.resolve([makeRace("/repo/a", "stale-race")]);
    await gen1;

    expect(store.getSlice("/repo/a").campaigns.map((c) => c.id)).toEqual(["fresh-a"]);
    expect(store.getSlice("/repo/a").races).toEqual([]);
    expect(store.getSlice("/repo/b").campaigns.map((c) => c.id)).toEqual(["only-b"]);
    expect(store.getSlice("/repo/b").races.map((r) => r.id)).toEqual(["race-b"]);
  });

  it("handles refresh failures cleanly and ignores stale errors", async () => {
    const gen1C = deferred<CampaignDagView[]>();
    const gen2C = deferred<CampaignDagView[]>();
    let calls = 0;
    const store = createCampaignsStore({
      listCampaigns: vi.fn(() => (++calls === 1 ? gen1C.promise : gen2C.promise)),
      listBestOfNRaces: vi.fn(async () => []),
    });

    const p1 = store.refresh("/repo/a");
    const p2 = store.refresh("/repo/a", { force: true });

    gen2C.resolve([makeCampaign("/repo/a", "ok")]);
    await p2;

    gen1C.reject(new Error("stale failure"));
    await p1;

    expect(store.getSlice("/repo/a").error).toBeNull();
    expect(store.getSlice("/repo/a").campaigns.map((c) => c.id)).toEqual(["ok"]);

    // Current-generation failure records error without wiping cached records.
    const failingStore = createCampaignsStore({
      listCampaigns: vi.fn(async () => {
        throw new Error("IPC timeout");
      }),
      listBestOfNRaces: vi.fn(async () => []),
    });
    await failingStore.refresh("/repo/err");
    expect(failingStore.getSlice("/repo/err").error).toContain("IPC timeout");
    expect(failingStore.getSlice("/repo/err").loading).toBe(false);
  });

  it("binds all mutations explicitly to the provided repoPath", async () => {
    const replay: ReplayBundleExport = {
      bundle_id: "bundle-1",
      campaign_id: "c-a",
      node_id: "impl",
      base_sha: "abcdef123456",
      redacted_secrets_count: 2,
      bundle_json: '{"ok":true}',
    };
    const createCampaign = vi.fn(async (repo: string, title: string) => makeCampaign(repo, "c-a", title));
    const exportCampaignReplayBundle = vi.fn(async () => replay);
    const startBestOfNRace = vi.fn(async (repo: string) => makeRace(repo, "r-a"));
    const promoteBestOfNWinner = vi.fn(async (repo: string, raceId: string, candidateId: string) =>
      makeRace(repo, raceId, candidateId),
    );

    const store = createCampaignsStore({
      listCampaigns: vi.fn(async (repo: string) => [makeCampaign(repo, `init-${repo}`)]),
      listBestOfNRaces: vi.fn(async () => []),
      createCampaign,
      exportCampaignReplayBundle,
      startBestOfNRace,
      promoteBestOfNWinner,
    });

    await store.refresh("/repo/a");
    await store.refresh("/repo/b");

    // Mutate /repo/a even though /repo/b was refreshed most recently.
    const created = await store.createCampaign("/repo/a", "  Auth Gate  ", 3, []);
    expect(created?.id).toBe("c-a");
    expect(createCampaign).toHaveBeenCalledWith("/repo/a", "Auth Gate", 3, []);
    expect(store.getSlice("/repo/a").campaigns[0]?.id).toBe("c-a");
    expect(store.getSlice("/repo/b").campaigns.map((c) => c.id)).toEqual(["init-/repo/b"]);

    const exported = await store.exportReplay("/repo/a", "c-a", "impl");
    expect(exported?.bundle_id).toBe("bundle-1");
    expect(exportCampaignReplayBundle).toHaveBeenCalledWith("/repo/a", "c-a", "impl");
    expect(store.getSlice("/repo/a").replayExport?.bundle_id).toBe("bundle-1");
    expect(store.getSlice("/repo/b").replayExport).toBeNull();

    const race = await store.startRace("/repo/a", "Fix bug", "Fix it", []);
    expect(race?.id).toBe("r-a");
    expect(startBestOfNRace).toHaveBeenCalledWith("/repo/a", "Fix bug", "Fix it", []);

    const promoted = await store.promoteWinner("/repo/a", "r-a", "cand-1");
    expect(promoted?.winner_id).toBe("cand-1");
    expect(promoteBestOfNWinner).toHaveBeenCalledWith("/repo/a", "r-a", "cand-1");
    expect(store.getSlice("/repo/a").races[0]?.winner_id).toBe("cand-1");
    expect(store.getSlice("/repo/b").races).toEqual([]);

    // Blank inputs short-circuit without IPC calls.
    expect(await store.createCampaign("/repo/a", "   ", 1, [])).toBeNull();
    expect(await store.exportReplay("", "c-a", "impl")).toBeNull();
    expect(await store.startRace("/repo/a", "Title", "   ", [])).toBeNull();
    expect(await store.promoteWinner("", "r-a", "cand-1")).toBeNull();
  });

  it("records mutation errors on the target repository slice", async () => {
    const store = createCampaignsStore({
      createCampaign: vi.fn(async () => {
        throw new Error("create failed");
      }),
      exportCampaignReplayBundle: vi.fn(async () => {
        throw new Error("export failed");
      }),
      startBestOfNRace: vi.fn(async () => {
        throw new Error("start failed");
      }),
      promoteBestOfNWinner: vi.fn(async () => {
        throw new Error("promote failed");
      }),
    });

    expect(await store.createCampaign("/repo/a", "Title", 1, [])).toBeNull();
    expect(store.getSlice("/repo/a").error).toContain("create failed");

    expect(await store.exportReplay("/repo/a", "c1", "n1")).toBeNull();
    expect(store.getSlice("/repo/a").error).toContain("export failed");

    expect(await store.startRace("/repo/a", "Title", "Prompt", [])).toBeNull();
    expect(store.getSlice("/repo/a").error).toContain("start failed");

    expect(await store.promoteWinner("/repo/a", "r1", "cand-1")).toBeNull();
    expect(store.getSlice("/repo/a").error).toContain("promote failed");
  });

  it("evicts least-recently-used slices past the cache cap and supports explicit evict/reset", async () => {
    const store = createCampaignsStore({
      listCampaigns: vi.fn(async (repo: string) => [makeCampaign(repo, repo)]),
      listBestOfNRaces: vi.fn(async () => []),
      maxCachedRepos: 2,
    });

    await store.refresh("/repo/1");
    await store.refresh("/repo/2");
    expect(store.size).toBe(2);
    expect(store.hasSlice("/repo/1")).toBe(true);
    expect(store.hasSlice("/repo/2")).toBe(true);

    // Refreshing /repo/3 evicts oldest (/repo/1).
    await store.refresh("/repo/3");
    expect(store.size).toBe(2);
    expect(store.hasSlice("/repo/1")).toBe(false);
    expect(store.hasSlice("/repo/2")).toBe(true);
    expect(store.hasSlice("/repo/3")).toBe(true);

    store.evict("/repo/2");
    expect(store.hasSlice("/repo/2")).toBe(false);
    expect(store.size).toBe(1);

    store.reset();
    expect(store.size).toBe(0);
    expect(store.hasSlice("/repo/3")).toBe(false);
  });
});
