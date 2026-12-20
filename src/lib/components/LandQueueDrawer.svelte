<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    CheckCircle2,
    GitMerge,
    Layers,
    RefreshCw,
    ShieldAlert,
    Sparkles,
  } from "@lucide/svelte";
  import Dialog from "./Dialog.svelte";
  import Checkbox from "./Checkbox.svelte";
  import type { WorktreeInfo } from "../branches/types";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { reportPanelError } from "../diagnostics/report";
  import { openConflicts } from "../ui/workConflicts";
  import { eligibleLandWorktrees } from "../worktrees/reviewQueue";
  import {
    emptyRepoLandQueueState,
    landQueueStore,
    type MergeQueueConflictEdge,
    type MergeQueueTargetRisk,
  } from "../stores/landQueueStore";

  interface Props {
    worktrees: WorktreeInfo[];
    onRefresh?: () => Promise<void> | void;
  }

  let { worktrees = [], onRefresh }: Props = $props();

  const contentRevisions = repoStore.contentRevisions;
  const openTabsStore = repoStore.openTabs;

  let repoPath = $derived($currentRepoPath ?? "");
  let drawerOpen = $derived(
    $landQueueStore.drawerOpen && Boolean(repoPath) && $landQueueStore.drawerRepoPath === repoPath,
  );
  let repoState = $derived(
    repoPath ? ($landQueueStore.repos[repoPath] ?? emptyRepoLandQueueState()) : emptyRepoLandQueueState(),
  );
  let eligible = $derived(eligibleLandWorktrees(worktrees));
  let selectedSet = $derived(new Set(repoState.selectedPaths));
  let contentRevision = $derived(repoPath ? ($contentRevisions[repoPath] ?? null) : null);

  let laneHeadSignature = $derived(
    eligible
      .map((wt) => `${wt.path}:${wt.branch ?? ""}:${wt.head ?? ""}`)
      .sort()
      .join("|"),
  );

  let targetRiskByBranch = $derived.by(() => {
    const map = new Map<string, MergeQueueTargetRisk>();
    for (const target of repoState.plan?.targets ?? []) {
      map.set(target.target, target);
    }
    return map;
  });

  let batchConfirm = $state(false);
  let lastPlanTriggerKey = $state<string | null>(null);
  let lastProposalRepoKey = $state<string | null>(null);

  function riskTierTone(tier: string): string {
    switch (tier) {
      case "high":
        return "text-danger bg-danger/10 border-danger/35";
      case "medium":
        return "text-warn bg-warn/10 border-warn/35";
      default:
        return "text-ok bg-ok/10 border-ok/35";
    }
  }

  function formatRelation(edge: MergeQueueConflictEdge): string {
    switch (edge.relation) {
      case "same_csr_node":
        return "Shared symbol";
      case "path_add_add_collision":
        return "Add/add path collision";
      case "caller_callee_1hop":
        return edge.dependency_direction
          ? `Call-graph (${edge.dependency_direction.replace(/_/g, " ")})`
          : "Call-graph dependency";
      case "git_merge_tree":
        return "Git merge-tree conflict";
      default:
        return edge.relation;
    }
  }

  function formatProposalTime(unixSeconds: number): string {
    if (!Number.isFinite(unixSeconds) || unixSeconds <= 0) return "";
    const date = new Date(unixSeconds * 1000);
    return date.toLocaleString(undefined, {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  }

  function handleClose() {
    batchConfirm = false;
    landQueueStore.closeDrawer();
  }

  function toggleLane(path: string, checked: boolean) {
    if (!repoPath) return;
    batchConfirm = false;
    landQueueStore.toggleLane(repoPath, path, checked);
  }

  function selectAllEligible() {
    if (!repoPath) return;
    batchConfirm = false;
    if (selectedSet.size === eligible.length) {
      landQueueStore.setSelectedPaths(repoPath, []);
    } else {
      landQueueStore.setSelectedPaths(
        repoPath,
        eligible.map((w) => w.path),
      );
    }
  }

  function excludeBranch(branch: string) {
    if (!repoPath) return;
    batchConfirm = false;
    landQueueStore.deselectBranch(repoPath, eligible, branch);
  }

  function focusCompatibleBatch(targets: string[]) {
    if (!repoPath) return;
    batchConfirm = false;
    landQueueStore.selectCompatibleBatch(repoPath, eligible, targets);
  }

  function handleResolveProposal(proposalRef: string) {
    const trimmed = proposalRef.trim();
    if (!trimmed) return;
    batchConfirm = false;
    landQueueStore.closeDrawer();
    openConflicts({ proposalRef: trimmed });
  }

  async function handleManualRefresh() {
    if (!repoPath) return;
    await Promise.all([
      landQueueStore.refreshPlan(repoPath, eligible, contentRevision, { force: true }),
      landQueueStore.refreshProposals(repoPath),
    ]);
  }

  async function runBatchLand() {
    if (!repoPath || repoState.batchBusy || repoState.selectedPaths.length === 0) return;
    if (!batchConfirm) {
      batchConfirm = true;
      return;
    }
    batchConfirm = false;
    const target = repoStore.captureTarget();
    if (!target || target.path !== repoPath) return;
    try {
      const res = await landQueueStore.executeBatch(repoPath, worktrees, {
        trustRepo: (path) => repoStore.trustRepo(path),
        isRepoActive: () => repoStore.targetIsActive(target),
        closeStrandedTab: async (wtPath) => {
          const stranded = $openTabsStore.find((t) => t.path === wtPath);
          if (stranded) await repoStore.closeTab(stranded.id);
        },
        onAfterLand: async () => {
          if (onRefresh) await onRefresh();
        },
      });
      if (!res) return;
      const landedCount = res.outcomes.filter((o) => o.ok).length;
      const failedCount = res.outcomes.length - landedCount;
      if (failedCount === 0) {
        toastStore.success(
          `Landed ${landedCount} worktree${landedCount === 1 ? "" : "s"} into ${res.target_branch}.`,
        );
      } else {
        toastStore.warning(`Land Queue: ${landedCount} landed, ${failedCount} held/failed.`);
      }
    } catch (err: unknown) {
      const msg = reportPanelError("worktrees", err);
      toastStore.error(`Land Queue failed: ${msg}`);
    }
  }

  // Close drawer cleanly on repository switch so stale plans never leak across repos.
  $effect(() => {
    const active = repoPath;
    const owner = $landQueueStore.drawerRepoPath;
    if ($landQueueStore.drawerOpen && owner && active !== owner) {
      untrack(() => {
        batchConfirm = false;
        landQueueStore.closeDrawer();
      });
    }
  });

  // Refresh proposals when the drawer opens or when repository content revisions advance.
  $effect(() => {
    if (!drawerOpen || !repoPath) {
      lastProposalRepoKey = null;
      return;
    }
    const proposalKey = JSON.stringify([repoPath, contentRevision ?? ""]);
    if (proposalKey === lastProposalRepoKey) return;
    untrack(() => {
      lastProposalRepoKey = proposalKey;
      void landQueueStore.refreshProposals(repoPath);
    });
  });

  // Re-plan whenever selected lanes, worktree HEAD OIDs, or content revisions change while open.
  $effect(() => {
    if (!drawerOpen || !repoPath) {
      lastPlanTriggerKey = null;
      return;
    }
    const selectedKey = [...repoState.selectedPaths].sort().join("|");
    const triggerKey = JSON.stringify([repoPath, contentRevision ?? "", laneHeadSignature, selectedKey]);
    if (triggerKey === lastPlanTriggerKey) return;
    const isFirstOpen = lastPlanTriggerKey === null;
    untrack(() => {
      lastPlanTriggerKey = triggerKey;
      if (isFirstOpen) {
        void landQueueStore.refreshPlan(repoPath, eligible, contentRevision);
      } else {
        landQueueStore.schedulePlanRefresh(repoPath, eligible, contentRevision);
      }
    });
  });
</script>

<Dialog
  open={drawerOpen}
  size="sheet"
  edge="right"
  dismissable={!repoState.batchBusy}
  onclose={handleClose}
  title={drawerTitle}
  footer={drawerFooter}
>
  {#snippet drawerTitle()}
    <span class="inline-flex items-center gap-2">
      <Layers size={15} class="text-accent" />
      <span>Land Queue Staging</span>
      {#if repoState.plan}
        <span
          class="rounded-full border px-2 py-0.5 text-micro font-medium
            {repoState.plan.status === 'clean'
            ? 'text-ok bg-ok/10 border-ok/35'
            : repoState.plan.status === 'conflicts'
              ? 'text-danger bg-danger/10 border-danger/35'
              : 'text-warn bg-warn/10 border-warn/35'}"
          data-testid="land-queue-plan-status"
        >
          {repoState.plan.status}
        </span>
      {/if}
    </span>
  {/snippet}

  <div class="space-y-4 text-xs" data-testid="land-queue-drawer">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-meta text-textMuted">
        Select clean agent worktrees to preview semantic conflict groups before landing.
      </p>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-variant="ghost"
        data-testid="land-queue-refresh-plan-btn"
        disabled={repoState.planLoading || repoState.batchBusy}
        onclick={() => void handleManualRefresh()}
      >
        <RefreshCw size={12} class={repoState.planLoading ? "animate-spin" : ""} />
        <span>{repoState.planLoading ? "Planning…" : "Refresh plan"}</span>
      </button>
    </div>

    {#if repoState.planError}
      <div class="gp-notice" data-tone="danger" role="alert" data-testid="land-queue-plan-error">
        {repoState.planError}
      </div>
    {/if}

    {#if repoState.plan?.status === "degraded" || repoState.plan?.degraded_reason}
      <div
        class="rounded-xl border border-warn/35 bg-warn/10 px-3 py-2 text-meta text-warn space-y-1"
        role="status"
        data-testid="land-queue-degraded-notice"
      >
        <div class="flex items-center gap-1.5 font-medium">
          <AlertTriangle size={13} />
          <span>Semantic planning degraded — FIFO batch landing remains available</span>
        </div>
        {#if repoState.plan?.degraded_reason}
          <p class="text-micro text-textMuted">{repoState.plan.degraded_reason}</p>
        {/if}
      </div>
    {/if}

    <!-- Candidate worktree selection & per-target risk breakdown -->
    <section class="space-y-2" aria-label="Candidate worktrees">
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-meta font-semibold text-textPrimary">
          Candidate worktrees ({selectedSet.size}/{eligible.length} selected)
        </h3>
        {#if eligible.length > 0}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="ghost"
            data-testid="land-queue-toggle-all-btn"
            disabled={repoState.batchBusy}
            onclick={selectAllEligible}
          >
            {selectedSet.size === eligible.length ? "Clear all" : `Select all (${eligible.length})`}
          </button>
        {/if}
      </div>

      {#if eligible.length === 0}
        <div class="rounded-xl border border-edgeSoft bg-surface/50 px-3 py-3 text-meta text-textMuted">
          No clean linked worktrees are currently eligible for batch landing.
        </div>
      {:else}
        <div class="space-y-1.5" data-testid="land-queue-lane-list">
          {#each eligible as wt (wt.path)}
            {@const branch = wt.branch?.trim() ?? wt.name}
            {@const risk = targetRiskByBranch.get(branch)}
            {@const checked = selectedSet.has(wt.path)}
            <div
              class="rounded-xl border border-edgeSoft bg-surface/50 px-2.5 py-2 flex flex-col gap-1.5"
              data-testid="land-queue-lane-row"
              data-branch={branch}
            >
              <div class="flex items-center justify-between gap-2">
                <Checkbox
                  label={branch}
                  {checked}
                  disabled={repoState.batchBusy}
                  onchange={(next) => toggleLane(wt.path, next)}
                />
                <div class="flex items-center gap-1.5 shrink-0 font-mono text-micro">
                  {#if wt.head}
                    <span class="text-textMuted">{wt.head.slice(0, 7)}</span>
                  {/if}
                  {#if risk}
                    <span
                      class="rounded-full border px-1.5 py-0.5 uppercase {riskTierTone(risk.risk_tier)}"
                      data-testid="land-queue-risk-tier"
                    >
                      {risk.risk_tier} · {risk.risk_score}
                    </span>
                  {/if}
                </div>
              </div>
              {#if risk}
                <div class="flex flex-wrap items-center gap-3 pl-5 text-micro text-textMuted font-mono">
                  <span>batch #{risk.batch_index + 1}</span>
                  <span>rank #{risk.rank}</span>
                  <span>conflicts: {risk.conflict_degree}</span>
                  <span>blast: {risk.blast_radius}</span>
                  {#if risk.touched_symbols > 0}
                    <span>symbols: {risk.touched_symbols}</span>
                  {/if}
                </div>
              {/if}
            </div>
          {/each}
        </div>
      {/if}
    </section>

    <!-- Compatible batches -->
    {#if repoState.plan && repoState.plan.compatible_batches.length > 0}
      <section class="space-y-2" aria-label="Compatible batches" data-testid="land-queue-compatible-batches">
        <div class="flex items-center gap-1.5">
          <Sparkles size={13} class="text-accent" />
          <h3 class="text-meta font-semibold text-textPrimary">
            Compatible batches ({repoState.plan.compatible_batches.length})
          </h3>
        </div>
        <div class="space-y-1.5">
          {#each repoState.plan.compatible_batches as batch (batch.batch_index)}
            <div
              class="rounded-xl border border-edgeSoft bg-surface/60 px-2.5 py-2 space-y-1.5"
              data-testid="land-queue-batch-card"
            >
              <div class="flex items-center justify-between gap-2">
                <span class="font-medium text-textPrimary">
                  Batch #{batch.batch_index + 1} · {batch.targets.length} worktree{batch.targets.length === 1 ? "" : "s"}
                </span>
                <div class="flex items-center gap-2 text-micro text-textMuted font-mono">
                  <span>max risk {batch.max_risk_score}</span>
                  <span>total {batch.total_risk_score}</span>
                  {#if repoState.plan.compatible_batches.length > 1}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="ghost"
                      data-testid="land-queue-select-batch-btn"
                      disabled={repoState.batchBusy}
                      onclick={() => focusCompatibleBatch(batch.targets)}
                    >
                      Select only
                    </button>
                  {/if}
                </div>
              </div>
              <div class="flex flex-wrap gap-1">
                {#each batch.targets as targetName (targetName)}
                  <span class="rounded-md bg-surfaceHover/80 px-1.5 py-0.5 font-mono text-micro text-textPrimary">
                    {targetName}
                  </span>
                {/each}
              </div>
            </div>
          {/each}
        </div>
      </section>
    {/if}

    <!-- Pairwise conflict matrix -->
    {#if repoState.plan && repoState.plan.conflict_matrix.length > 0}
      <section class="space-y-2" aria-label="Pairwise conflicts" data-testid="land-queue-conflict-matrix">
        <div class="flex items-center gap-1.5 text-danger">
          <ShieldAlert size={13} />
          <h3 class="text-meta font-semibold">
            Pairwise conflicts ({repoState.plan.conflict_matrix.length})
          </h3>
        </div>
        <div class="space-y-1.5">
          {#each repoState.plan.conflict_matrix as edge, i (`${edge.target_a}-${edge.target_b}-${i}`)}
            <div
              class="rounded-xl border border-danger/35 bg-danger/5 px-2.5 py-2 space-y-1.5"
              data-testid="land-queue-conflict-edge"
            >
              <div class="flex flex-wrap items-center justify-between gap-1.5">
                <span class="font-mono text-micro font-medium text-textPrimary">
                  {edge.target_a} ↔ {edge.target_b}
                </span>
                <span class="text-micro text-danger">{formatRelation(edge)}</span>
              </div>
              <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted font-mono">
                {#if edge.direct_symbol_overlap > 0}
                  <span>{edge.direct_symbol_overlap} symbol overlap</span>
                {/if}
                {#if edge.path_add_add_collisions > 0}
                  <span>{edge.path_add_add_collisions} path collision</span>
                {/if}
                {#if edge.caller_callee_links > 0}
                  <span>{edge.caller_callee_links} call links</span>
                {/if}
                {#if edge.merge_tree_paths && edge.merge_tree_paths.length > 0}
                  <span class="truncate">files: {edge.merge_tree_paths.slice(0, 3).join(", ")}</span>
                {/if}
              </div>
              <div class="flex flex-wrap items-center gap-1.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="ghost"
                  data-testid="land-queue-exclude-target-btn"
                  disabled={repoState.batchBusy}
                  onclick={() => excludeBranch(edge.target_a)}
                >
                  Exclude {edge.target_a}
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="ghost"
                  data-testid="land-queue-exclude-target-btn"
                  disabled={repoState.batchBusy}
                  onclick={() => excludeBranch(edge.target_b)}
                >
                  Exclude {edge.target_b}
                </button>
              </div>
            </div>
          {/each}
        </div>
      </section>
    {/if}

    <!-- Post-land batch outcomes -->
    {#if repoState.batchError}
      <div class="gp-notice" data-tone="danger" role="alert" data-testid="land-queue-batch-error">
        {repoState.batchError}
      </div>
    {/if}

    {#if repoState.batchResult}
      <section class="space-y-2" aria-label="Batch outcomes" data-testid="land-queue-outcomes">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-1.5">
            <CheckCircle2 size={13} class="text-ok" />
            <h3 class="text-meta font-semibold text-textPrimary">
              Last batch → {repoState.batchResult.target_branch}
            </h3>
          </div>
          <span
            class="rounded-full border border-edgeSoft px-2 py-0.5 text-micro text-textMuted"
            data-testid="land-queue-outcome-plan-applied"
          >
            {repoState.batchResult.plan_applied ? "Semantic plan applied" : "FIFO order"}
          </span>
        </div>

        {#if repoState.batchResult.plan_degraded_reason}
          <p class="text-micro text-warn" data-testid="land-queue-outcome-degraded-reason">
            {repoState.batchResult.plan_degraded_reason}
          </p>
        {/if}

        <div class="space-y-1.5">
          {#each repoState.batchResult.outcomes as out (out.branch)}
            <div
              class="rounded-xl border border-edgeSoft bg-surface/55 px-2.5 py-2 space-y-1"
              data-testid="land-queue-outcome-row"
            >
              <div class="flex items-center justify-between gap-2 font-mono text-micro">
                <span class="truncate font-medium text-textPrimary">{out.branch}</span>
                <div class="flex items-center gap-1.5 shrink-0">
                  {#if out.plan_batch_index !== null && out.plan_batch_index !== undefined}
                    <span class="text-textMuted" data-testid="land-queue-outcome-batch-index">
                      batch #{out.plan_batch_index + 1}
                    </span>
                  {/if}
                  <span class={out.ok ? "text-ok" : "text-danger"}>
                    {out.ok ? (out.already_landed ? "already landed" : "landed") : out.error_code ?? "held"}
                  </span>
                </div>
              </div>
              {#if out.error}
                <p class="text-micro text-textMuted">{out.error}</p>
              {/if}
              {#if out.conflict_paths.length > 0}
                <p class="font-mono text-micro text-danger truncate">
                  Conflicts: {out.conflict_paths.join(", ")}
                </p>
              {/if}
              {#if out.proposal_ref}
                <div class="flex flex-wrap items-center justify-between gap-2 pt-1">
                  <span class="font-mono text-micro text-accent truncate" data-testid="land-queue-outcome-proposal-ref">
                    {out.proposal_ref}
                  </span>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="primary"
                    data-testid="land-queue-resolve-proposal-btn"
                    onclick={() => handleResolveProposal(out.proposal_ref!)}
                  >
                    <GitMerge size={11} />
                    <span>Resolve proposal</span>
                  </button>
                </div>
              {/if}
            </div>
          {/each}
        </div>
      </section>
    {/if}

    <!-- Parked conflict proposals (untruncated from cmd_list_conflict_proposals) -->
    <section class="space-y-2" aria-label="Parked conflict proposals" data-testid="land-queue-proposals">
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-meta font-semibold text-textPrimary">
          Parked conflict proposals ({repoState.proposals.length})
        </h3>
        {#if repoState.proposalsLoading}
          <span class="text-micro text-textMuted">Loading…</span>
        {/if}
      </div>

      {#if repoState.proposalsError}
        <div class="gp-notice" data-tone="danger" role="alert">
          {repoState.proposalsError}
        </div>
      {/if}

      {#if repoState.proposals.length === 0 && !repoState.proposalsLoading}
        <p class="text-micro text-textMuted">
          No parked proposals under <code class="font-mono">refs/gitpulse/proposals/</code>.
        </p>
      {:else}
        <div class="space-y-1.5">
          {#each repoState.proposals as proposal (proposal.ref_name)}
            <div
              class="rounded-xl border border-edgeSoft bg-surface/55 px-2.5 py-2 space-y-1"
              data-testid="land-queue-proposal-row"
            >
              <div class="flex items-center justify-between gap-2">
                <span class="font-mono text-micro text-textPrimary truncate" title={proposal.ref_name}>
                  {proposal.ref_name}
                </span>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-variant="primary"
                  data-testid="land-queue-proposal-resolve-btn"
                  onclick={() => handleResolveProposal(proposal.ref_name)}
                >
                  <GitMerge size={11} />
                  <span>Resolve proposal</span>
                </button>
              </div>
              <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted font-mono">
                <span>by {proposal.requested_by}</span>
                <span>resolver: {proposal.resolver}</span>
                <span>src {proposal.source_commit_oid.slice(0, 7)}</span>
                <span>tip {proposal.tip_oid.slice(0, 7)}</span>
                {#if proposal.committer_unix > 0}
                  <span>{formatProposalTime(proposal.committer_unix)}</span>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </section>
  </div>

  {#snippet drawerFooter()}
    <div class="w-full space-y-2">
      <div class="flex flex-wrap items-center gap-3 text-micro text-textMuted">
        <Checkbox
          label="Verify in scratch"
          checked={repoState.verifyInScratch}
          disabled={repoState.batchBusy}
          onchange={(next) => repoPath && landQueueStore.setVerifyInScratch(repoPath, next)}
        />
        <Checkbox
          label="Remove worktrees after land"
          checked={repoState.removeWorktrees}
          disabled={repoState.batchBusy}
          onchange={(next) => repoPath && landQueueStore.setRemoveWorktrees(repoPath, next)}
        />
      </div>
      {#if batchConfirm}
        <p class="text-micro text-warn" role="status">
          Click Confirm Land once more to batch-merge {selectedSet.size} selected branch{selectedSet.size === 1 ? "" : "es"}.
        </p>
      {/if}
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="ghost"
          disabled={repoState.batchBusy}
          onclick={handleClose}
        >
          Close
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant={batchConfirm ? "danger" : "primary"}
          disabled={repoState.batchBusy || selectedSet.size === 0}
          data-testid="land-queue-execute-btn"
          onclick={() => void runBatchLand()}
        >
          <Layers size={12} />
          <span>
            {repoState.batchBusy
              ? "Landing…"
              : batchConfirm
                ? `Confirm Land (${selectedSet.size})`
                : `Land Batch (${selectedSet.size})`}
          </span>
        </button>
      </div>
    </div>
  {/snippet}
</Dialog>
