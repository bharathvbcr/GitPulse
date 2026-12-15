<script lang="ts">
  /**
   * Integrated Best-of-N compare-and-merge drawer inside MaviView.
   *
   * Renders the deterministic `ComparisonMatrix` returned by `cmd_best_of_n_compare`,
   * runs `ci_local` verification per candidate or across all lanes via
   * `cmd_best_of_n_verify`, previews candidate file diffs using `maviClient.fileDiff`
   * and `MaviHunks.svelte`, and promotes a winner (`cmd_best_of_n_promote`) or
   * cancels the race (`cmd_best_of_n_cancel`) after user confirmation.
   */
  import {
    Award,
    CheckCircle2,
    FileCode2,
    GitMerge,
    LoaderCircle,
    Play,
    RefreshCw,
    ShieldCheck,
    Trash2,
    TriangleAlert,
    X,
    XCircle,
  } from "@lucide/svelte";
  import { untrack } from "svelte";
  import {
    formatDurationMs,
    type BestOfNCandidateResult,
    type BestOfNRaceView,
    type ComparisonMatrix,
    type ComparisonRow,
  } from "../../campaigns/client";
  import { collectChanges, parsePatch } from "../../mavi/changes";
  import { maviClient } from "../../mavi/client";
  import { maviStore } from "../../mavi/store.svelte";
  import type { MaviHunk } from "../../mavi/types";
  import { askConfirm } from "../../stores/modalStore";
  import { toastStore } from "../../stores/toastStore";
  import Checkbox from "../Checkbox.svelte";
  import MaviHunks from "./MaviHunks.svelte";

  let {
    raceId,
    onClose,
    onOpenThread,
  }: {
    raceId: string;
    onClose: () => void;
    onOpenThread?: (key: string) => void;
  } = $props();

  let loadingMatrix = $state(false);
  let matrixError = $state<string | null>(null);
  let verifyingIds = $state<Record<string, boolean>>({});
  let verifyingAll = $state(false);
  let promoting = $state(false);
  let cancelling = $state(false);
  let squash = $state(false);
  let requireCiPass = $state(false);
  let selectedCandidateId = $state<string | null>(null);
  let selectedFilePath = $state<string | null>(null);
  let diffCache = $state<
    Record<string, { hunks: MaviHunk[]; binary: boolean; truncated: boolean } | { error: string } | "loading">
  >({});

  let race = $derived<BestOfNRaceView | undefined>(maviStore.raceFor(raceId));
  let matrix = $derived<ComparisonMatrix | undefined>(maviStore.raceMatrices[raceId]);
  let rows = $derived<ComparisonRow[]>(matrix?.rows ?? []);
  let isFinalized = $derived(race?.status === "promoted" || race?.status === "cancelled");

  async function refreshMatrix() {
    loadingMatrix = true;
    matrixError = null;
    try {
      await maviStore.compareRace(raceId);
    } catch (e) {
      matrixError = e instanceof Error ? e.message : String(e);
    } finally {
      loadingMatrix = false;
    }
  }

  $effect(() => {
    void raceId;
    untrack(() => {
      selectedCandidateId = null;
      selectedFilePath = null;
      void refreshMatrix();
    });
  });

  // Default selection to recommended winner or top row.
  $effect(() => {
    if (selectedCandidateId && rows.some((r) => r.candidate_id === selectedCandidateId)) return;
    const preferred = matrix?.recommended_winner_id ?? rows[0]?.candidate_id ?? race?.candidates[0]?.id ?? null;
    if (preferred) selectedCandidateId = preferred;
  });

  function candidateFor(candidateId: string): BestOfNCandidateResult | undefined {
    return race?.candidates.find((c) => c.id === candidateId);
  }

  function threadRecordFor(candidateId: string) {
    const cand = candidateFor(candidateId);
    if (!cand) return undefined;
    return (
      (cand.thread_key ? maviStore.record(cand.thread_key) : undefined) ??
      (cand.session_id ? maviStore.recordFor(cand.session_id) : undefined) ??
      maviStore.records.find((r) => r.raceId === raceId && r.candidateId === candidateId)
    );
  }

  let selectedCandidate = $derived(selectedCandidateId ? candidateFor(selectedCandidateId) : undefined);
  let selectedRecord = $derived(selectedCandidateId ? threadRecordFor(selectedCandidateId) : undefined);
  let selectedSessionId = $derived(selectedRecord?.sessionId ?? selectedCandidate?.session_id ?? null);

  let selectedFiles = $derived.by(() => {
    const paths = new Set<string>();
    const rec = selectedRecord;
    if (rec) {
      const timeline = maviStore.timelines[rec.key];
      const root = rec.target.kind === "local" ? rec.target.root : null;
      if (timeline) {
        for (const change of collectChanges(timeline, root, { kind: "thread" })) {
          paths.add(change.path);
        }
      }
      const summary = maviStore.summaryOf(rec);
      if (summary) {
        for (const p of summary.touched) paths.add(p);
      }
    }
    return [...paths].sort();
  });

  $effect(() => {
    if (selectedFilePath && selectedFiles.includes(selectedFilePath)) return;
    selectedFilePath = selectedFiles[0] ?? null;
  });

  function diffKey(sessionId: string, path: string): string {
    return `${sessionId}:${path}`;
  }

  async function loadFileDiff(sessionId: string, path: string) {
    const key = diffKey(sessionId, path);
    if (diffCache[key] !== undefined) return;
    diffCache[key] = "loading";
    try {
      const diff = await maviClient.fileDiff(sessionId, path);
      const parsed = parsePatch(diff.patch);
      diffCache[key] = { ...parsed, truncated: diff.truncated };
    } catch (e) {
      diffCache[key] = { error: e instanceof Error ? e.message : String(e) };
    }
  }

  $effect(() => {
    const sid = selectedSessionId;
    const path = selectedFilePath;
    if (!sid || !path) return;
    untrack(() => void loadFileDiff(sid, path));
  });

  let activeDiff = $derived(
    selectedSessionId && selectedFilePath ? diffCache[diffKey(selectedSessionId, selectedFilePath)] : undefined,
  );

  async function verifyOne(candidateId: string) {
    if (verifyingIds[candidateId] || isFinalized) return;
    verifyingIds = { ...verifyingIds, [candidateId]: true };
    matrixError = null;
    try {
      await maviStore.verifyRaceCandidate(raceId, candidateId);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      matrixError = msg;
      toastStore.warning(`Verification failed: ${msg}`);
    } finally {
      verifyingIds = { ...verifyingIds, [candidateId]: false };
    }
  }

  async function verifyAll() {
    if (verifyingAll || isFinalized || !race) return;
    verifyingAll = true;
    matrixError = null;
    try {
      for (const cand of race.candidates) {
        if (cand.status === "retired" || cand.status === "promoted") continue;
        verifyingIds = { ...verifyingIds, [cand.id]: true };
        try {
          await maviStore.verifyRaceCandidate(raceId, cand.id);
        } finally {
          verifyingIds = { ...verifyingIds, [cand.id]: false };
        }
      }
      toastStore.success("Finished local CI verification for all candidates.");
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      matrixError = msg;
      toastStore.warning(`Verification failed: ${msg}`);
    } finally {
      verifyingAll = false;
    }
  }

  async function promoteWinner(row: ComparisonRow) {
    if (!race || promoting || isFinalized) return;
    const ok = await askConfirm({
      title: `Merge winner “${row.label}”`,
      message:
        `Stops all active agents in this race, merges branch ${row.branch} into the base branch` +
        (squash ? " (squashed)" : "") +
        `, and deletes every losing worktree and branch.`,
      confirmLabel: "Merge winner",
    });
    if (!ok) return;
    promoting = true;
    matrixError = null;
    try {
      await maviStore.promoteRaceWinner(race.repo_path, race.id, row.candidate_id, {
        squash,
        requireCiPass,
      });
      toastStore.success(`Merged ${row.label} and retired losing worktrees.`);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      matrixError = msg;
      toastStore.warning(`Couldn't merge winner: ${msg}`);
    } finally {
      promoting = false;
    }
  }

  async function cancelCurrentRace() {
    if (!race || cancelling || isFinalized) return;
    const ok = await askConfirm({
      title: "Cancel race",
      message: `Stops every active agent in “${race.title}” and removes all ${race.candidates.length} candidate worktrees and branches.`,
      confirmLabel: "Cancel race",
    });
    if (!ok) return;
    cancelling = true;
    matrixError = null;
    try {
      await maviStore.cancelRace(race.repo_path, race.id);
      toastStore.info(`Cancelled race “${race.title}” and cleaned up worktrees.`);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      matrixError = msg;
      toastStore.warning(`Couldn't cancel race: ${msg}`);
    } finally {
      cancelling = false;
    }
  }

  function statusToneFor(status: string): "ok" | "accent" | "danger" | "warn" | "neutral" {
    switch (status) {
      case "promoted":
      case "completed":
        return "ok";
      case "running":
      case "verifying":
        return "accent";
      case "failed":
        return "danger";
      case "ready_for_selection":
        return "warn";
      default:
        return "neutral";
    }
  }

  function raceStatusLabel(status: string | undefined): string {
    switch (status) {
      case "running":
        return "Running";
      case "ready_for_selection":
        return "Ready to compare";
      case "promoted":
        return "Promoted";
      case "cancelled":
        return "Cancelled";
      default:
        return status ?? "Unknown";
    }
  }
