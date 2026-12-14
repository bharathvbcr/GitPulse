<script module lang="ts">
  import { createRepoPanelCache } from "../panels/repoPanelCache";


  // Survives the per-tab remount so revisiting the stack view renders the
  // last-known hierarchy instantly; the fetch then refreshes it in place.
  const stackCache = createRepoPanelCache<StackHierarchyPayload>();
</script>

<script lang="ts">
  import type {
    StackHierarchyPayload,
    StackedBranchNode,
    StackStepProgress,
    StackSubmitOptions,
    StackSubmitPlan,
    StackSubmitResult,
    StackSyncOptions,
    StackSyncPlan,
    StackSyncResult,
  } from "../stack/types";
  import {
    cascadePlan,
    describeCascade,
    rootlessBranches,
    stackBranchFacts,
    stackTreeRows,
    unresolvedStackNotice,
    type RestackStep,
  } from "../stack/tree";
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { harnessStore, type Guarded } from "../stores/harnessStore";
  import { askConfirm } from "../stores/modalStore";
  import Checkbox from "./Checkbox.svelte";
  import { Channel } from "@tauri-apps/api/core";
  import { invoke } from "../ipc/invoke";
  import {
    Layers,
    GitBranch,
    RefreshCw,
    ArrowUp,
    ArrowDown,
    ArrowUpFromLine,
    CircleAlert,
    Info,
    Send,
    Check,
    X,
  } from "@lucide/svelte";
  import { invalidateGitHubContext } from "../ipc/githubContext";
  import { toastStore } from "../stores/toastStore";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { reportPanelError } from "../diagnostics/report";
  import { timestampFormat } from "../ui/timestampFormat";
  import { describeFailure } from "../ui/copy/describeFailure";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import PageBody from "./PageBody.svelte";

  /**
   * The stacked-branch page.
   *
   * Three things changed the shape of this screen, and each is load-bearing:
   *
   * - **It draws the tree.** A stack IS its shape; a flat list with "based on
   *   X" on every row made the reader rebuild the chain in their head.
   * - **It says what it cannot see.** The hierarchy is tip-anchored: a branch
   *   is a child only while it sits exactly on its parent's current tip. Once
   *   the parent moves, git keeps no record that the two were ever related, so
   *   a drifted stack does not render as stale — it renders as separate roots.
   *   That is a true statement about the repository, and it has to be *said*,
   *   or a stack that fell apart reads as a repository that never had one.
   * - **Its action finishes the job.** Rebasing one branch of a stack moves
   *   every branch above it off the commit it was cut from — and, because of
   *   the above, moves them out of the tree at the same time. Updating is a
   *   cascade over the snapshot on screen or it is a trap.
   */

  let payload = $state<StackHierarchyPayload | null>(null);
  let isLoading = $state(false);
  let loadError = $state<string | null>(null);
  let restackError = $state<string | null>(null);
  /** Progress line for the cascade in flight; null when idle. */
  let restackProgress = $state<string | null>(null);
  // Latch for the one mutating action on this page. A frontend guard cancel
  // cannot kill a backend `git rebase`; the latch is what stops a second
  // click from queueing another rebase behind the first.
  let restackingKey = $state<string | null>(null);
  let inflight: AsyncGuard | null = null;
  let restackGuard: AsyncGuard | null = null;

  const stackNodes = $derived<StackedBranchNode[]>(payload?.nodes ?? []);
  const stackBreadcrumb = $derived(payload?.breadcrumb ?? null);
  const stackDefaultBranch = $derived(payload?.default_branch ?? null);
  const rows = $derived(stackTreeRows(stackNodes));
  const unresolvedNotice = $derived(unresolvedStackNotice(payload));
  const unplaced = $derived(
    rootlessBranches(stackNodes, $repoStore.branches, stackDefaultBranch ?? ""),
  );

  /**
   * Branches whose base has moved under them.
   *
   * `commits_behind_base` is measured against the branch the backend compared
   * each one to — the default branch — so this is "your stack is behind main",
   * which is the situation an update actually fixes. A branch the branch list
   * has not measured contributes nothing rather than a zero.
   */
  const behindRows = $derived(
    rows.filter((row) => {
      const facts = stackBranchFacts(row.node.branch_name, $repoStore.branches);
      return facts !== null && facts.behindBase > 0;
    }),
  );

  // Unified Rust Submit / Sync Stack state.
  let submitModalOpen = $state(false);
  let submitMode = $state<"submit" | "sync">("submit");
  let submitLoading = $state(false);
  let submitSyncing = $state(false);
  let submitError = $state<string | null>(null);
  let submitProgress = $state<string | null>(null);
  let submitNotice = $state<string | null>(null);
  let stackSubmitPlan = $state<StackSubmitPlan | null>(null);
  let stackSyncPlan = $state<StackSyncPlan | null>(null);
  let stackPrTitles = $state<Record<string, string>>({});
  let stackPrDraft = $state(false);
  let pushBeforeCreate = $state(true);

  const hasSubmittableStack = $derived(
    stackNodes.some((node) => node.parent_branch_name !== null),
  );

  async function openStackModal(mode: "submit" | "sync") {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || !hasSubmittableStack) return;
    submitMode = mode;
    submitModalOpen = true;
    submitLoading = true;
    submitError = null;
    submitNotice = null;
    const branch = $repoStore.currentBranch || null;
    try {
      if (mode === "submit") {
        const plan = await invoke<StackSubmitPlan>("cmd_stack_submit_plan", {
          repoPath,
          branch,
        });
        stackSubmitPlan = plan;
        const titles: Record<string, string> = {};
        for (const item of plan.items) {
          titles[item.branch] = item.suggested_title;
        }
        stackPrTitles = titles;
        if (plan.warnings.length > 0) {
          submitNotice = plan.warnings.join(" · ");
        }
      } else {
        const plan = await invoke<StackSyncPlan>("cmd_stack_sync_plan", {
          repoPath,
          branch,
        });
        stackSyncPlan = plan;
        if (plan.warnings.length > 0) {
          submitNotice = plan.warnings.join(" · ");
        }
      }
    } catch (err) {
      submitError = reportPanelError("stack", err);
    } finally {
      submitLoading = false;
    }
  }

  async function runStackOperation(allowSecrets = false): Promise<boolean> {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || submitSyncing) return false;
    submitSyncing = true;
    submitError = null;
    submitNotice = null;
    const branch = $repoStore.currentBranch || null;
    const onProgress = new Channel<StackStepProgress>();
    onProgress.onmessage = (ev) => {
      submitProgress = ev.total > 0 ? `[${ev.completed + 1}/${ev.total}] ${ev.message}` : ev.message;
    };

    try {
      if (submitMode === "submit") {
        const options: StackSubmitOptions = {
          branch,
          draft: stackPrDraft,
          push_before_create: pushBeforeCreate,
          titles: stackPrTitles,
          allow_secrets: allowSecrets,
        };
        const res = await invoke<Guarded<StackSubmitResult>>("cmd_stack_submit", {
          repoPath,
          options,
          onProgress,
        });
        harnessStore.recordVerdict(res.policy, repoPath);
        harnessStore.recordAction({
          repoPath,
          kind: "stack-submit",
          label: `stack submit (${res.output.root_branch})`,
          ok: res.output.ok,
          verdict: res.policy,
        });
        invalidateGitHubContext(repoPath);
        await repoStore.refresh();
        await loadStack(repoPath);
        if (!res.output.ok) {
          const completed = res.output.completed_steps.length;
          const partial =
            completed > 0
              ? ` Completed ${completed} step(s) before failing on ${res.output.failed_branch ?? "stack"}.`
              : "";
          const msg = `${res.output.error ?? "Stack submission failed."}${partial}`;
          submitError = msg;
          if (res.output.secret_scan_blocked && !allowSecrets) {
            toastStore.error(
              msg,
              { label: "Push anyway", onClick: async () => runStackOperation(true) },
              0,
            );
          }
          return false;
        }
        const summary = [
          res.output.pushed_count > 0 ? `Pushed ${res.output.pushed_count} branch(es)` : null,
          res.output.created_count > 0 ? `Created ${res.output.created_count} PR(s)` : null,
          res.output.retargeted_count > 0
            ? `Retargeted ${res.output.retargeted_count} PR base(s)`
            : null,
          res.output.backfilled_count > 0
            ? `Updated ${res.output.backfilled_count} stack table(s)`
            : null,
        ]
          .filter(Boolean)
          .join(" · ");
        submitNotice = summary || "Stack is already in sync.";
        toastStore.info(submitNotice);
        return true;
      } else {
        const options: StackSyncOptions = {
          branch,
          allow_secrets: allowSecrets,
        };
        const res = await invoke<Guarded<StackSyncResult>>("cmd_stack_sync", {
          repoPath,
          options,
          onProgress,
        });
        harnessStore.recordVerdict(res.policy, repoPath);
        harnessStore.recordAction({
          repoPath,
          kind: "stack-sync",
          label: `stack sync (${res.output.root_branch})`,
          ok: res.output.ok,
          verdict: res.policy,
        });
        invalidateGitHubContext(repoPath);
        await repoStore.refresh();
        await loadStack(repoPath);
        if (!res.output.ok) {
          const completed = res.output.completed_steps.length;
          const partial =
            completed > 0
              ? ` Completed ${completed} step(s) before failing on ${res.output.failed_branch ?? "stack"}.`
              : "";
          const msg = `${res.output.error ?? "Stack sync failed."}${partial}`;
          submitError = msg;
          if (res.output.secret_scan_blocked && !allowSecrets) {
            toastStore.error(
              msg,
              { label: "Push anyway", onClick: async () => runStackOperation(true) },
              0,
            );
          }
          return false;
        }
        const summary = [
          res.output.merged_branches.length > 0
            ? `Merged: ${res.output.merged_branches.join(", ")}`
            : null,
          res.output.retargeted_count > 0
            ? `Retargeted ${res.output.retargeted_count} PR(s)`
            : null,
          res.output.restacked_count > 0
            ? `Restacked ${res.output.restacked_count} branch(es)`
            : null,
          res.output.pushed_count > 0 ? `Pushed ${res.output.pushed_count} branch(es)` : null,
          res.output.backfilled_count > 0
            ? `Refreshed ${res.output.backfilled_count} stack table(s)`
            : null,
        ]
          .filter(Boolean)
          .join(" · ");
        submitNotice = summary || "Stack is already synced with merged parents.";
        toastStore.info(submitNotice);
        return true;
      }
    } catch (err) {
      submitError = describeFailure({ verb: submitMode, object: "the stack" }, err).headline;
      return false;
    } finally {
      submitSyncing = false;
      submitProgress = null;
    }
  }

  async function loadStack(repoPath?: string) {
    const path = repoPath ?? $repoStore.currentPath;
    if (!path) return;
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    isLoading = true;
    // Deliberately does NOT clear `restackError`. A cascade that stopped
    // part-way reloads the tree precisely because branches moved, and this
    // used to erase the report of what moved on the way past — leaving a
    // half-rebased repository with a screen that said nothing had happened.
    // Clearing a previous attempt's error belongs to the next attempt, which
    // does it before its first await; a watcher tick is not an attempt.
    try {
      const next = await invoke<StackHierarchyPayload>("cmd_get_stack_hierarchy", {
        repoPath: path,
      });
      if (!guard.isLive()) return;
      loadError = null;
      payload = next;
      stackCache.set(path, next);
    } catch (err) {
      // An IPC failure must not pose as "no stacked branches": keep any last
      // good nodes and surface why the fetch failed, with a retry.
      if (!guard.isLive()) return;
      loadError = reportPanelError("stack", err);
    } finally {
      if (guard.isLive()) isLoading = false;
    }
  }

  /**
   * Rebases `node` onto its parent and carries every branch above it along.
   *
   * The plan is built from the snapshot on screen *before* the first rewrite,
   * because that is the last moment the fork points exist: once a parent is
   * rebased, the commit its children were cut from is no longer reachable
   * from it, and no later computation can recover it. Each step is an
   * independently gated, independently rolled-back `cmd_restack`, so a
   * failure part-way leaves a repository whose state this can describe
   * exactly — and does, rather than reporting a partial cascade as a failure
   * that touched nothing.
   */
  async function checkout(branch: string) {
    const outcome = await repoStore.checkoutBranch(branch);
    reportFailure(outcome, `Couldn't check out ${branch}`);
  }

  async function restack(node: StackedBranchNode) {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || !node.parent_branch_name) return;
    if (restackingKey !== null) return;
    const steps = cascadePlan(stackNodes, node.branch_name);
    if (steps.length === 0) return;
    // This rewrites commits on every branch in the plan. Naming them is the
    // difference between a confirmation and a formality.
    const confirmed = await askConfirm({
      title: steps.length === 1 ? "Restack branch" : "Update stack",
      message: describeCascade(steps),
      confirmLabel: steps.length === 1 ? "Restack" : `Rebase ${steps.length} branches`,
    });
    if (!confirmed) return;
    if (restackingKey !== null) return;
    restackGuard?.cancel();
    const guard = createAsyncGuard();
    restackGuard = guard;
    restackingKey = node.branch_name;
    // The red banner from the previous attempt must not imply this attempt
    // already failed; clear before the await, not only on success.
    restackError = null;
    const done: string[] = [];
    try {
      for (const [index, step] of steps.entries()) {
        restackProgress = `${index + 1} of ${steps.length}: ${step.branch} onto ${step.onto}`;
        await runStep(repoPath, step);
        done.push(step.branch);
        if (!guard.isLive() || $repoStore.currentPath !== repoPath) return;
      }
      await repoStore.refresh();
      if (!guard.isLive() || $repoStore.currentPath !== repoPath) return;
      await loadStack(repoPath);
    } catch (err) {
      if (!guard.isLive() || $repoStore.currentPath !== repoPath) return;
      const reported = reportPanelError("stack", err);
      // What moved and what did not. A cascade that rewrote two of four
      // branches and then stopped leaves a repository in a state the reader
      // has to know about — reporting only the error would describe it as if
      // nothing had happened.
      const remaining = steps.slice(done.length + 1).map((s) => s.branch);
      restackError = [
        reported,
        done.length > 0 ? `Rebased: ${done.join(", ")}.` : "No branch was rebased.",
        remaining.length > 0 ? `Still on their old base: ${remaining.join(", ")}.` : "",
      ]
        .filter(Boolean)
        .join(" ");
      // The tree on screen no longer matches the repository once any branch
      // has moved, and a stale tree is what a second click would plan from.
      if (done.length > 0) {
        await repoStore.refresh();
        if (guard.isLive() && $repoStore.currentPath === repoPath) await loadStack(repoPath);
      }
    } finally {
      restackingKey = null;
      restackProgress = null;
    }
  }

  /** One gated rebase, journalled whichever way it settles. */
  async function runStep(repoPath: string, step: RestackStep): Promise<void> {
    const actionLabel = `Restack ${step.branch} onto ${step.onto}`;
    let completed = false;
    try {
      // NOTE: no generic parameter on invoke() itself — the IPC contract
      // scanner only recognizes simple generics; the type rides on the const.
      const result: Guarded<string> = await invoke("cmd_restack", {
        repoPath,
        branch: step.branch,
        onto: step.onto,
        forkPoint: step.forkPoint,
      });
      completed = true;
      // README contract: mutating verdicts are recorded centrally and surface
      // in the header badge. Restack used to bypass both.
      harnessStore.recordVerdict(result.policy, repoPath);
      harnessStore.recordAction({
        repoPath,
        kind: "restack",
        label: actionLabel,
        ok: true,
        verdict: result.policy,
      });
    } catch (err) {
      if (!completed) {
        harnessStore.recordAction({
          repoPath,
          kind: "restack",
          label: actionLabel,
          ok: false,
          verdict: null,
        });
      }
      throw err;
    }
  }

  // The stack reloads when the repository changes or its generation bumps
  // (watcher refreshes, branch mutations) — nothing else. Both keys compare
  // by value, so the store's unrelated emissions do not refetch.
  const generation = $derived($repoStore.generation);

  $effect(() => {
    const repo = $currentRepoPath;
    void generation;
    return untrack(() => {
      if (!repo) {
        inflight?.cancel();
        restackGuard?.cancel();
        payload = null;
        loadError = null;
        restackError = null;
        isLoading = false;
        return undefined;
      }
      // Hydrate the last-known hierarchy synchronously so a revisit renders
      // instantly; the fetch below then refreshes it in place.
      const cached = stackCache.get(repo);
      if (cached) payload = cached;
      void loadStack(repo);
      const started = inflight;
      return () => {
        if (inflight === started) {
          started?.cancel();
        }
      };
    });
  });

  $effect(() => {
    return () => {
      inflight?.cancel();
      restackGuard?.cancel();
    };
  });
