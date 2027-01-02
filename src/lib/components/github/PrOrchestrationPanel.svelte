<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Local-first PR orchestration panel:
   * - Syncs remote PR head refs (`cmd_github_pr_sync_refs`)
   * - Runs 2-stage Patch-ID + AST duplicate clustering (`cmd_github_pr_cluster`)
   * - Simulates cumulative merge trains inside ObjectQuarantine (`cmd_github_pr_plan_dry_run`)
   * - Requires explicit human approval receipt + pinned `plan_hash` + `expected_head_shas`
   *   before submitting remote mutations via `cmd_github_pr_execute_plan`.
   */
  import { untrack } from "svelte";
  import { MANVI_REFUSED, changePage, offerPage } from "../../github/manviRefusal";
  import type { GitHubWriteTarget } from "../../github/types";
  import Checkbox from "../Checkbox.svelte";
  import { invoke } from "../../ipc/invoke";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { shortHash } from "../../format";
  import { elsewhereNotice, readWriteTarget } from "../../github/prActions";
  import { DEPENDENCY_POLICY_HELP, ignoredDependencyLines, receiptNamesPlan } from "../../github/mergePlan";
  import { toastStore } from "../../stores/toastStore";
  import type {
    PrClusterMatchKind,
    PrClusterResult,
    PrDependencyPolicy,
    PrDryRunPlan,
    PrExecuteResult,
    PrMergeMethod,
    PrOrderReport,
    PrPlanActionKind,
    PrSyncResult,
  } from "../../github/types";

  let {
    repoPath,
    baseRef = null,
    mergeMethod = "squash",
    deleteBranch = false,
    sharedPrOrder = null,
    sharedPrOrderLoading = false,
    sharedPrOrderError = null,
    onRefreshPrOrder,
    onExecuted,
  }: {
    repoPath: string;
    baseRef?: string | null;
    mergeMethod?: PrMergeMethod;
    deleteBranch?: boolean;
    sharedPrOrder?: PrOrderReport | null;
    sharedPrOrderLoading?: boolean;
    sharedPrOrderError?: string | null;
    onRefreshPrOrder?: () => Promise<PrOrderReport | null>;
    onExecuted?: (message: string, repoPath: string) => void;
  } = $props();

  const policyHelpId = $props.id();
  let offlineSync = $state(true);
  let dependencyPolicy = $state<PrDependencyPolicy>("strict");
  let syncLoading = $state(false);
  let syncError = $state<string | null>(null);
  let syncResult = $state<PrSyncResult | null>(null);
  let syncGuard: AsyncGuard | null = null;

  let analyzeLoading = $state(false);
  let analyzeError = $state<string | null>(null);
  let clusterResult = $state<PrClusterResult | null>(null);
  let dryRunPlan = $state<PrDryRunPlan | null>(null);
  let planRepoPath = $state<string | null>(null);
  let analyzeGuard: AsyncGuard | null = null;

  let approvalReceipt = $state("");
  let approvedBy = $state("");
  let executeConfirmed = $state(false);
  let executeLoading = $state(false);
  let executeError = $state<string | null>(null);
  let executeResult = $state<PrExecuteResult | null>(null);
  let executeGuard: AsyncGuard | null = null;

  /** Where the plan's merges and closes go, read when the plan is shown. */
  let writeTarget = $state<{ repo: string; target: GitHubWriteTarget } | null>(null);

  function cancelPendingRequests() {
    syncGuard?.cancel();
    syncGuard = null;
    analyzeGuard?.cancel();
    analyzeGuard = null;
    executeGuard?.cancel();
    executeGuard = null;
  }

  /**
   * Clears every repository- and base-scoped orchestration field so cached
   * repository switches or base-branch changes never carry a stale plan,
   * approval receipt, or execution confirmation into another target.
   */
  function resetOrchestrationState() {
    cancelPendingRequests();
    syncLoading = false;
    syncError = null;
    syncResult = null;
    analyzeLoading = false;
    analyzeError = null;
    clusterResult = null;
    dryRunPlan = null;
    planRepoPath = null;
    approvalReceipt = "";
    approvedBy = "";
    executeConfirmed = false;
    executeLoading = false;
    executeError = null;
    executeResult = null;
    writeTarget = null;
  }

  $effect(() => {
    void repoPath;
    void baseRef;
    untrack(() => {
      resetOrchestrationState();
    });
    return () => {
      cancelPendingRequests();
    };
  });

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function matchKindLabel(kind: PrClusterMatchKind): string {
    return kind === "ast_type1_exact" ? "Stage-2 AST Type-1 Exact" : "Stage-1 Patch-ID";
  }

  function policyLabel(policy: PrDependencyPolicy): string {
    return policy === "stacked_only" ? "guessed dependencies ignored" : "all dependencies";
  }

  /**
   * A plan and its approval belong to the rule they were made with, so picking
   * the other one takes both away. The backend holds to this too: the rule is
   * part of the plan hash.
   */
  function choosePolicy(value: string) {
    dependencyPolicy = value === "stacked_only" ? "stacked_only" : "strict";
    dryRunPlan = null;
    planRepoPath = null;
    approvalReceipt = "";
    executeConfirmed = false;
    executeError = null;
    executeResult = null;
  }

  function actionTone(kind: PrPlanActionKind): string {
    switch (kind) {
      case "merge":
        return "ok";
      case "close_duplicate":
        return "accent";
      case "skip_conflict":
        return "danger";
      case "skip_dependency":
        return "warn";
      case "skip_cycle":
        return "danger";
      case "skip_empty":
        return "neutral";
      case "skip_unknown":
        return "unknown";
    }
  }

  function actionLabel(kind: PrPlanActionKind): string {
    switch (kind) {
      case "merge":
        return "merge";
      case "close_duplicate":
        return "close duplicate";
      case "skip_conflict":
        return "skip conflict";
      case "skip_dependency":
        return "skip dependency";
      case "skip_cycle":
        return "skip cycle";
      case "skip_empty":
        return "skip empty";
      case "skip_unknown":
        return "skip unknown";
    }
  }

  async function runSync() {
    const targetRepo = repoPath;
    syncGuard?.cancel();
    const guard = createAsyncGuard();
    syncGuard = guard;
    syncLoading = true;
    syncError = null;
    try {
      const synced = await invoke<PrSyncResult>("cmd_github_pr_sync_refs", {
        repoPath: targetRepo,
        remote: null,
        prNumbers: null,
        offline: offlineSync,
      });
      if (!guard.isLive() || repoPath !== targetRepo) return;
      syncResult = synced;
    } catch (error) {
      if (!guard.isLive() || repoPath !== targetRepo) return;
      syncError = failure("sync PR refs for", targetRepo, error);
    } finally {
      if (guard.isLive()) syncLoading = false;
    }
  }

  async function runAnalyzeAndPlan() {
    const targetRepo = repoPath;
    const targetBaseRef = baseRef;
    analyzeGuard?.cancel();
    const guard = createAsyncGuard();
    analyzeGuard = guard;
    analyzeLoading = true;
    analyzeError = null;
    executeResult = null;
    executeError = null;
    executeConfirmed = false;
    try {
      const [clustered, planned] = await Promise.all([
        invoke<PrClusterResult>("cmd_github_pr_cluster", {
          repoPath: targetRepo,
          baseRef: targetBaseRef,
          lockedBranches: null,
        }),
        invoke<PrDryRunPlan>("cmd_github_pr_plan_dry_run", {
          repoPath: targetRepo,
          baseRef: targetBaseRef,
          mergeMethod,
          deleteBranch,
          lockedBranches: null,
          dependencyPolicy,
        }),
      ]);
      if (!guard.isLive() || repoPath !== targetRepo || baseRef !== targetBaseRef) return;
      clusterResult = clustered;
      dryRunPlan = planned;
      planRepoPath = targetRepo;
    } catch (error) {
      if (!guard.isLive() || repoPath !== targetRepo || baseRef !== targetBaseRef) return;
      analyzeError = failure("run PR orchestration dry-run for", targetRepo, error);
    } finally {
      if (guard.isLive()) analyzeLoading = false;
    }
  }

  $effect(() => {
    const repo = repoPath;
    if (!dryRunPlan) return;
    void readWriteTarget(repo).then(
      (target) => {
        if (repoPath === repo) writeTarget = { repo, target };
      },
      // Sent without a name, the host refuses whenever one has to be given.
      () => {
        if (repoPath === repo) writeTarget = null;
      },
    );
  });
  const executeTarget = $derived(writeTarget?.repo === repoPath ? writeTarget.target : null);

  async function runExecutePlan() {
    if (!dryRunPlan) return;
    const targetRepo = repoPath;
    const targetBaseRef = baseRef;
    const target = executeTarget;
    if (planRepoPath !== targetRepo) {
      executeError = `Refused to execute stale PR plan: plan belongs to ${planRepoPath ?? "another repository"}, not ${targetRepo}. Re-run dry-run for this repository.`;
      return;
    }
    executeGuard?.cancel();
    const guard = createAsyncGuard();
    executeGuard = guard;
    executeLoading = true;
    executeError = null;
    try {
      const expectedHeadShas: Record<number, string> = {};
      for (const step of dryRunPlan.actions) {
        expectedHeadShas[step.pr_number] = step.head_sha;
      }
      const res = await invoke<PrExecuteResult>("cmd_github_pr_execute_plan", {
        repoPath: targetRepo,
        repository: target?.repository ?? null,
        planHash: dryRunPlan.plan_hash,
        approvalReceipt: approvalReceipt.trim(),
        approvedBy: approvedBy.trim() || null,
        baseRef: targetBaseRef,
        mergeMethod: dryRunPlan.merge_method,
        deleteBranch,
        lockedBranches: null,
        dependencyPolicy: dryRunPlan.dependency_policy,
        expectedHeadShas,
        rateLimitDelayMs: null,
        admin: false,
      });
      if (!guard.isLive() || repoPath !== targetRepo) {
        // The execution already ran on GitHub for `targetRepo`; report its outcome
        // via toastStore without writing into the newly active repository's panel.
        if (res.ok) {
          toastStore.success(
            `Executed PR plan ${shortHash(res.plan_hash)} in ${targetRepo}: ${res.executed_count} completed, ${res.skipped_count} skipped.`,
          );
        } else {
          const reason = res.refusal?.message ?? "execution did not complete";
          toastStore.error(`PR plan ${shortHash(res.plan_hash)} failed in ${targetRepo}: ${reason}`);
        }
        return;
      }
      if (res.refusal?.code === "manvi_refused") {
        const number = res.refusal.pr_number;
        offerPage(target && number ? changePage(target.repository, { kind: "merge", number }) : null);
        res.refusal.message = `${MANVI_REFUSED}\n\n${res.refusal.message}`;
      }
      executeResult = res;
      if (res.ok) {
        onExecuted?.(
          `Executed PR plan ${shortHash(res.plan_hash)}: ${res.executed_count} completed, ${res.skipped_count} skipped.`,
          targetRepo,
        );
      }
    } catch (error) {
      const msg = failure("execute PR plan for", targetRepo, error);
      if (!guard.isLive() || repoPath !== targetRepo) {
        toastStore.error(msg);
        return;
      }
      executeError = msg;
    } finally {
      if (guard.isLive()) executeLoading = false;
    }
  }

  const duplicateClusters = $derived(
    clusterResult?.clusters.filter((c) => c.duplicate_prs.length > 0) ?? [],
  );
  const advisoryClusters = $derived(clusterResult?.advisory_clusters ?? []);
  const sharedConflictPairs = $derived(
    (sharedPrOrder?.conflicts ?? []).filter((c) => c.state === "conflict").length,
  );
  const planConflictPairs = $derived(
    (dryRunPlan?.conflicts ?? []).filter((c) => c.state === "conflict").length,
  );
  const ignoredLines = $derived(dryRunPlan ? ignoredDependencyLines(dryRunPlan) : []);
  const canExecute = $derived(
    Boolean(
      dryRunPlan &&
        executeConfirmed &&
        receiptNamesPlan(approvalReceipt, dryRunPlan.plan_hash) &&
        !executeLoading &&
        (dryRunPlan.ready_to_merge > 0 || dryRunPlan.duplicate_closures > 0),
    ),
  );