</script>

<aside
  class="mavi-compare-drawer flex flex-col min-h-0 h-full bg-surface"
  aria-label="Compare race candidates"
  data-testid="mavi-compare-drawer"
>
  <header class="mavi-compare-head flex items-center gap-2 shrink-0">
    <div class="min-w-0 flex-1">
      <div class="flex items-center gap-1.5 min-w-0">
        <Award size={14} class="text-accent shrink-0" aria-hidden="true" />
        <span class="text-xs font-semibold text-textPrimary truncate">{matrix?.title ?? race?.title ?? "Race comparison"}</span>
        {#if race}
          <span class="gp-chip shrink-0" data-tone={statusToneFor(race.status)}>{raceStatusLabel(race.status)}</span>
        {/if}
      </div>
      {#if matrix?.tie_break_rule}
        <p class="text-micro text-textMuted truncate mt-0.5" title={matrix.tie_break_rule}>
          Ranking: {matrix.tie_break_rule}
        </p>
      {/if}
    </div>
    <button
      type="button"
      class="gp-icon-btn shrink-0"
      data-size="sm"
      aria-label="Refresh comparison matrix"
      title="Refresh comparison"
      disabled={loadingMatrix}
      onclick={() => void refreshMatrix()}
    >
      <RefreshCw size={12} class={loadingMatrix ? "animate-spin" : ""} aria-hidden="true" />
    </button>
    <button
      type="button"
      class="gp-icon-btn shrink-0"
      data-size="sm"
      aria-label="Close compare drawer"
      title="Close compare drawer"
      onclick={onClose}
    >
      <X size={13} aria-hidden="true" />
    </button>
  </header>

  <div class="flex-1 min-h-0 overflow-y-auto p-3 flex flex-col gap-3">
    {#if matrixError}
      <div class="gp-notice gp-notice-error text-meta mx-0" role="alert">
        <TriangleAlert size={13} class="shrink-0 inline mr-1" aria-hidden="true" />
        {matrixError}
      </div>
    {/if}

    {#if !isFinalized}
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={verifyingAll || promoting || cancelling || rows.length === 0}
            data-testid="mavi-compare-verify-all"
            onclick={() => void verifyAll()}
          >
            {#if verifyingAll}
              <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
            {:else}
              <ShieldCheck size={12} aria-hidden="true" />
            {/if}
            <span>Verify all (local CI)</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            disabled={cancelling || promoting}
            data-testid="mavi-compare-cancel-race"
            onclick={() => void cancelCurrentRace()}
          >
            {#if cancelling}
              <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
            {:else}
              <Trash2 size={12} aria-hidden="true" />
            {/if}
            <span>Cancel race</span>
          </button>
        </div>
        <div class="flex items-center gap-3 text-micro">
          <Checkbox label="Squash" checked={squash} onchange={(v) => (squash = v)} />
          <Checkbox label="Require CI pass" checked={requireCiPass} onchange={(v) => (requireCiPass = v)} />
        </div>
      </div>
    {/if}

    {#if loadingMatrix && rows.length === 0}
      <div class="flex items-center gap-2 py-6 justify-center text-xs text-textMuted">
        <LoaderCircle size={14} class="animate-spin" aria-hidden="true" />
        <span>Loading comparison matrix…</span>
      </div>
    {:else if rows.length === 0}
      <p class="text-xs text-textMuted py-4 text-center">No candidates found for this race.</p>
    {:else}
      <div class="flex flex-col gap-2" data-testid="mavi-compare-rows">
        {#each rows as row (row.candidate_id)}
          {@const recommended = matrix?.recommended_winner_id === row.candidate_id}
          {@const selected = selectedCandidateId === row.candidate_id}
          {@const verifying = !!verifyingIds[row.candidate_id]}
          {@const rec = threadRecordFor(row.candidate_id)}
          <div
            class="mavi-compare-row gp-card p-2.5 flex flex-col gap-2"
            class:mavi-compare-row-selected={selected}
            data-candidate-id={row.candidate_id}
          >
            <div class="flex items-start justify-between gap-2">
              <button
                type="button"
                class="min-w-0 flex-1 text-left flex flex-col gap-0.5"
                onclick={() => (selectedCandidateId = row.candidate_id)}
              >
                <div class="flex items-center gap-1.5 flex-wrap">
                  <span class="gp-chip font-mono" data-tone={row.rank === 1 ? "accent" : "neutral"}>#{row.rank}</span>
                  <span class="text-xs font-medium text-textPrimary truncate">{row.label}</span>
                  {#if recommended && !isFinalized}
                    <span class="gp-chip" data-tone="ok" data-testid="mavi-recommended-badge">Recommended</span>
                  {/if}
                  {#if race?.winner_id === row.candidate_id}
                    <span class="gp-chip" data-tone="ok">Winner</span>
                  {/if}
                </div>
                <div class="text-micro text-textMuted font-mono truncate">
                  {row.provider}{row.model ? ` · ${row.model}` : ""} · {row.branch}
                </div>
              </button>
              <span class="gp-chip shrink-0" data-tone={statusToneFor(row.status)}>{row.status}</span>
            </div>

            <div class="grid grid-cols-4 gap-1.5 text-micro bg-background/50 rounded-lg px-2 py-1.5">
              <div>
                <span class="block text-textMuted">CI</span>
                <span
                  class="inline-flex items-center gap-1 font-medium"
                  class:text-ok={row.ci_passed === true}
                  class:text-danger={row.ci_passed === false}
                  class:text-textMuted={row.ci_passed === null}
                >
                  {#if row.ci_passed === true}
                    <CheckCircle2 size={11} aria-hidden="true" /> Pass
                  {:else if row.ci_passed === false}
                    <XCircle size={11} aria-hidden="true" /> Fail
                  {:else}
                    Pending
                  {/if}
                </span>
              </div>
              <div>
                <span class="block text-textMuted">Diff</span>
                <span class="font-mono text-textPrimary">
                  {row.files_changed}f <span class="text-ok">+{row.insertions}</span>/<span class="text-danger">-{row.deletions}</span>
                </span>
              </div>
              <div>
                <span class="block text-textMuted">Time / Cost</span>
                <span class="font-mono text-textPrimary">
                  {formatDurationMs(row.duration_ms)} · ${row.cost_usd.toFixed(2)}
                </span>
              </div>
              <div>
                <span class="block text-textMuted">Score</span>
                <span class="font-mono font-medium text-textPrimary">{row.score.toFixed(1)}</span>
              </div>
            </div>

            <div class="flex flex-wrap items-center justify-between gap-1.5">
              <span class="text-micro text-textMuted truncate" title={row.ci_summary}>{row.ci_summary}</span>
              <div class="flex items-center gap-1 shrink-0">
                {#if rec && onOpenThread}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    onclick={() => onOpenThread(rec.key)}
                  >
                    Open thread
                  </button>
                {/if}
                {#if !isFinalized}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    disabled={verifying || verifyingAll || promoting}
                    data-testid={`mavi-verify-${row.candidate_id}`}
                    onclick={() => void verifyOne(row.candidate_id)}
                  >
                    {#if verifying}
                      <LoaderCircle size={11} class="animate-spin" aria-hidden="true" />
                    {:else}
                      <Play size={11} aria-hidden="true" />
                    {/if}
                    <span>Verify</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant={recommended ? "primary" : "secondary"}
                    data-size="sm"
                    disabled={promoting || cancelling || (requireCiPass && row.ci_passed !== true)}
                    data-testid={`mavi-promote-${row.candidate_id}`}
                    onclick={() => void promoteWinner(row)}
                  >
                    {#if promoting}
                      <LoaderCircle size={11} class="animate-spin" aria-hidden="true" />
                    {:else}
                      <GitMerge size={11} aria-hidden="true" />
                    {/if}
                    <span>Merge winner</span>
                  </button>
                {/if}
              </div>
            </div>
          </div>
        {/each}
      </div>
    {/if}

    <!-- Candidate diff preview -->
    {#if selectedCandidate}
      <section class="flex flex-col gap-2 pt-3" aria-label="Candidate diff preview">
        <div class="flex items-center justify-between gap-2">
          <span class="gp-label">Diff preview · {selectedCandidate.label}</span>
          <span class="text-micro text-textMuted font-mono">{selectedFiles.length} {selectedFiles.length === 1 ? "file" : "files"}</span>
        </div>

        {#if selectedFiles.length === 0}
          <p class="text-micro text-textMuted">
            No changed files recorded yet for this candidate. Open its worktree or run Verify to refresh metrics.
          </p>
        {:else}
          <div class="flex flex-wrap gap-1">
            {#each selectedFiles as path (path)}
              <button
                type="button"
                class="gp-chip cursor-pointer text-micro font-mono gap-1"
                data-tone={selectedFilePath === path ? "accent" : "neutral"}
                onclick={() => (selectedFilePath = path)}
              >
                <FileCode2 size={10} aria-hidden="true" />
                <span class="truncate max-w-48">{path}</span>
              </button>
            {/each}
          </div>

          {#if selectedFilePath}
            {#if !selectedSessionId}
              <p class="text-micro text-textMuted">
                Session is no longer active; diff preview requires an attached session.
              </p>
            {:else if activeDiff === "loading"}
              <div class="flex items-center gap-1.5 text-micro text-textMuted py-2">
                <LoaderCircle size={11} class="animate-spin" aria-hidden="true" />
                <span>Loading diff for {selectedFilePath}…</span>
              </div>
            {:else if activeDiff && "error" in activeDiff}
              <p class="gp-notice gp-notice-error text-micro mx-0">{activeDiff.error}</p>
            {:else if activeDiff && "hunks" in activeDiff}
              {#if activeDiff.binary}
                <p class="text-micro text-textMuted">Binary file changed.</p>
              {:else if activeDiff.hunks.length === 0}
                <p class="text-micro text-textMuted">No diff hunks against HEAD (changes may already be committed).</p>
              {:else}
                <MaviHunks hunks={activeDiff.hunks} maxLines={300} />
                {#if activeDiff.truncated}
                  <p class="text-micro text-textMuted">Diff truncated for preview.</p>
                {/if}
              {/if}
            {/if}
          {/if}
        {/if}
      </section>
    {/if}
  </div>
</aside>

<style>
  .mavi-compare-drawer {
    border-left: 1px solid var(--gp-edge-soft);
  }
  .mavi-compare-head {
    min-height: 44px;
    padding: 8px 10px 8px 12px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-compare-row {
    transition: border-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-compare-row-selected {
    border-color: rgb(var(--c-accent) / 0.65);
  }
</style>