</script>

<PageBody class="bg-background h-full font-sans text-xs" bodyClass="min-h-full">
  <div class="flex items-start justify-between gap-3">
    <div class="min-w-0">
      <h2 class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
        <Layers size={16} class="text-accent" />
        Stack
        <span class="text-textMuted font-normal text-meta">
          which branch is built on which, and what an update would move
        </span>
      </h2>
      {#if stackBreadcrumb && stackBreadcrumb.breadcrumb_chain.length > 1}
        <div class="mt-1.5 flex items-center gap-1.5 flex-wrap font-mono text-meta text-textMuted">
          {#each stackBreadcrumb.breadcrumb_chain as segment, i (`${i}:${segment}`)}
            {#if i > 0}
              <span aria-hidden="true">›</span>
            {/if}
            <span class={i === stackBreadcrumb.breadcrumb_chain.length - 1 ? "text-accent font-medium" : ""}>
              {segment}
            </span>
          {/each}
        </div>
      {/if}
    </div>
    <div class="flex items-center gap-1.5 shrink-0">
      <button
        type="button"
        onclick={() => void openStackModal("submit")}
        disabled={isLoading || restackingKey !== null || !hasSubmittableStack}
        data-testid="stack-submit-sync-btn"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        title="Compute branch chain, preview force-with-lease pushes and PR actions, and submit chained PRs"
      >
        <Send size={12} />
        <span>Submit Stack</span>
      </button>
      <button
        type="button"
        onclick={() => void openStackModal("sync")}
        disabled={isLoading || restackingKey !== null || !hasSubmittableStack}
        data-testid="stack-sync-merged-btn"
        class="gp-btn"
        data-size="sm"
        title="Detect merged parent PRs, retarget child PRs, restack descendants, and push"
      >
        <RefreshCw size={12} />
        <span>Sync Stack</span>
      </button>
      <button onclick={() => loadStack()} disabled={isLoading || restackingKey !== null} class="gp-btn shrink-0">
        <RefreshCw size={13} class={isLoading ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
    </div>
  </div>

  {#if restackProgress}
    <div class="gp-notice items-center text-meta" data-tone="info" role="status">
      <RefreshCw size={13} class="animate-spin shrink-0 text-accent" />
      <span>Updating stack — {restackProgress}</span>
    </div>
  {/if}

  {#if restackError}
    <div role="alert" class="gp-notice" data-tone="danger">{restackError}</div>
  {/if}

  {#if loadError}
    <div role="alert" class="gp-notice items-center justify-between gap-3" data-tone="danger">
      <span class="min-w-0 truncate" title={loadError}>{describeFailure({ verb: "load", object: "the stack" }, loadError).headline} {loadError}</span>
      <button onclick={() => loadStack()} disabled={isLoading || restackingKey !== null} class="gp-btn shrink-0" data-size="sm">
        <RefreshCw size={12} class={isLoading ? "animate-spin" : ""} />
        <span>Try again</span>
      </button>
    </div>
  {/if}

  {#if unresolvedNotice}
    <div data-testid="stack-unresolved" class="gp-notice text-meta" data-tone="warn">
      <CircleAlert size={14} class="shrink-0 mt-px" style="color: var(--gp-notice-ink)" />
      <span>{unresolvedNotice}</span>
    </div>
  {/if}

  {#if behindRows.length > 0}
    <div class="gp-notice text-meta" data-tone="warn">
      <CircleAlert size={14} class="shrink-0 mt-px" style="color: var(--gp-notice-ink)" />
      <span>
        {behindRows.length} branch{behindRows.length === 1 ? "" : "es"} here {behindRows.length === 1
          ? "is"
          : "are"} behind {stackDefaultBranch ?? "the default branch"}. Updating a branch carries everything stacked
        above it along; nothing below it moves.
      </span>
    </div>
  {/if}

  {#if rows.length > 0}
    <div>
      <ul class="space-y-1.5">
        {#each rows as row, i (`${i}:${row.node.branch_name}`)}
          {@const node = row.node}
          {@const facts = stackBranchFacts(node.branch_name, $repoStore.branches)}
          {@const isCurrent = node.branch_name === $repoStore.currentBranch}
          {@const isRoot = node.parent_branch_name === null && node.branch_name === stackDefaultBranch}
          <li style="padding-left: {row.depth * 20}px">
            <div
              aria-busy={restackingKey === node.branch_name}
              data-branch={node.branch_name}
              data-depth={row.depth}
              class="gp-card relative p-3 flex items-start justify-between gap-3 {isCurrent
                ? 'ring-1 ring-accent/50'
                : ''}"
            >
              <!-- The elbow into the parent's row above. Drawn on the card,
                   not between rows, so it survives wrapping at any width. -->
              {#if row.depth > 0}
                <span
                  aria-hidden="true"
                  class="absolute rounded-bl-md"
                  style="left: -12px; top: -8px; bottom: 50%; width: 10px; box-shadow: inset 1px -1px 0 0 var(--gp-edge);"
                ></span>
              {/if}
              <div class="flex items-start gap-2.5 min-w-0">
                <GitBranch size={15} class="mt-0.5 shrink-0 {isCurrent ? 'text-accent' : 'text-textMuted'}" />
                <div class="min-w-0">
                  <div class="font-medium text-textPrimary text-sm flex items-center gap-2 flex-wrap">
                    <span class="truncate">{node.branch_name}</span>
                    {#if isCurrent}
                      <span class="gp-chip font-mono" data-tone="accent">HEAD</span>
                    {/if}
                    {#if isRoot}
                      <span class="gp-chip font-mono" data-tone="neutral">ROOT</span>
                    {/if}
                    <!-- A base that has moved is the reason to press the
                         button, so it is a chip and not a footnote. -->
                    {#if facts && facts.behindBase > 0}
                      <span
                        class="gp-chip font-mono"
                        data-tone="warn"
                        title="{facts.behindBase} commit{facts.behindBase === 1 ? '' : 's'} on {facts.comparedTo ?? 'the base'} that this branch does not have"
                      >
                        {facts.behindBase} behind {facts.comparedTo ?? "base"}
                      </span>
                    {/if}
                    <!-- Tracking state. "untracked" is stated rather than
                         drawn as 0↑0↓, which is what a pushed-and-current
                         branch looks like. -->
                    {#if facts?.upstream}
                      {#if facts.upstream.gone}
                        <span class="gp-chip font-mono" data-tone="danger" title="{facts.upstream.name} no longer exists on the remote">
                          upstream gone
                        </span>
                      {:else if facts.upstream.ahead > 0 || facts.upstream.behind > 0}
                        <span class="text-micro font-mono text-textMuted inline-flex items-center gap-0.5" title="Against {facts.upstream.name}">
                          {#if facts.upstream.ahead > 0}<ArrowUp size={10} />{facts.upstream.ahead}{/if}
                          {#if facts.upstream.behind > 0}<ArrowDown size={10} />{facts.upstream.behind}{/if}
                        </span>
                      {/if}
                    {:else if facts}
                      <span class="text-micro font-mono text-textMuted" title="No tracking branch is configured">untracked</span>
                    {/if}
                  </div>
                  <div class="mt-0.5 text-textMuted text-meta font-mono flex flex-wrap items-center gap-x-2">
                    <span>
                      {node.parent_branch_name
                        ? `on ${node.parent_branch_name} +${node.commit_count_ahead_of_parent}`
                        : "no branch below it"}
                    </span>
                    {#if row.hasChildren}
                      <span aria-hidden="true">·</span>
                      <span>carries {node.child_branch_names.length} above</span>
                    {/if}
                    {#if facts && facts.lastCommitTimestamp > 0}
                      <span aria-hidden="true">·</span>
                      <span title={facts.lastSummary}>
                        {$timestampFormat.text(facts.lastCommitTimestamp)}{facts.lastAuthor ? ` by ${facts.lastAuthor}` : ""}
                      </span>
                    {/if}
                  </div>
                </div>
              </div>

              <div class="flex items-center gap-1.5 shrink-0">
                {#if node.parent_branch_name}
                  {@const plan = cascadePlan(stackNodes, node.branch_name)}
                  <button
                    onclick={() => restack(node)}
                    disabled={restackingKey !== null}
                    class="gp-btn"
                    data-size="sm"
                    title="Rebase {node.branch_name} onto {node.parent_branch_name}{plan.length > 1
                      ? `, then the ${plan.length - 1} branch${plan.length === 2 ? '' : 'es'} stacked above it`
                      : ''}"
                  >
                    {#if restackingKey === node.branch_name}
                      <RefreshCw size={12} class="animate-spin" />
                    {/if}
                    <span>
                      {#if restackingKey === node.branch_name}
                        Updating…
                      {:else if plan.length > 1}
                        <span class="inline-flex items-center gap-1"><ArrowUpFromLine size={11} />Update {plan.length}</span>
                      {:else}
                        Restack
                      {/if}
                    </span>
                  </button>
                {/if}
                {#if !isCurrent}
                  <button
                    onclick={() => void checkout(node.branch_name)}
                    disabled={restackingKey !== null}
                    class="gp-btn"
                    data-size="sm"
                  >
                    Checkout
                  </button>
                {/if}
              </div>
            </div>
          </li>
        {/each}
      </ul>

      <!-- Said on every populated stack, not only on the empty one: a reader
           looking at three branches has no way to tell that a fourth dropped
           out of the tree when its parent moved. -->
      <p class="mt-3 flex items-start gap-1.5 text-micro leading-relaxed text-textMuted">
        <Info size={11} class="mt-px shrink-0" />
        <span>
          A branch appears here as a child only while it sits on its parent's current tip. Git records no
          “cut from” link, so a branch left behind by a rebase of its parent shows up as its own root, not as a
          stale child.
        </span>
      </p>
    </div>
  {:else if isLoading}
    <Skeleton variant="card" count={2} />
    <p class="sr-only">Loading stack hierarchy…</p>
  {:else if !loadError}
    <div class="flex-1 flex">
      <EmptyState
        icon={Layers}
        title="No branch sits on another"
        hint="Every branch here forks straight off the default branch, or below the loaded history. Branches stacked on one another appear as a tree."
      />
    </div>
  {/if}

  {#if submitModalOpen}
    <section class="gp-card p-4 space-y-3" data-testid="stack-submit-preview">
      <div class="flex items-center justify-between gap-2">
        <h3 class="gp-label flex items-center gap-1.5">
          <Send size={12} class="text-accent" />
          <span>{submitMode === "submit" ? "Submit Stack Preview" : "Sync Stack After Merge"}</span>
        </h3>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Close stack sync preview"
          onclick={() => (submitModalOpen = false)}
        >
          <X size={13} />
        </button>
      </div>

      {#if submitLoading}
        <Skeleton variant="text" count={3} />
      {:else if submitMode === "submit" && stackSubmitPlan && stackSubmitPlan.items.length > 0}
        <div class="text-meta font-mono text-textMuted">
          Chain: {stackSubmitPlan.root_branch} ← {stackSubmitPlan.items.map((i) => i.branch).join(" ← ")}
        </div>

        <div class="space-y-2">
          {#each stackSubmitPlan.items as item (item.branch)}
            <div class="rounded-lg bg-background p-2.5 space-y-1.5">
              <div class="flex items-center justify-between gap-2 flex-wrap">
                <span class="font-mono text-xs text-textPrimary">
                  {item.branch} <span class="text-textMuted">→ {item.base_branch}</span>
                </span>
                <div class="flex items-center gap-1.5">
                  {#if item.needs_push}
                    <span class="gp-chip font-mono" data-tone="warn">
                      {item.force_push ? "force-with-lease" : "push"}
                    </span>
                  {/if}
                  {#if item.action === "create"}
                    <span class="gp-chip font-mono" data-tone="accent">create PR</span>
                  {:else if item.action === "update_base"}
                    <span class="gp-chip font-mono" data-tone="warn">
                      auto-retarget #{item.existing_pr?.number} ({item.existing_pr?.base_ref} → {item.base_branch})
                    </span>
                  {:else}
                    <span class="gp-chip font-mono" data-tone="ok">
                      <Check size={10} /> #{item.existing_pr?.number} in sync
                    </span>
                  {/if}
                </div>
              </div>
              {#if item.action === "create"}
                <input
                  type="text"
                  class="gp-field w-full text-xs"
                  aria-label="PR title for {item.branch}"
                  bind:value={stackPrTitles[item.branch]}
                />
              {/if}
            </div>
          {/each}
        </div>

        <div class="flex items-center gap-4 flex-wrap text-meta">
          <Checkbox
            checked={pushBeforeCreate}
            onchange={(next) => (pushBeforeCreate = next)}
            label="Push diverged and unpushed branches first"
          />
          <Checkbox
            checked={stackPrDraft}
            onchange={(next) => (stackPrDraft = next)}
            label="Create new PRs as draft"
          />
        </div>

        {#if submitProgress}
          <div class="gp-notice" data-tone="info" role="status">{submitProgress}</div>
        {/if}
        {#if submitNotice}
          <div class="gp-notice" data-tone="info" role="status">{submitNotice}</div>
        {/if}
        {#if submitError}
          <div class="gp-notice" data-tone="danger" role="alert">{submitError}</div>
        {/if}

        <div class="flex items-center justify-end gap-2">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => (submitModalOpen = false)}>
            Close
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={submitSyncing}
            data-testid="stack-submit-execute-btn"
            onclick={() => void runStackOperation(false)}
          >
            <Send size={11} />
            <span>{submitSyncing ? "Submitting stack…" : "Submit Stack"}</span>
          </button>
        </div>
      {:else if submitMode === "sync" && stackSyncPlan}
        <div class="space-y-2 text-meta">
          {#if stackSyncPlan.merged_branches.length > 0}
            <div class="font-mono text-textPrimary">
              Merged parent PRs: {stackSyncPlan.merged_branches.join(", ")}
            </div>
          {/if}
          {#if stackSyncPlan.retargets.length > 0}
            <div class="space-y-1">
              <div class="gp-label">PR Base Retargets</div>
              {#each stackSyncPlan.retargets as step (step.branch)}
                <div class="rounded-lg bg-background p-2 font-mono text-xs flex items-center justify-between gap-2">
                  <span>{step.branch}</span>
                  <span class="gp-chip" data-tone="warn">
                    {step.pr_number ? `#${step.pr_number} ` : ""}{step.old_base} → {step.new_base}
                  </span>
                </div>
              {/each}
            </div>
          {/if}
          {#if stackSyncPlan.restacks.length > 0}
            <div class="space-y-1">
              <div class="gp-label">Local Restacks</div>
              {#each stackSyncPlan.restacks as step (step.branch)}
                <div class="rounded-lg bg-background p-2 font-mono text-xs">
                  {step.branch} → onto {step.onto}
                </div>
              {/each}
            </div>
          {/if}
          {#if stackSyncPlan.pushes.length > 0}
            <div class="space-y-1">
              <div class="gp-label">Safe Pushes</div>
              {#each stackSyncPlan.pushes as step (step.branch)}
                <div class="rounded-lg bg-background p-2 font-mono text-xs flex items-center justify-between gap-2">
                  <span>{step.branch}</span>
                  <span class="gp-chip" data-tone="warn">
                    {step.force_push ? "force-with-lease" : "push"}
                  </span>
                </div>
              {/each}
            </div>
          {/if}
          {#if stackSyncPlan.retargets.length === 0 && stackSyncPlan.restacks.length === 0 && stackSyncPlan.pushes.length === 0}
            <p class="text-textMuted">No merged parents or drifted bases detected.</p>
          {/if}
        </div>

        {#if submitProgress}
          <div class="gp-notice" data-tone="info" role="status">{submitProgress}</div>
        {/if}
        {#if submitNotice}
          <div class="gp-notice" data-tone="info" role="status">{submitNotice}</div>
        {/if}
        {#if submitError}
          <div class="gp-notice" data-tone="danger">{submitError}</div>
        {/if}

        <div class="flex items-center justify-end gap-2">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => (submitModalOpen = false)}>
            Close
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={submitSyncing}
            data-testid="stack-sync-execute-btn"
            onclick={() => void runStackOperation(false)}
          >
            <RefreshCw size={11} class={submitSyncing ? "animate-spin" : ""} />
            <span>{submitSyncing ? "Syncing stack…" : "Sync Stack"}</span>
          </button>
        </div>
      {:else}
        <p class="text-meta text-textMuted">No stacked branches to submit.</p>
      {/if}
    </section>
  {/if}

  {#if unplaced.length > 0}
    <div>
      <h3 class="gp-label mb-1.5">
        On no stack ({unplaced.length})
      </h3>
      <p class="text-micro text-textMuted mb-2">
        These local branches met no other branch's tip on their first-parent walk — they fork off
        {stackDefaultBranch ?? "the default branch"} directly, or below the history this scan loaded.
      </p>
      <div class="flex flex-wrap gap-1.5">
        {#each unplaced as name, i (`${i}:${name}`)}
          <button
            type="button"
            class="gp-chip cursor-pointer font-mono hover:text-accent"
            disabled={restackingKey !== null}
            onclick={() => void checkout(name)}
            title="Checkout {name}"
          >
            {name}
          </button>
        {/each}
      </div>
    </div>
  {/if}
</PageBody>
