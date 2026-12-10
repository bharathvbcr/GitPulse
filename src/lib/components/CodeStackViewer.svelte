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
  import { invoke } from "../ipc/invoke";
  import {
    Layers,
    GitBranch,
    GitMerge,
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
  import {
    buildStackNavigationTable,
    planPostMergeSync,
    planStackPrChain,
    upsertStackNavigationBody,
    type StackPrPlan,
  } from "../stack/submitStack";
  import type { DeadbranchScanResult, StaleBranchInfo } from "../branches/types";
  import {
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    forgePrShortNoun,
    readForgePrBody,
    runForgePrAction,
    type ForgeRepoRef,
  } from "../forge/client";
  import { invalidateGitHubContext, readGitHubContext } from "../ipc/githubContext";
  import type { GitHubContext, PrAction, PullRequestInfo } from "../github/types";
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

  // 1-Click Submit / Sync Stack chained PRs/MRs state.
  let submitModalOpen = $state(false);
  let submitLoading = $state(false);
  let submitSyncing = $state(false);
  let submitPhase = $state<"pass1" | "pass2" | null>(null);
  let submitError = $state<string | null>(null);
  let submitProgress = $state<string | null>(null);
  let submitNotice = $state<string | null>(null);
  let stackPrPlan = $state<StackPrPlan | null>(null);
  let stackPrTitles = $state<Record<string, string>>({});
  let stackPrDraft = $state(false);
  let pushBeforeCreate = $state(true);
  let forcePushWithLease = $state(false);
  let detectedForge = $state<ForgeRepoRef | null>(null);

  // Post-merge stack sync state.
  let syncingMerged = $state(false);
  let syncMergedNotice = $state<string | null>(null);

  const forgeLabel = $derived(detectedForge ? forgeKindLabel(detectedForge.kind) : "GitHub");
  const prNoun = $derived(detectedForge ? forgePrNoun(detectedForge.kind) : "Pull Request");
  const prShort = $derived(detectedForge ? forgePrShortNoun(detectedForge.kind) : "PR");

  const hasSubmittableStack = $derived(
    stackNodes.some((node) => node.parent_branch_name !== null),
  );

  async function fetchStackForgeContext(repoPath: string): Promise<{
    forge: ForgeRepoRef | null;
    pullRequests: PullRequestInfo[];
    notice: string | null;
    lookupOk: boolean;
  }> {
    let forge: ForgeRepoRef | null = null;
    try {
      forge = await discoverForgeRemote(repoPath);
    } catch {
      forge = null;
    }
    detectedForge = forge;
    const label = forge ? forgeKindLabel(forge.kind) : "GitHub";
    const shortNoun = forge ? forgePrShortNoun(forge.kind) : "PR";

    try {
      // The unified remote context (`cmd_remote_context`) answers for every forge.
      const ctx = await readGitHubContext<GitHubContext>(repoPath);
      const notice = ctx.prs_error ? `${label} ${shortNoun} lookup partial: ${ctx.prs_error}` : null;
      return {
        forge,
        pullRequests: ctx.pull_requests ?? [],
        notice,
        lookupOk: !ctx.prs_error,
      };
    } catch {
      return {
        forge,
        pullRequests: [],
        notice: `Could not fetch open ${label} ${shortNoun}s; preview assumes no ${shortNoun}s exist yet.`,
        lookupOk: false,
      };
    }
  }

  async function openSubmitStackPreview() {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || !hasSubmittableStack) return;
    submitModalOpen = true;
    submitLoading = true;
    submitError = null;
    submitNotice = null;
    forcePushWithLease = false;
    try {
      const { pullRequests, notice } = await fetchStackForgeContext(repoPath);
      if (notice) submitNotice = notice;
      const plan = planStackPrChain(
        stackNodes,
        stackDefaultBranch ?? "main",
        $repoStore.branches,
        pullRequests,
        $repoStore.currentBranch || null,
      );
      stackPrPlan = plan;
      const titles: Record<string, string> = {};
      for (const item of plan.items) {
        titles[item.branch] = item.suggestedTitle;
      }
      stackPrTitles = titles;
    } finally {
      submitLoading = false;
    }
  }

  async function executeSubmitStack() {
    const repoPath = $repoStore.currentPath;
    const plan = stackPrPlan;
    if (!repoPath || !plan || submitSyncing) return;
    // Pushes go to the repository this started on, even if the tab changes mid-run.
    const target = repoStore.captureTarget() ?? undefined;
    if (pushBeforeCreate && forcePushWithLease && plan.items.some((item) => item.needsPush)) {
      const ok = await askConfirm({
        title: "Force push stack branches",
        message:
          "Force-push rewritten stack branches using --force-with-lease --force-if-includes?\n\nThis overwrites remote history only if no unseen commits were pushed to those branches.",
        confirmLabel: "Force Push with Lease",
        destructive: true,
      });
      if (!ok) return;
    }
    const activeForge = detectedForge;
    const shortNoun = prShort;
    submitSyncing = true;
    submitPhase = "pass1";
    submitError = null;
    submitNotice = null;
    let createdCount = 0;
    let pushedCount = 0;
    let forcePushedCount = 0;
    let retargetedCount = 0;
    let updatedBodiesCount = 0;

    const prLinksByBranch = new Map<string, { number: number; url?: string }>();
    for (const item of plan.items) {
      if (item.existingPr?.number) {
        prLinksByBranch.set(item.branch, {
          number: item.existingPr.number,
          url: item.existingPr.url || undefined,
        });
      }
    }

    const pass1Completed: string[] = [];
    const pass2Completed: string[] = [];

    try {
      // Pass 1: push branches (using force-with-lease for diverged branches),
      // create missing PRs/MRs capturing their numbers/URLs, and retarget stale bases.
      for (const item of plan.items) {
        if (pushBeforeCreate && item.needsPush) {
          // Diverged branches always push with lease; the explicit toggle extends that to every rewritten branch.
          const force = forcePushWithLease || item.pushMode === "force_with_lease";
          submitProgress = `Pass 1/2 — Pushing ${item.branch}${force ? " (force-with-lease)" : ""}…`;
          // Through the store, which files the policy verdict and the action
          // with the harness and offers a push past a secret-scan refusal.
          const pushed = await repoStore.push(undefined, item.branch, force, target);
          if (!pushed.ok) {
            throw pushed.cause ?? new Error(pushed.error ?? `Failed to push ${item.branch}.`);
          }
          pushedCount += 1;
          if (force) forcePushedCount += 1;
        }
        if (item.action === "create") {
          submitProgress = `Pass 1/2 — Creating ${shortNoun} for ${item.branch} → ${item.baseBranch}…`;
          const navTable = buildStackNavigationTable(plan, item.branch, prLinksByBranch, shortNoun);
          const action: PrAction = {
            kind: "create",
            title: (stackPrTitles[item.branch] ?? item.suggestedTitle).trim() || item.branch,
            body: upsertStackNavigationBody("", navTable),
            base: item.baseBranch,
            draft: stackPrDraft,
          };
          const res = await runForgePrAction(repoPath, activeForge, action, item.branch);
          harnessStore.recordVerdict(res.policy, repoPath);
          harnessStore.recordAction({
            repoPath,
            kind: "pr-create",
            label: `${shortNoun.toLowerCase()} create ${item.branch} -> ${item.baseBranch}`,
            ok: true,
            verdict: res.policy,
          });
          if (res.output.number) {
            prLinksByBranch.set(item.branch, {
              number: res.output.number,
              url: res.output.url ?? undefined,
            });
          }
          createdCount += 1;
        } else if (item.action === "update_base" && item.existingPr) {
          submitProgress = `Pass 1/2 — Retargeting ${shortNoun} #${item.existingPr.number} → ${item.baseBranch}…`;
          const action: PrAction = {
            kind: "edit",
            number: item.existingPr.number,
            base: item.baseBranch,
            body: null,
          };
          const res = await runForgePrAction(repoPath, activeForge, action, null);
          harnessStore.recordVerdict(res.policy, repoPath);
          harnessStore.recordAction({
            repoPath,
            kind: "pr-edit",
            label: `${shortNoun.toLowerCase()} retarget #${item.existingPr.number} -> ${item.baseBranch}`,
            ok: true,
            verdict: res.policy,
          });
          retargetedCount += 1;
        }
        pass1Completed.push(item.branch);
      }

      // Pass 2: fetch each PR/MR description and upsert the live stack navigation
      // table so every link is populated with zero `_pending_` cells and author
      // text outside the markers stays intact.
      submitPhase = "pass2";
      for (const item of plan.items) {
        const linked = prLinksByBranch.get(item.branch);
        if (!linked?.number) continue;
        submitProgress = `Pass 2/2 — Updating stack table on ${shortNoun} #${linked.number} (${item.branch})…`;
        const currentBody = await readForgePrBody(repoPath, activeForge, linked.number);
        const navTable = buildStackNavigationTable(plan, item.branch, prLinksByBranch, shortNoun);
        const nextBody = upsertStackNavigationBody(currentBody, navTable);
        if (nextBody.trim() !== currentBody.trim()) {
          const action: PrAction = {
            kind: "edit",
            number: linked.number,
            base: null,
            body: nextBody,
          };
          const res = await runForgePrAction(repoPath, activeForge, action, null);
          harnessStore.recordVerdict(res.policy, repoPath);
          harnessStore.recordAction({
            repoPath,
            kind: "pr-edit",
            label: `${shortNoun.toLowerCase()} stack-table #${linked.number}`,
            ok: true,
            verdict: res.policy,
          });
          updatedBodiesCount += 1;
        }
        pass2Completed.push(item.branch);
      }

      invalidateGitHubContext(repoPath);
      await repoStore.refresh();
      await loadStack(repoPath);
      const summary = [
        pushedCount > 0
          ? `Pushed ${pushedCount} branch(es)${forcePushedCount > 0 ? ` (${forcePushedCount} force-with-lease)` : ""}`
          : null,
        createdCount > 0 ? `Created ${createdCount} chained ${shortNoun}(s)` : null,
        retargetedCount > 0 ? `Retargeted ${retargetedCount} ${shortNoun} base(s)` : null,
        updatedBodiesCount > 0 ? `Updated ${updatedBodiesCount} stack table(s)` : null,
      ]
        .filter(Boolean)
        .join(" · ");
      submitNotice = summary || "Stack is already in sync.";
      toastStore.info(submitNotice);
    } catch (err) {
      const reported = reportPanelError("stack", err);
      const completed = submitPhase === "pass2" ? pass2Completed : pass1Completed;
      const completedSet = new Set(completed);
      const remaining = plan.items
        .map((i) => i.branch)
        .filter((branch) => !completedSet.has(branch));
      const phaseLabel = submitPhase === "pass2" ? "Pass 2 (stack tables)" : "Pass 1 (push/PR mutations)";
      submitError = [
        `${phaseLabel} stopped: ${reported}`,
        completed.length > 0 ? `Completed: ${completed.join(", ")}.` : "No branch completed in this pass.",
        remaining.length > 0 ? `Remaining: ${remaining.join(", ")}. Re-run to finish safely.` : "",
      ]
        .filter(Boolean)
        .join(" ");
    } finally {
      submitSyncing = false;
      submitPhase = null;
      submitProgress = null;
    }
  }

  async function syncMergedStack() {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || syncingMerged || restackingKey !== null) return;
    const target = repoStore.captureTarget() ?? undefined;
    const defaultBranch = stackDefaultBranch ?? "main";
    syncingMerged = true;
    restackError = null;
    syncMergedNotice = null;
    const doneSteps: string[] = [];

    try {
      restackProgress = `Fetching ${defaultBranch}…`;
      const fetched = await repoStore.fetch(undefined, target);
      if (!fetched.ok) {
        throw fetched.cause ?? new Error(fetched.error ?? `Failed to fetch ${defaultBranch}.`);
      }
      if ($repoStore.currentBranch === defaultBranch) {
        restackProgress = `Updating ${defaultBranch}…`;
        const pulled = await repoStore.pull(undefined, defaultBranch, true, target);
        if (!pulled.ok) {
          throw pulled.cause ?? new Error(pulled.error ?? `Failed to update ${defaultBranch}.`);
        }
      }
      await loadStack(repoPath);

      restackProgress = "Scanning merged stack branches…";
      let staleBranches: StaleBranchInfo[] = [];
      try {
        const scan = await invoke<DeadbranchScanResult>("cmd_deadbranch_scan", {
          repoPath,
          config: { merged_only: true, check_squash: true },
        });
        staleBranches = scan.branches ?? [];
      } catch {
        staleBranches = [];
      }

      const { forge, pullRequests, lookupOk } = await fetchStackForgeContext(repoPath);
      const shortNoun = forge ? forgePrShortNoun(forge.kind) : "PR";
      const defaultInfo = $repoStore.branches.find(
        (b) => !b.is_remote && b.name === defaultBranch,
      );
      const rebaseOntoRef =
        defaultInfo?.upstream && defaultInfo.behind_count > 0
          ? defaultInfo.upstream
          : defaultBranch;

      const mergePlan = planPostMergeSync(
        stackNodes,
        defaultBranch,
        $repoStore.branches,
        staleBranches,
        pullRequests,
        { rebaseOntoRef, openPrsKnown: lookupOk },
      );

      if (mergePlan.mergedBranches.length === 0) {
        syncMergedNotice = `Fetched ${defaultBranch}. No merged stack branches detected.`;
        toastStore.info(syncMergedNotice);
        return;
      }

      for (const [index, step] of mergePlan.restackSteps.entries()) {
        restackProgress = `Rebasing ${index + 1} of ${mergePlan.restackSteps.length}: ${step.branch} onto ${step.onto}`;
        await runStep(repoPath, step);
        doneSteps.push(step.branch);
      }

      let retargeted = 0;
      for (const item of mergePlan.retargetPrs) {
        restackProgress = `Retargeting ${shortNoun} #${item.prNumber} (${item.branch}) → ${item.toBase}…`;
        const res = await runForgePrAction(
          repoPath,
          forge,
          { kind: "edit", number: item.prNumber, base: item.toBase, body: null },
          null,
        );
        harnessStore.recordVerdict(res.policy, repoPath);
        harnessStore.recordAction({
          repoPath,
          kind: "pr-edit",
          label: `${shortNoun.toLowerCase()} retarget #${item.prNumber} -> ${item.toBase}`,
          ok: true,
          verdict: res.policy,
        });
        retargeted += 1;
      }

      let deletedCount = 0;
      const confirmedDelete = await askConfirm({
        title: "Delete merged local branches",
        message: [
          `Detected merged stack branch${mergePlan.mergedBranches.length === 1 ? "" : "es"}: ${mergePlan.mergedBranches.join(", ")}.`,
          doneSteps.length > 0 ? `Rebased surviving branches: ${doneSteps.join(", ")}.` : null,
          retargeted > 0 ? `Retargeted ${retargeted} ${shortNoun}(s) onto ${defaultBranch}.` : null,
          "Delete the merged local branch(es) now?",
        ]
          .filter(Boolean)
          .join("\n\n"),
        confirmLabel: `Delete ${mergePlan.mergedBranches.length} branch${mergePlan.mergedBranches.length === 1 ? "" : "es"}`,
        destructive: true,
      });

      if (confirmedDelete) {
        for (const branch of mergePlan.mergedBranches) {
          if ($repoStore.currentBranch === branch) {
            const switched = await repoStore.checkoutBranch(defaultBranch);
            if (!switched.ok) {
              throw new Error(`Could not switch off ${branch} to ${defaultBranch} before deleting.`);
            }
          }
          restackProgress = `Deleting merged branch ${branch}…`;
          const deleted = await repoStore.deleteBranch(branch, false, target);
          if (!deleted.ok) {
            throw deleted.cause ?? new Error(deleted.error ?? `Failed to delete ${branch}.`);
          }
          deletedCount += 1;
        }
      }

      invalidateGitHubContext(repoPath);
      await repoStore.refresh();
      await loadStack(repoPath);
      const summary = [
        `Synced ${mergePlan.mergedBranches.length} merged branch(es)`,
        doneSteps.length > 0 ? `Rebased ${doneSteps.length} child branch(es)` : null,
        retargeted > 0 ? `Retargeted ${retargeted} ${shortNoun}(s) to ${defaultBranch}` : null,
        deletedCount > 0 ? `Deleted ${deletedCount} local branch(es)` : "Kept local merged branches",
      ]
        .filter(Boolean)
        .join(" · ");
      syncMergedNotice = summary;
      toastStore.info(summary);
    } catch (error) {
      const reported = reportPanelError("stack", error);
      restackError = [
        reported,
        doneSteps.length > 0 ? `Rebased before stopping: ${doneSteps.join(", ")}.` : "",
      ]
        .filter(Boolean)
        .join(" ");
    } finally {
      syncingMerged = false;
      restackProgress = null;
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
        onclick={() => void syncMergedStack()}
        disabled={isLoading || restackingKey !== null || syncingMerged || !hasSubmittableStack}
        data-testid="stack-sync-merged-btn"
        class="gp-btn"
        data-size="sm"
        title="Fetch default branch, rebase surviving child branches, retarget PRs/MRs, and clean up merged local branches"
      >
        <GitMerge size={12} />
        <span>{syncingMerged ? "Syncing…" : "Sync Merged"}</span>
      </button>
      <button
        type="button"
        onclick={() => void openSubmitStackPreview()}
        disabled={isLoading || restackingKey !== null || syncingMerged || !hasSubmittableStack}
        data-testid="stack-submit-sync-btn"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        title="Compute branch chain, preview PR/MR creation/updates, and execute two-pass stack sync"
      >
        <Send size={12} />
        <span>Submit / Sync Stack</span>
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

  {#if syncMergedNotice}
    <div class="gp-notice items-center text-meta" data-tone="info" role="status">
      <Check size={13} class="shrink-0 text-accent" />
      <span>{syncMergedNotice}</span>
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
          <span>Submit / Sync Stack Preview</span>
          <span class="gp-chip font-mono" data-tone="neutral" data-testid="stack-forge-badge">
            {forgeLabel} · {prNoun}
          </span>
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
      {:else if stackPrPlan && stackPrPlan.items.length > 0}
        <div class="text-meta font-mono text-textMuted">
          Chain: {stackPrPlan.rootBranch} ← {stackPrPlan.items.map((i) => i.branch).join(" ← ")}
        </div>

        <div class="space-y-2">
          {#each stackPrPlan.items as item (item.branch)}
            <div class="rounded-lg bg-background p-2.5 space-y-1.5">
              <div class="flex items-center justify-between gap-2 flex-wrap">
                <span class="font-mono text-xs text-textPrimary">
                  {item.branch} <span class="text-textMuted">→ {item.baseBranch}</span>
                </span>
                <div class="flex items-center gap-1.5 flex-wrap">
                  {#if item.pushMode === "force_with_lease"}
                    <span
                      class="gp-chip font-mono"
                      data-tone="warn"
                      title="Branch diverged from upstream; pushes with --force-with-lease --force-if-includes"
                    >
                      force-with-lease
                    </span>
                  {:else if item.pushMode === "push"}
                    <span class="gp-chip font-mono" data-tone="warn">push</span>
                  {/if}
                  {#if item.action === "create"}
                    <span class="gp-chip font-mono" data-tone="accent">create {prShort}</span>
                  {:else if item.action === "update_base"}
                    <span
                      class="gp-chip font-mono"
                      data-tone="warn"
                      data-testid="stack-retarget-badge"
                    >
                      retarget #{item.existingPr?.number} ({item.existingPr?.base_ref} → {item.baseBranch})
                    </span>
                  {:else}
                    <span class="gp-chip font-mono" data-tone="ok">
                      <Check size={10} /> #{item.existingPr?.number} in sync
                    </span>
                  {/if}
                </div>
              </div>
              {#if item.action === "create"}
                <input
                  type="text"
                  class="gp-field w-full text-xs"
                  aria-label="{prNoun} title for {item.branch}"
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
            label="Push unpushed / diverged branches first"
          />
          <Checkbox
            checked={forcePushWithLease}
            onchange={(next) => (forcePushWithLease = next)}
            disabled={!pushBeforeCreate}
            testId="stack-submit-force-push-checkbox"
            label="Force-push rewritten branches (--force-with-lease)"
          />
          <Checkbox
            checked={stackPrDraft}
            onchange={(next) => (stackPrDraft = next)}
            label="Create new {prShort}s as draft"
          />
        </div>

        {#if submitSyncing || submitPhase}
          <div class="flex items-center gap-2 text-micro font-mono" data-testid="stack-sync-passes">
            <span
              class="gp-chip"
              data-tone={submitPhase === "pass1" ? "accent" : "ok"}
            >
              Pass 1: Push, Create & Retarget
            </span>
            <span aria-hidden="true" class="text-textMuted">→</span>
            <span
              class="gp-chip"
              data-tone={submitPhase === "pass2" ? "accent" : "neutral"}
            >
              Pass 2: Refresh Stack Tables
            </span>
          </div>
        {/if}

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
            onclick={() => void executeSubmitStack()}
          >
            <Send size={11} />
            <span>{submitSyncing ? "Syncing stack…" : "Execute Stack Sync"}</span>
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