</script>

<div
  class="rounded-lg border border-edge bg-surface/40 p-2.5 space-y-2"
  data-testid="pr-orchestration-panel"
>
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="flex flex-wrap items-center gap-2">
      <span class="text-meta font-medium text-textPrimary">Merge Queue &amp; Orchestration</span>
      {#if sharedPrOrder?.available}
        <span class="gp-chip" data-tone={sharedPrOrder.devmap_available ? "ok" : "neutral"} data-testid="pr-queue-devmap">
          DevMap {sharedPrOrder.devmap_available ? "active" : "unavailable"}
        </span>
        <span class="gp-chip" data-tone="neutral">
          {sharedPrOrder.prs_analyzed} PR{sharedPrOrder.prs_analyzed === 1 ? "" : "s"}
        </span>
        {#if sharedPrOrder.dependencies.length > 0}
          <span class="gp-chip" data-tone="warn">
            {sharedPrOrder.dependencies.length} dep{sharedPrOrder.dependencies.length === 1 ? "" : "s"}
          </span>
        {/if}
        {#if sharedConflictPairs > 0}
          <span class="gp-chip" data-tone="danger">
            {sharedConflictPairs} conflict{sharedConflictPairs === 1 ? "" : "s"}
          </span>
        {/if}
        {#if sharedPrOrder.cycles.length > 0}
          <span class="gp-chip" data-tone="danger">
            {sharedPrOrder.cycles.length} cycle{sharedPrOrder.cycles.length === 1 ? "" : "s"}
          </span>
        {/if}
        {#if sharedPrOrder.from_cache}
          <span class="gp-chip" data-tone="neutral">cached</span>
        {/if}
      {:else if sharedPrOrderLoading}
        <span class="text-micro text-textMuted">Analyzing merge queue…</span>
      {/if}
      {#if dryRunPlan}
        <span class="gp-chip" data-tone="neutral" title={dryRunPlan.plan_hash}>
          plan {shortHash(dryRunPlan.plan_hash)}
        </span>
      {/if}
    </div>
    <div class="flex flex-wrap items-center gap-1.5">
      {#if onRefreshPrOrder}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={sharedPrOrderLoading}
          data-testid="pr-queue-refresh"
          onclick={() => void onRefreshPrOrder?.()}
        >
          {sharedPrOrderLoading ? "Refreshing…" : "Refresh queue"}
        </button>
      {/if}
      <label class="flex items-center gap-1 text-micro text-textMuted">
        dependencies
        <select
          class="gp-select text-micro"
          aria-label="Dependencies that hold a pull request back"
          aria-describedby={policyHelpId}
          data-testid="pr-dependency-policy"
          value={dependencyPolicy}
          onchange={(event) => choosePolicy(event.currentTarget.value)}
          disabled={analyzeLoading || executeLoading}
        >
          <option value="strict">Wait for all</option>
          <option value="stacked_only">Ignore guessed ones</option>
        </select>
      </label>
      <label class="flex items-center gap-1 text-micro text-textMuted">
        <Checkbox
          ariaLabel="Offline sync only"
          checked={offlineSync}
          disabled={syncLoading}
          onchange={(next) => (offlineSync = next)}
        />
        offline
      </label>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={syncLoading}
        data-testid="pr-orchestrate-sync"
        onclick={() => void runSync()}
      >
        {syncLoading ? "Syncing…" : "Sync PR refs"}
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-variant="primary"
        disabled={analyzeLoading}
        data-testid="pr-orchestrate-plan"
        onclick={() => void runAnalyzeAndPlan()}
      >
        {analyzeLoading ? "Simulating…" : "Cluster & dry-run"}
      </button>
    </div>
  </div>

  <p id={policyHelpId} class="text-micro text-textMuted" data-testid="pr-dependency-policy-help">
    {DEPENDENCY_POLICY_HELP[dependencyPolicy]}
  </p>

  {#if sharedPrOrderError}
    <div class="gp-notice" data-tone="warn" role="status">{sharedPrOrderError}</div>
  {:else if sharedPrOrder?.truncated}
    <div class="text-micro text-warn">
      Merge queue analysis truncated ({sharedPrOrder.prs_analyzed}/{sharedPrOrder.prs_total} PRs, {sharedPrOrder.pairs_checked}/{sharedPrOrder.pairs_total} pairs).
    </div>
  {/if}

  {#if syncError}
    <div class="gp-notice" data-tone="danger" role="alert">{syncError}</div>
  {:else if syncResult}
    <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro font-mono text-textMuted">
      <span>remote: {syncResult.remote} ({syncResult.offline ? "offline" : "fetched"})</span>
      <span>local PR refs: {syncResult.total_local_refs}</span>
    </div>
    {#each syncResult.warnings as warning, wIdx (wIdx)}
      <div class="text-micro text-warn">• {warning}</div>
    {/each}
  {/if}

  {#if analyzeError}
    <div class="gp-notice" data-tone="danger" role="alert">{analyzeError}</div>
  {/if}

  {#if clusterResult}
    <div class="space-y-1.5" data-testid="pr-orchestrate-clusters">
      <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro font-mono text-textMuted">
        <span>PRs: {clusterResult.total_prs}</span>
        <span>clusters: {clusterResult.unique_clusters}</span>
        <span>deterministic duplicates: {clusterResult.duplicate_count}</span>
        <span>advisory overlaps: {advisoryClusters.length}</span>
      </div>

      {#if duplicateClusters.length > 0}
        <div class="space-y-1">
          <div class="text-micro font-medium text-textPrimary">Deterministic Duplicate Clusters</div>
          {#each duplicateClusters as cluster (cluster.canonical_pr)}
            <div
              class="rounded border border-edge bg-background/60 px-2 py-1 text-micro font-mono space-y-0.5"
              data-testid="pr-duplicate-cluster-row"
            >
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="gp-chip" data-tone="accent">{matchKindLabel(cluster.match_kind)}</span>
                <span class="text-textPrimary">canonical #{cluster.canonical_pr}</span>
                <span class="text-textMuted">
                  duplicates: {cluster.duplicate_prs.map((n) => `#${n}`).join(", ")}
                </span>
              </div>
              <div class="text-textMuted">
                patch-id: {shortHash(cluster.patch_id)}
                {#if cluster.ast_type1_hash}
                  · ast-type1: {shortHash(cluster.ast_type1_hash)}
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {/if}

      {#if advisoryClusters.length > 0}
        <div class="space-y-1" data-testid="pr-advisory-clusters">
          <div class="text-micro font-medium text-warn">
            Advisory AST Overlaps (review hint only — never auto-closed)
          </div>
          {#each advisoryClusters as adv, aIdx (`${adv.canonical_pr}-${aIdx}`)}
            <div class="rounded border border-edge bg-background/60 px-2 py-1 text-micro font-mono">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="gp-chip" data-tone="warn">
                  {adv.match_kind === "ast_type2_structural"
                    ? "AST Type-2 Structural"
                    : `AST Type-3 Near-Clone (${Math.round(adv.similarity * 100)}%)`}
                </span>
                <span class="text-textPrimary">
                  #{adv.canonical_pr} ↔ {adv.related_prs.map((n) => `#${n}`).join(", ")}
                </span>
              </div>
              <div class="text-textMuted">{adv.reason}</div>
            </div>
          {/each}
        </div>
      {/if}
    </div>
  {/if}

  {#if dryRunPlan}
    {@const planHash = dryRunPlan.plan_hash}
    <div class="space-y-1.5 pt-2" data-testid="pr-orchestrate-dry-run">
      <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
        <span>
          Merge train against {dryRunPlan.base_ref} ({shortHash(dryRunPlan.base_sha)}):
          {dryRunPlan.ready_to_merge} merge · {dryRunPlan.duplicate_closures} close · {dryRunPlan.skipped} skipped
          · {policyLabel(dryRunPlan.dependency_policy)}
          · DevMap {dryRunPlan.devmap_available ? "active" : "unavailable"}
          {#if dryRunPlan.dependencies.length > 0}
            · {dryRunPlan.dependencies.length} dep{dryRunPlan.dependencies.length === 1 ? "" : "s"}
          {/if}
          {#if planConflictPairs > 0}
            · {planConflictPairs} conflict pair{planConflictPairs === 1 ? "" : "s"}
          {/if}
          {#if dryRunPlan.cycles.length > 0}
            · {dryRunPlan.cycles.length} cycle{dryRunPlan.cycles.length === 1 ? "" : "s"}
          {/if}
          {#if dryRunPlan.order_from_cache}
            · cached
          {/if}
        </span>
        <span title={dryRunPlan.plan_hash}>sha256: {shortHash(dryRunPlan.plan_hash)}</span>
      </div>

      {#if dryRunPlan.warnings.length > 0}
        <div class="space-y-0.5" data-testid="pr-plan-warnings">
          {#each dryRunPlan.warnings as warning, wIdx (wIdx)}
            <div class="text-micro text-warn">• {warning}</div>
          {/each}
        </div>
      {/if}

      {#if dryRunPlan.actions.length === 0}
        <div class="text-micro text-textMuted">
          No local PR refs found. Sync PR refs first to simulate a cumulative merge train.
        </div>
      {:else}
        <div class="space-y-1">
          {#each dryRunPlan.actions as step (step.pr_number)}
            <div
              class="rounded border border-edge bg-background/60 px-2 py-1 text-micro font-mono space-y-0.5"
              data-testid="pr-plan-action-row"
            >
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="text-textMuted">#{step.order}</span>
                <span class="text-textPrimary font-medium">PR #{step.pr_number}</span>
                <span class="gp-chip" data-tone={actionTone(step.action)}>
                  {actionLabel(step.action)}
                </span>
                <span class="text-textMuted">{shortHash(step.head_sha)}</span>
                {#if step.stacked_on}
                  <span class="gp-chip" data-tone="neutral">stacked on #{step.stacked_on}</span>
                {/if}
                {#if step.blocked_by.length > 0}
                  <span class="gp-chip" data-tone="danger" data-testid="pr-plan-blocked-by">
                    blocked by {step.blocked_by.map((n) => `#${n}`).join(", ")}
                  </span>
                {/if}
                {#if step.ignored_dependencies.length > 0}
                  <span class="gp-chip" data-tone="warn" data-testid="pr-plan-ignored-deps">
                    ignores {step.ignored_dependencies.map((n) => `#${n}`).join(", ")}
                  </span>
                {/if}
                {#if step.depends_on.length > 0}
                  <span class="gp-chip" data-tone="warn" data-testid="pr-plan-deps">
                    after {step.depends_on.map((n) => `#${n}`).join(", ")}
                  </span>
                {/if}
                {#if step.conflicts_with.length > 0}
                  <span class="gp-chip" data-tone="danger" data-testid="pr-plan-conflicts">
                    conflicts {step.conflicts_with.map((n) => `#${n}`).join(", ")}
                  </span>
                {/if}
                {#if step.in_cycle}
                  <span class="gp-chip" data-tone="danger" data-testid="pr-plan-cycle">cycle</span>
                {/if}
                {#if step.is_locked_in}
                  <span class="gp-chip" data-tone="warn">locked branch</span>
                {/if}
              </div>
              <div class="text-textMuted">{step.reason}</div>
              {#if step.conflict_files.length > 0}
                <div class="text-danger">
                  Conflict files: {step.conflict_files.slice(0, 6).join(", ")}
                </div>
              {/if}
            </div>
          {/each}
        </div>

        <div
          class="rounded border border-edge bg-background/50 p-2 space-y-1.5"
          data-testid="pr-orchestrate-approval"
          data-waylode-protected="true"
        >
          {#if dryRunPlan.dependency_policy === "stacked_only"}
            <div class="gp-notice" data-tone="warn" role="status" data-testid="pr-plan-ignored-summary">
              {#if ignoredLines.length > 0}
                <div>
                  <div>Guessed dependencies this plan ignores:</div>
                  {#each ignoredLines as line (line)}
                    <div>{line}</div>
                  {/each}
                </div>
              {:else}
                No guessed dependency stood in the way, so this plan ignores none.
              {/if}
            </div>
          {/if}
          <div class="text-micro font-medium text-textPrimary">
            Explicit Approval Gate (pinned to {shortHash(dryRunPlan.plan_hash)})
          </div>
          <div class="flex flex-wrap gap-1.5">
            <input
              type="text"
              class="gp-field flex-1 min-w-40"
              placeholder="Approval receipt with the plan's whole hash (required)"
              aria-label="Approval receipt ID"
              bind:value={approvalReceipt}
              disabled={executeLoading}
              data-testid="pr-approval-receipt-input"
            />
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              title={planHash}
              disabled={executeLoading}
              data-testid="pr-approval-receipt-fill"
              onclick={() => (approvalReceipt = planHash)}
            >
              Fill in plan hash
            </button>
            <input
              type="text"
              class="gp-field w-40"
              placeholder="Approved by (optional)"
              aria-label="Approved by"
              bind:value={approvedBy}
              disabled={executeLoading}
            />
          </div>
          {#if elsewhereNotice(executeTarget)}
            <div class="gp-notice" data-tone="warn" role="status" data-testid="pr-orchestrate-target">{elsewhereNotice(executeTarget)}</div>
          {/if}
          <div class="flex flex-wrap items-center justify-between gap-2">
            <label class="flex items-center gap-1.5 text-micro text-textMuted">
              <Checkbox
                ariaLabel="Confirm batch execution"
                checked={executeConfirmed}
                disabled={executeLoading}
                onchange={(next) => (executeConfirmed = next)}
              />
              I reviewed plan {shortHash(dryRunPlan.plan_hash)} and approve remote execution
            </label>
            <button
              type="button"
              class="gp-btn"
              data-variant="danger"
              data-size="sm"
              disabled={!canExecute}
              data-testid="pr-orchestrate-execute"
              onclick={() => void runExecutePlan()}
            >
              {executeLoading ? "Executing…" : "Execute Approved Plan"}
            </button>
          </div>
        </div>
      {/if}
    </div>
  {/if}

  {#if executeError}
    <div class="gp-notice" data-tone="danger" role="alert">{executeError}</div>
  {:else if executeResult}
    <div class="space-y-1 pt-2" data-testid="pr-orchestrate-result">
      {#if executeResult.refusal}
        <div class="gp-notice" data-tone="danger" role="alert">
          Refused ({executeResult.refusal.code}): {executeResult.refusal.message}
        </div>
      {:else}
        <div class="gp-notice" data-tone="ok">
          Executed {executeResult.executed_count} action(s), skipped {executeResult.skipped_count}.
        </div>
      {/if}
      {#each executeResult.actions as outcome (`${outcome.pr_number}-${outcome.status}`)}
        <div class="text-micro font-mono text-textMuted">
          PR #{outcome.pr_number} [{outcome.status}]: {outcome.detail}
        </div>
      {/each}
    </div>
  {/if}
</div>
