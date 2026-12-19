<script lang="ts">
  import { onMount } from "svelte";
  import { Award, Copy, Download, GitBranch, Play, Plus, RefreshCw, Scale, ShieldCheck, Trophy, Workflow } from "@lucide/svelte";
  import {
    compareBestOfNRace,
    computeCampaignDagLayers,
    createCampaign,
    exportCampaignReplayBundle,
    formatDurationMs,
    listBestOfNRaces,
    listCampaigns,
    promoteBestOfNWinner,
    startBestOfNRace,
    verifyBestOfNCandidate,
    type BestOfNCandidateSpec,
    type BestOfNRaceView,
    type CampaignDagView,
    type CampaignNodeSpec,
    type ComparisonMatrix,
    type ComparisonRow,
    type ReplayBundleExport,
  } from "../../campaigns/client";
  import { currentRepoPath } from "../../stores/repoStore";
  import { copyText } from "../../desktop/clipboard";
  import { formatError } from "../../ui/formatError";

  let { active = true }: { active?: boolean } = $props();

  let tab = $state<"campaigns" | "races">("campaigns");
  let campaigns = $state<CampaignDagView[]>([]);
  let races = $state<BestOfNRaceView[]>([]);
  let matrices = $state<Record<string, ComparisonMatrix>>({});
  let verifyingKey = $state<string | null>(null);
  let comparingRaceId = $state<string | null>(null);
  let loading = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let replayExport = $state<ReplayBundleExport | null>(null);

  // Campaign creator state
  let campTitle = $state("");
  let campMaxParallel = $state(2);
  let draftNodes = $state<CampaignNodeSpec[]>([
    { id: "impl", title: "Implement change", task_id: null, depends_on: [], launcher: "claude", role: "author" },
    { id: "verify", title: "Adversarial review", task_id: null, depends_on: ["impl"], launcher: "codex", role: "verifier" },
  ]);

  // Best-of-N race creator state
  let raceTitle = $state("");
  let racePrompt = $state("");
  let raceCandidates = $state<BestOfNCandidateSpec[]>([
    { label: "Claude Sonnet", provider: "claude", model: "sonnet" },
    { label: "Codex", provider: "codex", model: null },
  ]);

  async function refresh() {
    const repo = $currentRepoPath;
    if (!repo) return;
    loading = true;
    error = null;
    try {
      const [nextCampaigns, nextRaces] = await Promise.all([
        listCampaigns(repo),
        listBestOfNRaces(repo),
      ]);
      campaigns = nextCampaigns;
      races = nextRaces;
      const matrixEntries = await Promise.allSettled(
        nextRaces.map(async (r) => [r.id, await compareBestOfNRace(r.id)] as const),
      );
      const nextMatrices: Record<string, ComparisonMatrix> = {};
      for (const entry of matrixEntries) {
        if (entry.status === "fulfilled") {
          nextMatrices[entry.value[0]] = entry.value[1];
        }
      }
      matrices = nextMatrices;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (active && $currentRepoPath) void refresh();
  });

  onMount(() => {
    if (active && $currentRepoPath) void refresh();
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
    busy = true;
    error = null;
    notice = null;
    try {
      const created = await createCampaign(repo, campTitle.trim(), Math.max(1, campMaxParallel), draftNodes);
      campaigns = [created, ...campaigns];
      campTitle = "";
      notice = `Launched campaign "${created.title}" (${created.nodes.length} nodes).`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleExportReplay(campaignId: string, nodeId: string) {
    const repo = $currentRepoPath;
    if (!repo) return;
    busy = true;
    error = null;
    try {
      replayExport = await exportCampaignReplayBundle(repo, campaignId, nodeId);
      notice = `Exported redacted replay bundle ${replayExport.bundle_id} (${replayExport.redacted_secrets_count} secret(s) scrubbed).`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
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
    busy = true;
    error = null;
    notice = null;
    try {
      const created = await startBestOfNRace(repo, raceTitle.trim(), racePrompt.trim(), raceCandidates);
      races = [created, ...races];
      try {
        const matrix = await compareBestOfNRace(created.id);
        matrices = { ...matrices, [created.id]: matrix };
      } catch {
        // Matrix will populate on next refresh or Compare click.
      }
      raceTitle = "";
      racePrompt = "";
      notice = `Started Best-of-${created.candidates.length} race "${created.title}".`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleVerifyCandidate(raceId: string, candidateId: string) {
    verifyingKey = `${raceId}:${candidateId}`;
    busy = true;
    error = null;
    notice = null;
    try {
      const matrix = await verifyBestOfNCandidate(raceId, candidateId);
      matrices = { ...matrices, [raceId]: matrix };
      const repo = $currentRepoPath;
      if (repo) {
        races = await listBestOfNRaces(repo);
      }
      const row = matrix.rows.find((r) => r.candidate_id === candidateId);
      notice = row
        ? `Verified ${row.label}: ${row.ci_summary} (rank #${row.rank}, score ${row.score.toFixed(2)}).`
        : `Verified candidate ${candidateId}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      verifyingKey = null;
      busy = false;
    }
  }

  async function handleCompareRace(raceId: string) {
    comparingRaceId = raceId;
    busy = true;
    error = null;
    notice = null;
    try {
      const matrix = await compareBestOfNRace(raceId);
      matrices = { ...matrices, [raceId]: matrix };
      const top = matrix.rows.find((r) => r.candidate_id === matrix.recommended_winner_id);
      notice = top
        ? `Updated comparison matrix for "${matrix.title}". Recommended winner: ${top.label} (#1, score ${top.score.toFixed(2)}).`
        : `Updated comparison matrix for "${matrix.title}".`;
    } catch (err) {
      error = formatError(err);
    } finally {
      comparingRaceId = null;
      busy = false;
    }
  }

  async function handlePromoteWinner(raceId: string, candidateId: string) {
    const repo = $currentRepoPath;
    if (!repo) return;
    busy = true;
    error = null;
    try {
      const updated = await promoteBestOfNWinner(repo, raceId, candidateId);
      races = races.map((r) => (r.id === updated.id ? updated : r));
      try {
        const matrix = await compareBestOfNRace(updated.id);
        matrices = { ...matrices, [updated.id]: matrix };
      } catch {
        // Keep existing matrix snapshot if compare fails after promotion.
      }
      notice = `Promoted winner ${candidateId} for race "${updated.title}".`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  function displayRowsForRace(race: BestOfNRaceView, matrix: ComparisonMatrix | undefined): ComparisonRow[] {
    if (matrix && matrix.rows.length > 0) {
      return matrix.rows;
    }
    return race.candidates.map((c, idx) => ({
      rank: idx + 1,
      candidate_id: c.id,
      label: c.label,
      provider: c.provider,
      model: c.model,
      branch: c.branch,
      status: c.status,
      ci_passed: c.ci_passed,
      ci_summary: c.ci_passed === true ? "CI passed" : c.ci_passed === false ? "CI failed" : "not verified",
      files_changed: c.files_changed,
      insertions: c.insertions,
      deletions: c.deletions,
      duration_ms: c.duration_ms,
      cost_usd: c.cost_usd,
      score: c.score,
      rationale: "",
    }));
  }

  function formatStatusLabel(status: string): string {
    return status.replace(/_/g, " ");
  }

  function statusTone(status: string): string {
    const s = status.toLowerCase();
    if (s === "passed" || s === "completed" || s === "done" || s === "winner" || s === "promoted") return "ok";
    if (s === "failed" || s === "error") return "danger";
    if (s === "running" || s === "in_progress" || s === "verifying" || s === "ready_for_selection") return "accent";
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

    {#if campaigns.length === 0}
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

    {#if races.length === 0}
      <p class="text-meta text-textMuted">No Best-of-N worktree races started yet.</p>
    {:else}
      <div class="flex flex-col gap-3">
        {#each races as race (race.id)}
          {@const matrix = matrices[race.id]}
          {@const rows = displayRowsForRace(race, matrix)}
          {@const raceEditable = race.status !== "promoted" && race.status !== "cancelled"}
          <div class="gp-card p-3 bg-background/40 flex flex-col gap-2" data-testid="best-of-n-matrix">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
                <Trophy size={13} class="text-accent" />
                <span>{race.title}</span>
                <span class="gp-chip" data-tone={statusTone(race.status)}>{formatStatusLabel(race.status)}</span>
              </div>
              <div class="flex items-center gap-2">
                <span class="text-micro text-textMuted">{race.candidates.length} candidates</span>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy}
                  onclick={() => void handleCompareRace(race.id)}
                  data-testid="compare-race-btn"
                >
                  <Scale size={11} class={comparingRaceId === race.id ? "animate-pulse" : ""} />
                  <span>Compare</span>
                </button>
              </div>
            </div>
            {#if matrix}
              <div class="text-micro text-textMuted flex items-center justify-between gap-2 flex-wrap" data-testid="comparison-matrix-summary">
                <span>Ranking rule: {matrix.tie_break_rule}</span>
              </div>
            {/if}
            <div class="overflow-x-auto">
              <table class="w-full text-meta border-collapse">
                <thead>
                  <tr class="text-left text-micro text-textMuted">
                    <th class="py-1.5 pr-2">Rank</th>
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
                  {#each rows as row (row.candidate_id)}
                    {@const isRecommended = matrix?.recommended_winner_id === row.candidate_id && race.winner_id !== row.candidate_id}
                    {@const isVerifying = verifyingKey === `${race.id}:${row.candidate_id}`}
                    <tr class="hover:bg-surfaceHover/40" data-testid="best-of-n-candidate">
                      <td class="py-1.5 pr-2 font-mono text-micro text-textMuted">
                        #{row.rank}
                      </td>
                      <td class="py-1.5 pr-3">
                        <div class="font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                          <span>{row.label}</span>
                          {#if isRecommended}
                            <span class="gp-chip" data-tone="accent" data-testid="recommended-winner-badge">
                              <Award size={10} /> Recommended
                            </span>
                          {/if}
                        </div>
                        <div class="text-micro text-textMuted font-mono flex items-center gap-1">
                          <GitBranch size={10} />
                          <span>{row.branch} · {row.provider}{row.model ? `/${row.model}` : ""}</span>
                        </div>
                      </td>
                      <td class="py-1.5 pr-3">
                        <div class="flex flex-col gap-0.5 items-start">
                          <span class="gp-chip" data-tone={row.ci_passed === true ? "ok" : row.ci_passed === false ? "danger" : statusTone(row.status)}>
                            {row.ci_passed === true ? "CI passed" : row.ci_passed === false ? "CI failed" : formatStatusLabel(row.status)}
                          </span>
                          <span class="text-micro text-textMuted" data-testid="candidate-ci-summary">{row.ci_summary}</span>
                        </div>
                      </td>
                      <td class="py-1.5 pr-3 font-mono text-micro">
                        {row.files_changed}f · <span class="text-ok">+{row.insertions}</span> <span class="text-danger">-{row.deletions}</span>
                      </td>
                      <td class="py-1.5 pr-3 font-mono text-micro">{formatDurationMs(row.duration_ms)}</td>
                      <td class="py-1.5 pr-3 font-mono text-micro">${row.cost_usd.toFixed(3)}</td>
                      <td class="py-1.5 pr-3 font-mono text-micro" title={row.rationale}>{row.score.toFixed(2)}</td>
                      <td class="py-1.5 text-right">
                        {#if race.winner_id === row.candidate_id}
                          <span class="gp-chip" data-tone="ok"><Award size={10} /> Winner</span>
                        {:else if raceEditable && row.status !== "retired"}
                          <div class="inline-flex items-center justify-end gap-1.5">
                            <button
                              type="button"
                              class="gp-btn"
                              data-size="sm"
                              disabled={busy}
                              onclick={() => void handleVerifyCandidate(race.id, row.candidate_id)}
                              data-testid="verify-candidate-btn"
                            >
                              <ShieldCheck size={11} class={isVerifying ? "animate-pulse" : ""} />
                              <span>{isVerifying ? "Verifying…" : "Verify CI"}</span>
                            </button>
                            <button
                              type="button"
                              class="gp-btn"
                              data-variant="primary"
                              data-size="sm"
                              disabled={busy}
                              onclick={() => void handlePromoteWinner(race.id, row.candidate_id)}
                              data-testid="promote-winner-btn"
                            >
                              Promote Winner
                            </button>
                          </div>
                        {:else}
                          <span class="text-micro text-textMuted">{formatStatusLabel(row.status)}</span>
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
