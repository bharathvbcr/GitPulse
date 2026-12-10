import { SvelteMap } from "svelte/reactivity";
import { beginGeneration } from "../async/guard";
import {
  createCampaign as createCampaignIpc,
  exportCampaignReplayBundle as exportCampaignReplayBundleIpc,
  listBestOfNRaces as listBestOfNRacesIpc,
  listCampaigns as listCampaignsIpc,
  promoteBestOfNWinner as promoteBestOfNWinnerIpc,
  startBestOfNRace as startBestOfNRaceIpc,
  type BestOfNCandidateSpec,
  type BestOfNRaceView,
  type CampaignDagView,
  type CampaignNodeSpec,
  type ReplayBundleExport,
} from "./client";
import { formatError } from "../ui/formatError";

export const MAX_CACHED_REPOS = 16;

export interface CampaignRepoSlice {
  repoPath: string;
  campaigns: CampaignDagView[];
  races: BestOfNRaceView[];
  replayExport: ReplayBundleExport | null;
  loaded: boolean;
  loading: boolean;
  syncing: boolean;
  busy: boolean;
  error: string | null;
  notice: string | null;
}

export interface CampaignsStoreDeps {
  listCampaigns?: typeof listCampaignsIpc;
  listBestOfNRaces?: typeof listBestOfNRacesIpc;
  createCampaign?: typeof createCampaignIpc;
  exportCampaignReplayBundle?: typeof exportCampaignReplayBundleIpc;
  startBestOfNRace?: typeof startBestOfNRaceIpc;
  promoteBestOfNWinner?: typeof promoteBestOfNWinnerIpc;
  maxCachedRepos?: number;
}

function emptySlice(repoPath: string): CampaignRepoSlice {
  return {
    repoPath,
    campaigns: [],
    races: [],
    replayExport: null,
    loaded: false,
    loading: false,
    syncing: false,
    busy: false,
    error: null,
    notice: null,
  };
}

