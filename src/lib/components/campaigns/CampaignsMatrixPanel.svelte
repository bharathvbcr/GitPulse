<script lang="ts">
  import { untrack } from "svelte";
  import { Award, Copy, Download, GitBranch, Play, Plus, RefreshCw, Trophy, Workflow } from "@lucide/svelte";
  import Skeleton from "../Skeleton.svelte";
  import { beginGeneration } from "../../async/guard";
  import { repoScope } from "../../repos/repoScope.svelte";
  import {
    computeCampaignDagLayers,
    createCampaign,
    exportCampaignReplayBundle,
    formatDurationMs,
    listBestOfNRaces,
    listCampaigns,
    promoteBestOfNWinner,
    startBestOfNRace,
    type BestOfNCandidateSpec,
    type BestOfNRaceView,
    type CampaignDagView,
    type CampaignNodeSpec,
    type ReplayBundleExport,
  } from "../../campaigns/client";
  import { currentRepoPath } from "../../stores/repoStore";
  import { copyText } from "../../desktop/clipboard";
  import { formatError } from "../../ui/formatError";

  let { active = true }: { active?: boolean } = $props();

  let tab = $state<"campaigns" | "races">("campaigns");
  let campaigns = $state<CampaignDagView[]>([]);
  let races = $state<BestOfNRaceView[]>([]);
  let loadedRepo = $state<string | null>(null);
  let loading = $state(untrack(() => active && $currentRepoPath !== null));
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let replayExport = $state<ReplayBundleExport | null>(null);

  function defaultDraftNodes(): CampaignNodeSpec[] {
    return [
      { id: "impl", title: "Implement change", task_id: null, depends_on: [], launcher: "claude", role: "author" },
      { id: "verify", title: "Adversarial review", task_id: null, depends_on: ["impl"], launcher: "codex", role: "verifier" },
    ];
  }

  function defaultRaceCandidates(): BestOfNCandidateSpec[] {
    return [
      { label: "Claude Sonnet", provider: "claude", model: "sonnet" },
      { label: "Codex", provider: "codex", model: null },
    ];
  }

  // Campaign creator state
  let campTitle = $state("");
  let campMaxParallel = $state(2);
  let draftNodes = $state<CampaignNodeSpec[]>(defaultDraftNodes());

  // Best-of-N race creator state
  let raceTitle = $state("");
  let racePrompt = $state("");
  let raceCandidates = $state<BestOfNCandidateSpec[]>(defaultRaceCandidates());

  const refreshGen = beginGeneration();
  const tabScope = repoScope(
    () => $currentRepoPath,
    (path) => {
      refreshGen.next();
      campaigns = [];
      races = [];
      loadedRepo = null;
      replayExport = null;
      error = null;
      notice = null;
      busy = false;
      campTitle = "";
      campMaxParallel = 2;
      draftNodes = defaultDraftNodes();
      raceTitle = "";
      racePrompt = "";
      raceCandidates = defaultRaceCandidates();
      loading = path !== null && active;
    },
  );

  async function refresh() {
    const repo = $currentRepoPath;
    if (!repo) return;
    const token = refreshGen.next();
    const epoch = tabScope.epoch;
    loading = true;
    error = null;
    try {
      const [nextCampaigns, nextRaces] = await Promise.all([
        listCampaigns(repo),
        listBestOfNRaces(repo),
      ]);
      if (!refreshGen.isCurrent(token) || !tabScope.isCurrent(epoch)) return;
      campaigns = nextCampaigns;
      races = nextRaces;
      loadedRepo = repo;
    } catch (err) {
      if (!refreshGen.isCurrent(token) || !tabScope.isCurrent(epoch)) return;
      error = formatError(err);
    } finally {
      if (refreshGen.isCurrent(token) && tabScope.isCurrent(epoch)) {
        loading = false;
      }
    }
  }

  $effect(() => {
    const isActive = active;
    const repo = $currentRepoPath;
    if (isActive && repo) {
      untrack(() => {
        void refresh();
      });
    }
  });

  function addDraftNode() {
    const idx = draftNodes.length + 1;
    const prevId = draftNodes.at(-1)?.id;
    draftNodes = [
      ...draftNodes,
      {
        id: `step-${idx}`,
        title: `Step ${idx}`,
        task_id: null,
        depends_on: prevId ? [prevId] : [],
        launcher: "claude",
        role: "author",
      },
    ];
  }

  async function handleCreateCampaign(event: SubmitEvent) {
    event.preventDefault();
    const repo = $currentRepoPath;
    if (!repo || !campTitle.trim()) return;
    const epoch = tabScope.epoch;
    busy = true;
    error = null;
    notice = null;
    try {
      const created = await createCampaign(repo, campTitle.trim(), Math.max(1, campMaxParallel), draftNodes);
      if (!tabScope.isCurrent(epoch)) return;
      refreshGen.next();
      loading = false;
      campaigns = [created, ...campaigns];
      loadedRepo = repo;
      campTitle = "";
      notice = `Launched campaign "${created.title}" (${created.nodes.length} nodes).`;
    } catch (err) {
      if (!tabScope.isCurrent(epoch)) return;
      error = formatError(err);
    } finally {
      if (tabScope.isCurrent(epoch)) busy = false;
    }
  }

  async function handleExportReplay(campaignId: string, nodeId: string) {
    const repo = $currentRepoPath;
    if (!repo || loadedRepo !== repo) return;
    const epoch = tabScope.epoch;
    busy = true;
    error = null;
    try {
      const exported = await exportCampaignReplayBundle(repo, campaignId, nodeId);
      if (!tabScope.isCurrent(epoch)) return;
      replayExport = exported;
      notice = `Exported redacted replay bundle ${exported.bundle_id} (${exported.redacted_secrets_count} secret(s) scrubbed).`;
    } catch (err) {
      if (!tabScope.isCurrent(epoch)) return;
      error = formatError(err);
    } finally {
      if (tabScope.isCurrent(epoch)) busy = false;
    }
  }

  function addCandidateSpec() {
    const n = raceCandidates.length + 1;
    raceCandidates = [...raceCandidates, { label: `Candidate ${n}`, provider: "claude", model: null }];
  }

  async function handleStartRace(event: SubmitEvent) {
    event.preventDefault();
    const repo = $currentRepoPath;
    if (!repo || !raceTitle.trim() || !racePrompt.trim()) return;
    const epoch = tabScope.epoch;
    busy = true;
    error = null;
    notice = null;
    try {
      const created = await startBestOfNRace(repo, raceTitle.trim(), racePrompt.trim(), raceCandidates);
      if (!tabScope.isCurrent(epoch)) return;
      refreshGen.next();
      loading = false;
      races = [created, ...races];
      loadedRepo = repo;
      raceTitle = "";
      racePrompt = "";
      notice = `Started Best-of-${created.candidates.length} race "${created.title}".`;
    } catch (err) {
      if (!tabScope.isCurrent(epoch)) return;
      error = formatError(err);
    } finally {
      if (tabScope.isCurrent(epoch)) busy = false;
    }
  }

  async function handlePromoteWinner(raceId: string, candidateId: string) {
    const repo = $currentRepoPath;
    if (!repo || loadedRepo !== repo) return;
    const epoch = tabScope.epoch;
    busy = true;
    error = null;
    try {
      const updated = await promoteBestOfNWinner(repo, raceId, candidateId);
      if (!tabScope.isCurrent(epoch)) return;
      refreshGen.next();
      loading = false;
      races = races.map((r) => (r.id === updated.id ? updated : r));
      notice = `Promoted winner ${candidateId} for race "${updated.title}".`;
    } catch (err) {
      if (!tabScope.isCurrent(epoch)) return;
      error = formatError(err);
    } finally {
      if (tabScope.isCurrent(epoch)) busy = false;
    }
  }

  function statusTone(status: string): string {
    const s = status.toLowerCase();
    if (s === "passed" || s === "completed" || s === "done" || s === "winner") return "ok";
    if (s === "failed" || s === "error") return "danger";
    if (s === "running" || s === "in_progress") return "accent";
    return "neutral";
  }
