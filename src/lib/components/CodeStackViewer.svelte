<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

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
    hasBranchesAbove,
    rootlessBranches,
    stackBranchFacts,
    stackTreeRows,
    unresolvedStackNotice,
  } from "../stack/tree";
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore, type MutationTarget } from "../stores/repoStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { harnessStore, type Guarded } from "../stores/harnessStore";
  import {
    askAndRestack,
    describeRestacks,
    describeStaying,
    parseProposal,
    type AgreedRestack,
    type MovedBranch,
    type RestackProposal,
    type StackRestack,
    type StackRestackPlan,
  } from "../workbench/postLandRestack";
  import { askConfirm, askText } from "../stores/modalStore";
  import { displayName } from "../repos/paths";
  import Checkbox from "./Checkbox.svelte";
  import { invoke } from "../ipc/invoke";
  import Layers from "@lucide/svelte/icons/layers";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import ArrowUpFromLine from "@lucide/svelte/icons/arrow-up-from-line";
  import CircleAlert from "@lucide/svelte/icons/circle-alert";
  import Info from "@lucide/svelte/icons/info";
  import Send from "@lucide/svelte/icons/send";
  import Check from "@lucide/svelte/icons/check";
  import X from "@lucide/svelte/icons/x";
  import {
    createdPullRequest,
    fillStackTables,
    planStackPrChain,
    describeStackForcePush,
    stackCreateAction,
    stackPushDestinations,
    stackSyncRefusal,
    stackReadNote,
    stackRetargetAction,
    type StackPrPlan,
    type StackPrPlanItem,
  } from "../stack/submitStack";
  import { changePage, compareRef, explainRefusal } from "../github/manviRefusal";
  import { invalidateGitHubContext, readGitHubContext } from "../ipc/githubContext";
  import type { GitHubContext, GitHubWriteTarget, PrAction, PullRequestDetail } from "../github/types";
  import { checkPullRequestCreate, elsewhereNotice, readPushDestination, readWriteTarget, repositoryRef } from "../github/prActions";
  import type { PushDestination } from "../repos/remotes";
  import { localBranchPullRequests } from "../github/branchPullRequests";
  import { currentPullRequests } from "../github/currentPullRequests";
  import PullRequestChip from "./github/PullRequestChip.svelte";
  import { toastStore } from "../stores/toastStore";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { reportPanelError } from "../diagnostics/report";
  import { timestampFormat } from "../ui/timestampFormat";
  import { describeError, describeFailure } from "../ui/copy/describeFailure";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import PageBody from "./PageBody.svelte";
  import SettledFiles from "./SettledFiles.svelte";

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
  /** Branches the last restack left where they were, with the reason. */
  let restackLeftOut = $state<string | null>(null);
  /** The branches the last restack moved, each with the files settled by rule on it. */
  let restackMoved = $state<MovedBranch[]>([]);
  /** Why nothing can be restacked here, or null. */
  let restackUnavailable = $state<string | null>(null);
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
  // Identity-compared: the store keeps the branch array until it changes, so
  // the stack facts are not re-walked on every keystroke-driven publish.
  const repoBranches = $derived($repoStore.branches);
  const unplaced = $derived(
    rootlessBranches(stackNodes, repoBranches, stackDefaultBranch ?? ""),
  );

  const pullRequestOf = $derived(
    localBranchPullRequests($currentPullRequests.byHead, $repoStore.branches, {
      defaultBranch: $repoStore.defaultBranch,
      remote: $currentPullRequests.read?.remote,
    }),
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
      const facts = stackBranchFacts(row.node.branch_name, repoBranches);
      return facts !== null && facts.behindBase > 0;
    }),
  );

  // 1-Click Submit / Sync Stack chained PRs state.
  let submitModalOpen = $state(false);
  let submitLoading = $state(false);
  let submitSyncing = $state(false);
  let submitError = $state<string | null>(null);
  let submitProgress = $state<string | null>(null);
  let submitNotice = $state<string | null>(null);
  /** What the plan on screen could not see of GitHub; stands as long as the plan does. */
  let submitReadNote = $state<string | null>(null);
  let stackPrPlan = $state<StackPrPlan | null>(null);
  /** Where the plan's pull requests go; its actions go nowhere else. */
  let stackPrTarget = $state<GitHubWriteTarget | null>(null);
  let stackPrRemotes: GitHubContext["remotes"];
  /** The pull requests this preview has opened, so that running it again after a failure doesn't open them twice. */
  let stackPrCreated = new Map<string, { number: number; url: string }>();
  let stackPrTitles = $state<Record<string, string>>({});
  let stackPrDraft = $state(false);
  let pushBeforeCreate = $state(true);
  /** Off until the person turns it on for the plan on screen. */
  let allowForcePush = $state(false);

  const hasSubmittableStack = $derived(
    stackNodes.some((node) => node.parent_branch_name !== null),
  );

  async function openSubmitStackPreview() {
    const repoPath = $repoStore.currentPath;
    if (!repoPath || !hasSubmittableStack) return;
    submitModalOpen = true;
    submitLoading = true;
    submitError = null;
    submitNotice = null;
    submitReadNote = null;
    try {
      let existingPrs: GitHubContext["pull_requests"] = [];
      let target = await readWriteTarget(repoPath).catch(() => null);
      try {
        const ctx = await readGitHubContext<GitHubContext>(repoPath);
        // Pull request numbers from a listing of another repository would be
        // retargeted in this one.
        if (!ctx.owner || repositoryRef(ctx.host, ctx.owner, ctx.repo) !== target?.repository) target = null;
        existingPrs = ctx.pull_requests ?? [];
        stackPrRemotes = ctx.remotes;
        submitReadNote = stackReadNote(ctx);
      } catch (error) {
        target = null;
        submitReadNote = stackReadNote(null, describeError(error, "stack"));
      }
      const plan = planStackPrChain(
        stackNodes,
        stackDefaultBranch ?? "main",
        $repoStore.branches,
        existingPrs,
        $repoStore.currentBranch || null,
      );
      stackPrPlan = plan;
      stackPrTarget = target;
      stackPrCreated = new Map();
      allowForcePush = false;
      const titles: Record<string, string> = {};
      for (const item of plan.items) {
        titles[item.branch] = item.suggestedTitle;
      }
      stackPrTitles = titles;
    } finally {
      submitLoading = false;
    }
  }

  /** Sends one pull-request action of a sync. The preview the person ran it from named it. */
  async function sendPrAction(repoPath: string, repository: string, action: PrAction, label: string, head?: string | null): Promise<string> {
    const kind = `pr-${action.kind}`;
    try {
      const res = await invoke<Guarded<string>>("cmd_github_pr_action", { repoPath, action, repository });
      harnessStore.recordVerdict(res.policy, repoPath);
      harnessStore.recordAction({ repoPath, kind, label, ok: true, verdict: res.policy });
      return res.output;
    } catch (error) {
      harnessStore.recordAction({ repoPath, kind, label, ok: false });
      throw explainRefusal(error, changePage(repository, action.kind === "create" ? { ...action, head } : action));
    }
  }

  async function executeSubmitStack() {
    const repoPath = $repoStore.currentPath;
    const plan = stackPrPlan;
    if (!repoPath || !plan || submitSyncing) return;
    // Pushes go to the repository this started on, even if the tab changes mid-run.
    const target = repoStore.captureTarget() ?? undefined;
    const repository = stackPrTarget?.repository ?? "";
    if (!repository) {
      // Before the first push: a sync that cannot open its pull requests must
      // not leave the branches published.
      submitError = "Waylode couldn't confirm which GitHub repository this stack goes to, so nothing was pushed or changed. Close this and open stack sync again.";
      return;
    }
    const push = pushBeforeCreate;
    const refusal = stackSyncRefusal(plan, { push, force: allowForcePush });
    if (refusal) {
      submitError = refusal;
      return;
    }
    submitSyncing = true;
    submitError = null;
    submitNotice = null;
    let createdCount = 0;
    let pushedCount = 0;
    let retargetedCount = 0;
    const created = stackPrCreated;

    try {
      // One branch that would be refused refuses the sync, before any is pushed.
      const pushedTo = push
        ? await stackPushDestinations(plan, (branch, remote) => readPushDestination(repoPath, branch, true, remote))
        : new Map<string, PushDestination>();
      const createAction = (item: StackPrPlanItem) =>
        stackCreateAction(plan, item, created, {
          title: stackPrTitles[item.branch],
          draft: stackPrDraft,
          pushedTo: pushedTo.get(item.branch)?.remote,
        });
      const forcePush = push ? describeStackForcePush(plan) : null;
      if (forcePush && !(await askConfirm(forcePush))) return;
      // Every pull request is checked before the first push, so a refusal
      // leaves none of the stack published. One that is moved to another base
      // needs that base in the same repository, as a new one does.
      for (const item of plan.items) {
        const action = item.action === "create" && !created.has(item.branch) ? createAction(item) : stackRetargetAction(item);
        if (!action) continue;
        submitProgress = `Checking ${item.branch} → ${item.baseBranch}…`;
        await checkPullRequestCreate(repoPath, repository, action, {
          remote: pushedTo.get(item.baseBranch)?.remote,
          inStack: plan.items.some((each) => each.branch === item.baseBranch),
        });
      }
      for (const item of plan.items) {
        const to = pushedTo.get(item.branch);
        if (to) {
          submitProgress = `Pushing ${item.branch}…`;
          // Through the store, which files the policy verdict and the action
          // with the harness and offers a push past a secret-scan refusal. A
          // force push names the remote it rewrites, as the person agreed to. A
          // plain one goes where it was going when it was checked, or nowhere.
          const pushed = item.rewrites
            ? await repoStore.push(item.rewrites.remote, item.branch, true, target)
            : await repoStore.push(to.remote, item.branch, false, target, to);
          if (!pushed.ok) throw pushed.cause ?? new Error(pushed.error ?? `Failed to push ${item.branch}.`);
          pushedCount += 1;
        }
        if (item.action === "create" && !created.has(item.branch)) {
          submitProgress = `Creating PR for ${item.branch} → ${item.baseBranch}…`;
          const action = createAction(item);
          const output = await sendPrAction(repoPath, repository, action, `pr create ${item.branch} -> ${item.baseBranch}`, compareRef(item.branch, stackPrRemotes, action.head_remote));
          const pr = createdPullRequest(output);
          if (pr) created.set(item.branch, pr);
          createdCount += 1;
        }
        const retarget = stackRetargetAction(item);
        if (retarget) {
          submitProgress = `Retargeting #${retarget.number} to ${item.baseBranch}…`;
          await sendPrAction(repoPath, repository, retarget, `pr edit #${retarget.number} base ${item.baseBranch}`);
          retargetedCount += 1;
        }
      }
      submitProgress = "Updating the stack tables…";
      const tables = await fillStackTables(plan, created, {
        read: (number) => invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number }),
        edit: (action) => sendPrAction(repoPath, repository, action, `pr edit #${action.number} stack table`),
      });
      invalidateGitHubContext(repoPath);
      await repoStore.refresh();
      await loadStack(repoPath);
      const summary = [
        pushedCount > 0 ? `Pushed ${pushedCount} branch(es)` : null,
        createdCount > 0 ? `Created ${createdCount} chained PR(s)` : null,
        retargetedCount > 0 ? `Retargeted ${retargetedCount} PR(s)` : null,
        tables.updated > 0 ? `Updated ${tables.updated} stack table(s)` : null,
      ]
        .filter(Boolean)
        .join(" · ");
      submitNotice = summary || (tables.failed.length > 0 ? null : "Stack is already in sync.");
      if (submitNotice) toastStore.info(submitNotice);
      if (tables.failed.length > 0) {
        throw new Error(`Couldn't update the stack table of ${tables.failed.join("; ")}`);
      }
    } catch (err) {
      // What went through before the failure is on GitHub.
      invalidateGitHubContext(repoPath);
      submitError = reportPanelError("stack", err);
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

  async function checkout(branch: string) {
    const outcome = await repoStore.checkoutBranch(branch);
    reportFailure(outcome, `Couldn't check out ${branch}`);
  }

  /**
   * Moves `branch` onto another one and carries every branch above it along.
   *
   * The backend plans all of it before the first rewrite, because that is the last
   * moment the fork points exist: once a parent has moved, the commit its children
   * were cut from is no longer reachable from it. That plan is what the question
   * shows and what then runs. Each step is gated on its own and moves all of its
   * branches or none, so a failure part-way leaves a repository whose state this
   * can describe exactly, and does, on whatever repository the view is by then.
   */
  async function restack({ branch, onto, forkPoint }: RestackProposal) {
    const repoPath = $repoStore.currentPath;
    // The repository the click was made in, held across the question and every step.
    const target = repoStore.captureTarget();
    if (!repoPath || !target) return;
    if (restackingKey !== null) return;
    restackGuard?.cancel();
    const guard = createAsyncGuard();
    restackGuard = guard;
    const isHere = () => guard.isLive() && $repoStore.currentPath === repoPath;
    const elsewhere = (told: string) => `${displayName(repoPath)}: ${told}`;
    restackingKey = branch;
    // The red banner from the previous attempt must not imply this attempt
    // already failed; clear before the await, not only on success.
    restackError = null;
    restackLeftOut = null;
    restackMoved = [];
    let plans: StackRestackPlan[] = [];
    const done: StackRestack[] = [];
    try {
      const asked = await askAndRestack({
        plan: async () => {
          const args = { repoPath, branch, onto, forkPoint, above: true };
          plans = await invoke<StackRestackPlan[]>("cmd_plan_restack", args);
          return plans;
        },
        confirm: async (message, branches) => {
          const agreed = await askConfirm({
            title: branches === 1 ? "Restack branch" : "Update stack",
            message,
            confirmLabel: branches === 1 ? "Restack" : `Restack ${branches} branches`,
          });
          if (agreed && !isHere()) {
            toastStore.warning(elsewhere("nothing was restacked, because another repository was opened."));
          }
          return agreed && isHere();
        },
        restack: (plan, agreed) => {
          restackProgress = `${done.length + 1} of ${plans.length}: ${plan.branch} onto ${plan.onto}`;
          return runStep(target, plan, agreed);
        },
        finished: (one) => {
          done.push(one);
          return isHere();
        },
      });
      if (asked.declined) return;
      const told = describeRestacks(plans, done, null);
      const complete = done.length === plans.length && done.every((one) => !one.note);
      const shown = isHere() ? told : elsewhere(told);
      if (complete) toastStore.success(shown);
      else toastStore.warning(shown);
      if (!isHere()) return;
      restackLeftOut = describeStaying(plans);
      restackMoved = done.flatMap((one) => one.moved);
      await repoStore.refresh();
      if (!isHere()) return;
      await loadStack(repoPath);
    } catch (err) {
      // What moved and what did not. A cascade that rewrote two of four
      // branches and then stopped leaves a repository in a state the reader
      // has to know about: reporting only the error would describe it as if
      // nothing had happened.
      const told = describeRestacks(plans, done, reportPanelError("stack", err));
      if (!isHere()) {
        toastStore.error(elsewhere(told));
        return;
      }
      restackError = told;
      restackMoved = done.flatMap((one) => one.moved);
      // Even the step that failed can have moved branches, and a stale tree is what
      // a second click would plan from.
      await repoStore.refresh();
      if (isHere()) await loadStack(repoPath);
    } finally {
      restackingKey = null;
      restackProgress = null;
    }
  }

  /** Takes over what an agent has proposed, or what the person types. */
  async function restackProposal() {
    const repoPath = $repoStore.currentPath;
    const line = await askText({
      title: "Restack onto another branch",
      message:
        "Paste an agent's proposal, or write: branch onto target.\n" +
        "With \"after\" and a full commit ID, only the commits after that one move.",
      placeholder: "feat/child onto main",
      confirmLabel: "Show the plan",
      validate: (text) =>
        parseProposal(text) ? null : "Write it as: branch onto target, or: branch onto target after commit.",
    });
    const proposal = line === null ? null : parseProposal(line);
    // A proposal is for the repository it was asked in.
    if (proposal && $repoStore.currentPath === repoPath) await restack(proposal);
  }

  /** One gated restack. The store journals it, with its verdict, whichever way it settles. */
  async function runStep(
    target: MutationTarget,
    plan: StackRestackPlan,
    agreed: AgreedRestack,
  ): Promise<StackRestack> {
    const outcome = await repoStore.restackBranch(plan, agreed, target, true);
    if (!outcome.ok) throw outcome.cause ?? new Error(outcome.error);
    if (!outcome.output) throw new Error(`Restacking ${plan.branch} gave no answer.`);
    return outcome.output;
  }

  /** Asked once per repository: whether the installed Git can restack at all. */
  async function checkRestack(repoPath: string) {
    restackUnavailable = null;
    try {
      const why = await invoke<string | null>("cmd_restack_unavailable", { repoPath });
      if ($repoStore.currentPath === repoPath) restackUnavailable = why;
    } catch (err) {
      if ($repoStore.currentPath === repoPath) restackUnavailable = reportPanelError("stack", err);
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
    const repo = $currentRepoPath;
    untrack(() => {
      restackMoved = [];
      if (repo) void checkRestack(repo);
      else restackUnavailable = null;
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
        onclick={() => void openSubmitStackPreview()}
        disabled={isLoading || restackingKey !== null || !hasSubmittableStack}
        data-testid="stack-submit-sync-btn"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        title="Compute branch chain, preview PR creation/updates, and submit chained PRs"
      >
        <Send size={12} />
        <span>Submit / Sync Stack</span>
      </button>
      <button
        type="button"
        onclick={() => void restackProposal()}
        disabled={isLoading || restackingKey !== null || restackUnavailable !== null}
        data-testid="stack-restack-onto-btn"
        class="gp-btn"
        data-size="sm"
        title={restackUnavailable ?? "Move a branch, with everything above it, onto another one. Shows the plan first."}
      >
        <ArrowUpFromLine size={12} />
        <span>Restack onto…</span>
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

  {#if restackUnavailable && stackNodes.some((node) => node.parent_branch_name !== null)}
    <div role="status" class="gp-notice" data-testid="stack-restack-unavailable">
      Nothing can be restacked here: {restackUnavailable}
    </div>
  {/if}

  {#if restackLeftOut}
    <div role="status" class="gp-notice" data-testid="stack-left-out">{restackLeftOut}</div>
  {/if}

  {#if restackError}
    <div role="alert" class="gp-notice" data-tone="danger">{restackError}</div>
  {/if}

  {#each restackMoved as move, at (at)}
    <SettledFiles files={move.settled} branch={move.branch} />
  {/each}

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
          {@const pr = pullRequestOf(node.branch_name)}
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
                    {#if pr}<PullRequestChip {pr} repoPath={$currentRepoPath ?? ""} />{/if}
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
                  {@const onto = node.parent_branch_name}
                  {@const above = hasBranchesAbove(stackNodes, node.branch_name)}
                  <button
                    onclick={() => restack({ branch: node.branch_name, onto, forkPoint: null })}
                    disabled={restackingKey !== null || restackUnavailable !== null}
                    class="gp-btn"
                    data-size="sm"
                    title="Restack {node.branch_name} onto {node.parent_branch_name}{above
                      ? ', then what is stacked above it'
                      : ''}"
                  >
                    {#if restackingKey === node.branch_name}
                      <RefreshCw size={12} class="animate-spin" />
                    {/if}
                    <span>
                      {#if restackingKey === node.branch_name}
                        Updating…
                      {:else if above}
                        <span class="inline-flex items-center gap-1"><ArrowUpFromLine size={11} />Update stack</span>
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

        {#if submitReadNote}
          <div class="gp-notice" data-tone="unknown" role="status" data-testid="stack-submit-read-note">{submitReadNote}</div>
        {/if}

        <div class="space-y-2">
          {#each stackPrPlan.items as item (item.branch)}
            <div class="rounded-lg bg-background p-2.5 space-y-1.5">
              <div class="flex items-center justify-between gap-2 flex-wrap">
                <span class="font-mono text-xs text-textPrimary">
                  {item.branch} <span class="text-textMuted">→ {item.baseBranch}</span>
                </span>
                <div class="flex items-center gap-1.5">
                  {#if item.needsPush}
                    <span class="gp-chip font-mono" data-tone={item.rewrites ? "danger" : "warn"}>{item.rewrites ? "force push" : "push"}</span>
                  {/if}
                  {#if item.existingPr}
                    <PullRequestChip pr={item.existingPr} repoPath={$currentRepoPath ?? ""} />
                  {/if}
                  {#if item.action === "create"}
                    <span class="gp-chip font-mono" data-tone="accent">create PR</span>
                  {:else if item.action === "update_base"}
                    <span class="gp-chip font-mono" data-tone="warn">
                      retarget {item.existingPr?.base_ref} → {item.baseBranch}
                    </span>
                  {:else}
                    <span class="gp-chip font-mono" data-tone="ok">
                      <Check size={10} /> in sync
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
            label="Push unpushed branches first"
          />
          {#if stackPrPlan.items.some((item) => item.rewrites)}
            <Checkbox
              checked={allowForcePush}
              disabled={!pushBeforeCreate}
              onchange={(next) => (allowForcePush = next)}
              label="Force push rewritten branches (replaces their history on the remote)"
            />
          {/if}
          <Checkbox
            checked={stackPrDraft}
            onchange={(next) => (stackPrDraft = next)}
            label="Create new PRs as draft"
          />
        </div>

        <p class="text-meta text-textMuted">
          Pull requests are opened and retargeted on GitHub under your account. The stack table in a description is brought up to date; one that lists branches above this chain, or a description without one, is left as it is.
        </p>

        {#if submitProgress}
          <div class="gp-notice" data-tone="info" role="status">{submitProgress}</div>
        {/if}
        {#if submitNotice}
          <div class="gp-notice" data-tone="info" role="status">{submitNotice}</div>
        {/if}
        {#if submitError}
          <div class="gp-notice whitespace-pre-line" data-tone="danger" role="alert">{submitError}</div>
        {/if}

        {#if elsewhereNotice(stackPrTarget)}
          <div class="gp-notice" data-tone="warn" role="status" data-testid="stack-submit-target">{elsewhereNotice(stackPrTarget)}</div>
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