export function createCampaignsStore(deps: CampaignsStoreDeps = {}) {
  const api = {
    listCampaigns: deps.listCampaigns ?? listCampaignsIpc,
    listBestOfNRaces: deps.listBestOfNRaces ?? listBestOfNRacesIpc,
    createCampaign: deps.createCampaign ?? createCampaignIpc,
    exportCampaignReplayBundle: deps.exportCampaignReplayBundle ?? exportCampaignReplayBundleIpc,
    startBestOfNRace: deps.startBestOfNRace ?? startBestOfNRaceIpc,
    promoteBestOfNWinner: deps.promoteBestOfNWinner ?? promoteBestOfNWinnerIpc,
  };
  const maxCachedRepos = Math.max(1, deps.maxCachedRepos ?? MAX_CACHED_REPOS);

  const slices = new SvelteMap<string, CampaignRepoSlice>();
  const generations = new Map<string, ReturnType<typeof beginGeneration>>();
  const inFlight = new Map<string, Promise<void>>();
  const emptyFallback = emptySlice("");

  function normalizeRepo(repoPath: string | null | undefined): string | null {
    const trimmed = repoPath?.trim() ?? "";
    return trimmed ? trimmed : null;
  }

  function generationFor(repo: string): ReturnType<typeof beginGeneration> {
    let gen = generations.get(repo);
    if (!gen) {
      gen = beginGeneration();
      generations.set(repo, gen);
    }
    return gen;
  }

  function writeSlice(repo: string, slice: CampaignRepoSlice): CampaignRepoSlice {
    // Re-insert so Map iteration order tracks most-recently-updated LRU order.
    if (slices.has(repo)) {
      slices.delete(repo);
    }
    slices.set(repo, slice);
    while (slices.size > maxCachedRepos) {
      const oldest = slices.keys().next().value;
      if (oldest === undefined || oldest === repo) break;
      evict(oldest);
    }
    return slice;
  }

  function ensureSlice(repo: string): CampaignRepoSlice {
    const existing = slices.get(repo);
    if (existing) return existing;
    return writeSlice(repo, emptySlice(repo));
  }

  function patchSlice(repo: string, patch: Partial<CampaignRepoSlice>): CampaignRepoSlice {
    const current = ensureSlice(repo);
    return writeSlice(repo, { ...current, ...patch, repoPath: repo });
  }

  function getSlice(repoPath: string | null | undefined): CampaignRepoSlice {
    const repo = normalizeRepo(repoPath);
    if (!repo) return emptyFallback;
    return slices.get(repo) ?? emptySlice(repo);
  }

  function hasSlice(repoPath: string | null | undefined): boolean {
    const repo = normalizeRepo(repoPath);
    return repo ? slices.has(repo) : false;
  }

  async function refresh(repoPath: string | null | undefined, options?: { force?: boolean }): Promise<void> {
    const repo = normalizeRepo(repoPath);
    if (!repo) return;

    const force = options?.force ?? false;
    if (!force) {
      const activeRequest = inFlight.get(repo);
      if (activeRequest) return activeRequest;
    }

    const gen = generationFor(repo);
    const token = gen.next();
    const current = ensureSlice(repo);
    patchSlice(repo, {
      loading: !current.loaded,
      syncing: current.loaded,
      error: null,
    });

    let task!: Promise<void>;
    task = (async () => {
      try {
        const [nextCampaigns, nextRaces] = await Promise.all([
          api.listCampaigns(repo),
          api.listBestOfNRaces(repo),
        ]);
        if (!gen.isCurrent(token) || !slices.has(repo)) return;
        patchSlice(repo, {
          campaigns: nextCampaigns,
          races: nextRaces,
          loaded: true,
          loading: false,
          syncing: false,
          error: null,
        });
      } catch (err) {
        if (!gen.isCurrent(token) || !slices.has(repo)) return;
        patchSlice(repo, {
          loading: false,
          syncing: false,
          error: formatError(err),
        });
      } finally {
        if (inFlight.get(repo) === task) {
          inFlight.delete(repo);
        }
      }
    })();

    inFlight.set(repo, task);
    return task;
  }

  async function createCampaign(
    repoPath: string,
    title: string,
    maxParallel: number,
    nodes: CampaignNodeSpec[],
  ): Promise<CampaignDagView | null> {
    const repo = normalizeRepo(repoPath);
    const trimmedTitle = title.trim();
    if (!repo || !trimmedTitle) return null;

    patchSlice(repo, { busy: true, error: null, notice: null });
    try {
      const created = await api.createCampaign(repo, trimmedTitle, Math.max(1, maxParallel), nodes);
      const current = ensureSlice(repo);
      patchSlice(repo, {
        campaigns: [created, ...current.campaigns],
        loaded: true,
        busy: false,
        notice: `Launched campaign "${created.title}" (${created.nodes.length} nodes).`,
      });
      return created;
    } catch (err) {
      patchSlice(repo, {
        busy: false,
        error: formatError(err),
      });
      return null;
    }
  }

  async function exportReplay(
    repoPath: string,
    campaignId: string,
    nodeId: string,
  ): Promise<ReplayBundleExport | null> {
    const repo = normalizeRepo(repoPath);
    if (!repo) return null;

    patchSlice(repo, { busy: true, error: null });
    try {
      const exported = await api.exportCampaignReplayBundle(repo, campaignId, nodeId);
      patchSlice(repo, {
        replayExport: exported,
        busy: false,
        notice: `Exported redacted replay bundle ${exported.bundle_id} (${exported.redacted_secrets_count} secret(s) scrubbed).`,
      });
      return exported;
    } catch (err) {
      patchSlice(repo, {
        busy: false,
        error: formatError(err),
      });
      return null;
    }
  }

  async function startRace(
    repoPath: string,
    title: string,
    prompt: string,
    candidates: BestOfNCandidateSpec[],
  ): Promise<BestOfNRaceView | null> {
    const repo = normalizeRepo(repoPath);
    const trimmedTitle = title.trim();
    const trimmedPrompt = prompt.trim();
    if (!repo || !trimmedTitle || !trimmedPrompt) return null;

    patchSlice(repo, { busy: true, error: null, notice: null });
    try {
      const created = await api.startBestOfNRace(repo, trimmedTitle, trimmedPrompt, candidates);
      const current = ensureSlice(repo);
      patchSlice(repo, {
        races: [created, ...current.races],
        loaded: true,
        busy: false,
        notice: `Started Best-of-${created.candidates.length} race "${created.title}".`,
      });
      return created;
    } catch (err) {
      patchSlice(repo, {
        busy: false,
        error: formatError(err),
      });
      return null;
    }
  }

  async function promoteWinner(
    repoPath: string,
    raceId: string,
    candidateId: string,
  ): Promise<BestOfNRaceView | null> {
    const repo = normalizeRepo(repoPath);
    if (!repo) return null;

    patchSlice(repo, { busy: true, error: null });
    try {
      const updated = await api.promoteBestOfNWinner(repo, raceId, candidateId);
      const current = ensureSlice(repo);
      patchSlice(repo, {
        races: current.races.map((r) => (r.id === updated.id ? updated : r)),
        busy: false,
        notice: `Promoted winner ${candidateId} for race "${updated.title}".`,
      });
      return updated;
    } catch (err) {
      patchSlice(repo, {
        busy: false,
        error: formatError(err),
      });
      return null;
    }
  }

  function evict(repoPath: string): void {
    const repo = normalizeRepo(repoPath);
    if (!repo) return;
    generations.get(repo)?.next();
    generations.delete(repo);
    inFlight.delete(repo);
    slices.delete(repo);
  }

  function reset(): void {
    for (const gen of generations.values()) gen.next();
    generations.clear();
    inFlight.clear();
    slices.clear();
  }

  return {
    get size() {
      return slices.size;
    },
    getSlice,
    hasSlice,
    refresh,
    createCampaign,
    exportReplay,
    startRace,
    promoteWinner,
    evict,
    reset,
  };
}

export type CampaignsStore = ReturnType<typeof createCampaignsStore>;

export const campaignsStore = createCampaignsStore();