</script>

<section class="gp-card p-4 flex flex-col gap-3" data-testid="campaigns-matrix-panel" aria-label="Campaign DAGs and Best-of-N Races">
  <header class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2">
      <Workflow size={15} class="text-accent" />
      <h3 class="text-xs font-semibold text-textPrimary">Campaign DAGs &amp; Best-of-N Worktree Races</h3>
    </div>
    <div class="flex items-center gap-2">
      <div class="gp-segmented" role="group" aria-label="Orchestration mode">
        <button
          type="button"
          class="gp-seg-btn"
          aria-pressed={tab === "campaigns"}
          data-active={tab === "campaigns"}
          onclick={() => (tab = "campaigns")}
        >
          Campaign DAGs ({campaigns.length})
        </button>
        <button
          type="button"
          class="gp-seg-btn"
          aria-pressed={tab === "races"}
          data-active={tab === "races"}
          onclick={() => (tab = "races")}
        >
          Best-of-N Matrix ({races.length})
        </button>
      </div>
      <button type="button" class="gp-btn" data-size="sm" disabled={loading} onclick={() => void refresh()}>
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
    </div>
  </header>

  {#if error}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-meta" data-tone="ok" role="status">{notice}</div>
  {/if}

  {#if tab === "campaigns"}
    <form class="gp-card p-3 bg-background/60 flex flex-col gap-2" onsubmit={handleCreateCampaign}>
      <div class="flex items-center gap-2 flex-wrap">
        <input
          type="text"
          class="gp-field flex-1"
          placeholder="Campaign title (e.g. Auth refactor + verifier gate)"
          bind:value={campTitle}
          aria-label="Campaign title"
          data-testid="campaign-title-input"
        />
        <label class="text-micro text-textMuted flex items-center gap-1">
          <span>Max parallel</span>
          <input type="number" min="1" max="8" class="gp-field w-14" bind:value={campMaxParallel} />
        </label>
        <button type="button" class="gp-btn" data-size="sm" onclick={addDraftNode}>
          <Plus size={11} />
          <span>Add node</span>
        </button>
        <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy || !campTitle.trim()} data-testid="campaign-create-btn">
          <Play size={11} />
          <span>Launch DAG</span>
        </button>
      </div>
      <div class="flex flex-wrap gap-2">
        {#each draftNodes as node, idx (node.id)}
          <div class="gp-card px-2 py-1.5 text-micro flex items-center gap-1.5 bg-surface">
            <input type="text" class="gp-field w-24" bind:value={draftNodes[idx]!.title} aria-label="Node title" />
            <select class="gp-select" bind:value={draftNodes[idx]!.role} aria-label="Node role">
              <option value="author">author</option>
              <option value="verifier">verifier</option>
            </select>
            <input type="text" class="gp-field w-20" bind:value={draftNodes[idx]!.launcher} aria-label="Node launcher" />
          </div>
        {/each}
      </div>
    </form>

    {#if loading && campaigns.length === 0}
      <Skeleton variant="card" count={2} />
    {:else if campaigns.length === 0}
      <p class="text-meta text-textMuted">No Campaign DAGs recorded for this repository yet.</p>
    {:else}
      <div class="flex flex-col gap-3">
        {#each campaigns as campaign (campaign.id)}
          {@const layout = computeCampaignDagLayers(campaign.nodes)}
          <div class="gp-card p-3 bg-background/40 flex flex-col gap-2" data-testid="campaign-dag-card">
            <div class="flex items-center justify-between gap-2">
              <div class="text-xs font-medium text-textPrimary">
                {campaign.title}
                <span class="gp-chip ml-1.5" data-tone={statusTone(campaign.status)}>{campaign.status}</span>
              </div>
              <span class="text-micro text-textMuted font-mono">Max parallel: {campaign.max_parallel}</span>
            </div>
            {#if layout.hasCycle || layout.missingDeps.length > 0}
              <div class="gp-notice text-micro" data-tone="warn">
                DAG integrity warning: {layout.hasCycle ? "cycle detected" : `missing dependencies: ${layout.missingDeps.join(", ")}`}
              </div>
            {/if}
            <div class="flex items-stretch gap-3 overflow-x-auto pb-1">
              {#each layout.layers as layer, layerIdx (`${campaign.id}:${layerIdx}`)}
                <div class="flex flex-col gap-2 min-w-44 shrink-0">
                  <div class="text-micro text-textMuted font-mono">Stage {layerIdx + 1}</div>
                  {#each layer as node (node.id)}
                    <div class="gp-card p-2 bg-surface flex flex-col gap-1" data-testid="campaign-dag-node">
                      <div class="flex items-center justify-between gap-1">
                        <span class="text-xs font-medium text-textPrimary truncate">{node.title}</span>
                        <span class="gp-chip" data-tone={statusTone(node.status)}>{node.status}</span>
                      </div>
                      <div class="text-micro text-textMuted font-mono">
                        {node.role} · {node.launcher}
                        {#if node.depends_on.length > 0}· after {node.depends_on.join(", ")}{/if}
                      </div>
                      {#if node.error}
                        <div class="text-micro text-danger truncate" title={node.error}>{node.error}</div>
                      {/if}
                      <button
                        type="button"
                        class="gp-btn mt-0.5"
                        data-size="sm"
                        disabled={busy}
                        onclick={() => void handleExportReplay(campaign.id, node.id)}
                        data-testid="campaign-export-replay-btn"
                      >
                        <Download size={10} />
                        <span>Export Replay Bundle</span>
                      </button>
                    </div>
                  {/each}
                </div>
              {/each}
            </div>
          </div>
        {/each}
      </div>
    {/if}

    {#if replayExport}
      <div class="gp-card p-3 bg-background/60 flex flex-col gap-1.5" data-testid="campaign-replay-preview">
        <div class="flex items-center justify-between gap-2 text-xs">
          <span class="font-medium text-textPrimary">
            Replay bundle <code class="font-mono">{replayExport.bundle_id}</code> · base {replayExport.base_sha.slice(0, 8)} · {replayExport.redacted_secrets_count} secret(s) redacted
          </span>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void copyText(replayExport?.bundle_json ?? "")}>
            <Copy size={11} />
            <span>Copy JSON</span>
          </button>
        </div>
        <pre class="text-micro font-mono text-textMuted max-h-36 overflow-auto p-2 rounded bg-surface border border-edge">{replayExport.bundle_json}</pre>
      </div>
    {/if}
  {:else}
    <form class="gp-card p-3 bg-background/60 flex flex-col gap-2" onsubmit={handleStartRace}>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
        <input type="text" class="gp-field" placeholder="Race title" bind:value={raceTitle} aria-label="Race title" data-testid="race-title-input" />
        <div class="flex items-center justify-end gap-2">
          <button type="button" class="gp-btn" data-size="sm" onclick={addCandidateSpec}>
            <Plus size={11} />
            <span>Add candidate</span>
          </button>
          <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy || !raceTitle.trim() || !racePrompt.trim()} data-testid="race-start-btn">
            <Play size={11} />
            <span>Start Best-of-{raceCandidates.length}</span>
          </button>
        </div>
      </div>
      <textarea class="gp-field-multi min-h-16" placeholder="Shared prompt across all candidate worktrees…" bind:value={racePrompt} aria-label="Race prompt" data-testid="race-prompt-input"></textarea>
      <div class="flex flex-wrap gap-2">
        {#each raceCandidates as _c, idx (`${idx}`)}
          <div class="gp-card px-2 py-1 text-micro flex items-center gap-1.5 bg-surface">
            <input type="text" class="gp-field w-28" bind:value={raceCandidates[idx]!.label} aria-label="Candidate label" />
            <input type="text" class="gp-field w-20" bind:value={raceCandidates[idx]!.provider} aria-label="Candidate provider" />
          </div>
        {/each}
      </div>
    </form>

    {#if loading && races.length === 0}
      <Skeleton variant="card" count={2} />
    {:else if races.length === 0}
      <p class="text-meta text-textMuted">No Best-of-N worktree races started yet.</p>
    {:else}
      <div class="flex flex-col gap-3">
        {#each races as race (race.id)}
          <div class="gp-card p-3 bg-background/40 flex flex-col gap-2" data-testid="best-of-n-matrix">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
                <Trophy size={13} class="text-accent" />
                <span>{race.title}</span>
                <span class="gp-chip" data-tone={statusTone(race.status)}>{race.status}</span>
              </div>
              <span class="text-micro text-textMuted">{race.candidates.length} candidates</span>
            </div>
            <div class="overflow-x-auto">
              <table class="w-full text-meta border-collapse">
                <thead>
                  <tr class="text-left text-micro text-textMuted">
                    <th class="py-1.5 pr-3">Candidate</th>
                    <th class="py-1.5 pr-3">Verdict</th>
                    <th class="py-1.5 pr-3">Diff</th>
                    <th class="py-1.5 pr-3">Duration</th>
                    <th class="py-1.5 pr-3">Spend</th>
                    <th class="py-1.5 pr-3">Score</th>
                    <th class="py-1.5 text-right">Action</th>
                  </tr>
                </thead>
                <tbody>
                  {#each race.candidates as c (c.id)}
                    <tr class="hover:bg-surfaceHover/40" data-testid="best-of-n-candidate">
                      <td class="py-1.5 pr-3">
                        <div class="font-medium text-textPrimary">{c.label}</div>
                        <div class="text-micro text-textMuted font-mono flex items-center gap-1">
                          <GitBranch size={10} />
                          <span>{c.branch} · {c.provider}{c.model ? `/${c.model}` : ""}</span>
                        </div>
                      </td>
                      <td class="py-1.5 pr-3">
                        <span class="gp-chip" data-tone={c.ci_passed === true ? "ok" : c.ci_passed === false ? "danger" : "neutral"}>
                          {c.ci_passed === true ? "CI passed" : c.ci_passed === false ? "CI failed" : c.status}
                        </span>
                      </td>
                      <td class="py-1.5 pr-3 font-mono text-micro">
                        {c.files_changed}f · <span class="text-ok">+{c.insertions}</span> <span class="text-danger">-{c.deletions}</span>
                      </td>
                      <td class="py-1.5 pr-3 font-mono text-micro">{formatDurationMs(c.duration_ms)}</td>
                      <td class="py-1.5 pr-3 font-mono text-micro">${c.cost_usd.toFixed(3)}</td>
                      <td class="py-1.5 pr-3 font-mono text-micro">{c.score.toFixed(2)}</td>
                      <td class="py-1.5 text-right">
                        {#if race.winner_id === c.id}
                          <span class="gp-chip" data-tone="ok"><Award size={10} /> Winner</span>
                        {:else}
                          <button
                            type="button"
                            class="gp-btn"
                            data-variant="primary"
                            data-size="sm"
                            disabled={busy}
                            onclick={() => void handlePromoteWinner(race.id, c.id)}
                            data-testid="promote-winner-btn"
                          >
                            Promote Winner
                          </button>
                        {/if}
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          </div>
        {/each}
      </div>
    {/if}
  {/if}
</section>
