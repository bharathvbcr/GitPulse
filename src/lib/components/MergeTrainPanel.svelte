<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    Check,
    CheckCircle2,
    Clock,
    FileCode2,
    GitBranch,
    GitMerge,
    Layers,
    Link2,
    Play,
    RefreshCw,
    Rocket,
    Trash2,
    Eye,
  } from "@lucide/svelte";
  import Checkbox from "./Checkbox.svelte";
  import { invoke } from "../ipc/invoke";
  import { toastStore } from "../stores/toastStore";
  import { reportPanelError } from "../diagnostics/report";
  import { formatError } from "../ui/formatError";
  import type { BranchInfo, WorktreeInfo } from "../branches/types";
  import type { GitHubContext, PullRequestInfo } from "../github/types";
  import type { WorktreeMergeBatchResult } from "../workbench/attemptWorktree";
  import {
    buildResolvedProposalTree,
    landResolvedProposalTree,
    loadConflictProposal,
    type ProposalResolutionChoiceInput,
    type ProposalSessionSnapshot,
    type ResolvedProposalTree,
  } from "../diff/conflictSession";
  import {
    dequeueMergeTrainLane,
    enqueueMergeTrainLanes,
    getCiPlaybookStatus,
    getMergeTrainStatus,
    triggerCiPlaybook,
    updateMergeTrainConfig,
  } from "../mergeTrain/client";
  import type {
    CiPlaybookStatusSnapshot,
    MergeTrainLane,
    MergeTrainSnapshot,
  } from "../mergeTrain/types";

  let {
    repoPath,
    worktrees = [],
    eligibleWorktrees = [],
    refreshVersion = 0,
    onBatchLanded,
    onSnapshotChange,
  }: {
    repoPath: string;
    worktrees: WorktreeInfo[];
    eligibleWorktrees: WorktreeInfo[];
    refreshVersion?: number;
    onBatchLanded?: () => Promise<void> | void;
    onSnapshotChange?: (snap: MergeTrainSnapshot | null) => void;
  } = $props();

  let snapshot = $state<MergeTrainSnapshot | null>(null);
  let playbookStatus = $state<CiPlaybookStatusSnapshot | null>(null);
  let localBranches = $state<string[]>([]);
  let linkedPrs = $state<PullRequestInfo[]>([]);
  let loading = $state(false);
  let running = $state(false);
  let error = $state<string | null>(null);
  let batchResult = $state<WorktreeMergeBatchResult | null>(null);

  let selectedLaneBranch = $state<string | null>(null);
  let activeProposalRef = $state<string | null>(null);
  let proposalSnap = $state<ProposalSessionSnapshot | null>(null);
  let proposalChoices = $state<Record<string, ProposalResolutionChoiceInput>>({});
  let proposalLoading = $state(false);
  let proposalLanding = $state(false);
  let proposalError = $state<string | null>(null);
  let resolvedTree = $state<ResolvedProposalTree | null>(null);
  let launchingBranch = $state<string | null>(null);

  const targetBranch = $derived(snapshot?.target_branch ?? "main");
  const verifyInScratch = $derived(snapshot?.verify_in_scratch ?? true);
  const removeWorktrees = $derived(snapshot?.remove_worktrees ?? false);
  const queuedLanes = $derived(snapshot?.lanes ?? []);
  const activeRunCount = $derived(
    queuedLanes.filter((l) => l.status !== "landed").length,
  );

  const unqueuedWorktrees = $derived.by(() => {
    const queuedSet = new Set(queuedLanes.map((l) => l.branch));
    return eligibleWorktrees.filter(
      (w) => w.branch && w.branch !== targetBranch && !queuedSet.has(w.branch),
    );
  });

  const targetPrs = $derived.by(() =>
    linkedPrs.filter((pr) => pr.state === "OPEN"),
  );

  function overlappingFilesForLane(lane: MergeTrainLane): string[] {
    const items = snapshot?.collisions?.items ?? [];
    const matches: string[] = [];
    for (const item of items) {
      const hit = item.worktrees.some(
        (wt) =>
          (lane.worktree_path && wt.path === lane.worktree_path) ||
          (wt.branch && wt.branch === lane.branch),
      );
      if (hit) matches.push(item.path);
    }
    return matches;
  }

  function laneStatusLabel(status: MergeTrainLane["status"]): string {
    switch (status) {
      case "verified_ready":
        return "Verified & Ready";
      case "conflict_paused":
        return "Conflict paused";
      case "landed":
        return "Landed";
      case "held":
        return "Held";
      case "failed":
        return "Failed";
      default:
        return "Queued";
    }
  }

  async function refreshAll(refreshCollisions = true) {
    if (!repoPath) return;
    loading = true;
    error = null;
    try {
      const [trainSnap, pbSnap, branches, ghCtx] = await Promise.all([
        getMergeTrainStatus(repoPath, refreshCollisions),
        getCiPlaybookStatus(repoPath).catch(() => null),
        invoke<BranchInfo[]>("cmd_list_branches", { repoPath }).catch(() => [] as BranchInfo[]),
        invoke<GitHubContext>("cmd_github_context", { repoPath }).catch(() => null),
      ]);
      snapshot = trainSnap;
      playbookStatus = pbSnap;
      const locals = branches.filter((b) => !b.is_remote).map((b) => b.name);
      if (trainSnap.target_branch && !locals.includes(trainSnap.target_branch)) {
        locals.unshift(trainSnap.target_branch);
      }
      localBranches = locals;
      linkedPrs = ghCtx?.pull_requests ?? [];

      const pausedLane = trainSnap.lanes.find((l) => l.proposal_ref);
      if (pausedLane?.proposal_ref) {
        selectedLaneBranch = pausedLane.branch;
        if (activeProposalRef !== pausedLane.proposal_ref) {
          await openProposal(pausedLane.proposal_ref);
        }
      } else if (!selectedLaneBranch && trainSnap.lanes.length > 0) {
        selectedLaneBranch = trainSnap.lanes[0].branch;
      } else if (trainSnap.proposals.length > 0 && !activeProposalRef) {
        await openProposal(trainSnap.proposals[0].ref_name);
      }
    } catch (err) {
      error = reportPanelError("worktrees", err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    onSnapshotChange?.(snapshot);
  });

  $effect(() => {
    void repoPath;
    void refreshVersion;
    untrack(() => {
      void refreshAll(true);
    });
  });

  async function openProposal(refName: string) {
    if (!repoPath || !refName) return;
    activeProposalRef = refName;
    proposalLoading = true;
    proposalError = null;
    resolvedTree = null;
    try {
      const snap = await loadConflictProposal(repoPath, refName);
      proposalSnap = snap;
      const next: Record<string, ProposalResolutionChoiceInput> = {};
      for (const file of snap.files) {
        next[file.file_path] = file.proposed_marker_free
          ? "AcceptProposal"
          : { SessionChoice: "Ours" };
      }
      proposalChoices = next;
    } catch (err) {
      proposalError = formatError(err);
    } finally {
      proposalLoading = false;
    }
  }

  async function onTargetChange(nextTarget: string) {
    if (!repoPath || !nextTarget) return;
    try {
      snapshot = await updateMergeTrainConfig(repoPath, { targetBranch: nextTarget });
    } catch (err) {
      error = reportPanelError("worktrees", err);
    }
  }

  async function onToggleVerify(next: boolean) {
    if (!repoPath) return;
    try {
      snapshot = await updateMergeTrainConfig(repoPath, { verifyInScratch: next });
    } catch (err) {
      error = reportPanelError("worktrees", err);
    }
  }

  async function onToggleRemove(next: boolean) {
    if (!repoPath) return;
    try {
      snapshot = await updateMergeTrainConfig(repoPath, { removeWorktrees: next });
    } catch (err) {
      error = reportPanelError("worktrees", err);
    }
  }

  async function queueWorktree(wt: WorktreeInfo) {
    if (!repoPath || !wt.branch) return;
    try {
      snapshot = await enqueueMergeTrainLanes(repoPath, {
        target_branch: targetBranch,
        lanes: [
          {
            branch: wt.branch,
            worktree_path: wt.path,
            source_oid: wt.head || null,
          },
        ],
        verify_in_scratch: verifyInScratch,
        remove_worktrees: removeWorktrees,
      });
      selectedLaneBranch = wt.branch;
    } catch (err) {
      error = reportPanelError("worktrees", err);
    }
  }

  async function queueAllClean() {
    if (!repoPath || unqueuedWorktrees.length === 0) return;
    try {
      snapshot = await enqueueMergeTrainLanes(repoPath, {
        target_branch: targetBranch,
        lanes: unqueuedWorktrees.map((w) => ({
          branch: w.branch!,
          worktree_path: w.path,
          source_oid: w.head || null,
        })),
        verify_in_scratch: verifyInScratch,
        remove_worktrees: removeWorktrees,
      });
    } catch (err) {
      error = reportPanelError("worktrees", err);
    }
  }

  async function queuePrBranch(pr: PullRequestInfo) {
    if (!repoPath || !pr.head_ref) return;
    try {
      snapshot = await enqueueMergeTrainLanes(repoPath, {
        target_branch: targetBranch,
        lanes: [
          {
            branch: pr.head_ref,
            worktree_path: null,
            source_oid: null,
            pr_number: pr.number,
          },
        ],
        verify_in_scratch: verifyInScratch,
        remove_worktrees: removeWorktrees,
      });
      toastStore.success(`Queued PR #${pr.number} (${pr.head_ref}) into ${targetBranch}.`);
    } catch (err) {
      error = reportPanelError("worktrees", err);
    }
  }

  async function removeLane(branch: string) {
    if (!repoPath) return;
    try {
      snapshot = await dequeueMergeTrainLane(repoPath, branch);
      if (selectedLaneBranch === branch) {
        selectedLaneBranch = snapshot.lanes[0]?.branch ?? null;
      }
    } catch (err) {
      error = reportPanelError("worktrees", err);
    }
  }

  async function runTrain() {
    if (!repoPath || running) return;
    const pending = queuedLanes.filter((l) => l.status !== "landed");
    if (pending.length === 0) return;
    running = true;
    error = null;
    batchResult = null;
    try {
      const lanes = pending.map((l) => {
        const wt = worktrees.find((w) => w.branch === l.branch);
        return {
          worktree_path: l.worktree_path ?? wt?.path ?? null,
          branch: l.branch,
          source_oid: l.source_oid ?? (wt?.head || null),
          squash: false,
          commit_message: null,
          hot_files: null,
          verify_in_scratch: verifyInScratch,
        };
      });
      const res = await invoke<WorktreeMergeBatchResult>("cmd_worktree_merge_batch", {
        repoPath,
        targetBranch,
        lanes,
        removeWorktrees,
      });
      batchResult = res;
      const landedCount = res.outcomes.filter((o) => o.ok).length;
      const failedCount = res.outcomes.length - landedCount;
      if (failedCount === 0) {
        toastStore.success(
          `Landed ${landedCount} lane${landedCount === 1 ? "" : "s"} into ${res.target_branch}.`,
        );
      } else {
        toastStore.warning(`Merge train: ${landedCount} landed, ${failedCount} paused/held.`);
      }
      await refreshAll(true);
      const conflictOut = res.outcomes.find((o) => o.proposal_ref);
      if (conflictOut?.proposal_ref) {
        selectedLaneBranch = conflictOut.branch;
        await openProposal(conflictOut.proposal_ref);
      }
      await onBatchLanded?.();
    } catch (err) {
      error = reportPanelError("worktrees", err);
    } finally {
      running = false;
    }
  }

  function setChoice(filePath: string, choice: ProposalResolutionChoiceInput) {
    proposalChoices = { ...proposalChoices, [filePath]: choice };
    resolvedTree = null;
  }

  function isAcceptProposal(c: ProposalResolutionChoiceInput | undefined): boolean {
    return c === "AcceptProposal";
  }

  function sideChoice(c: ProposalResolutionChoiceInput | undefined): string | null {
    if (c && typeof c === "object" && "SessionChoice" in c && typeof c.SessionChoice === "string") {
      return c.SessionChoice;
    }
    return null;
  }

  async function commitLandAndResume() {
    const snap = proposalSnap;
    if (!repoPath || !snap || proposalLanding) return;
    proposalLanding = true;
    proposalError = null;
    try {
      const resolutions = snap.files.map((file) => ({
        file_path: file.file_path,
        revision: file.snapshot.revision ?? null,
        choice: proposalChoices[file.file_path] ?? ("AcceptProposal" as const),
      }));
      const built = await buildResolvedProposalTree(repoPath, {
        proposal_ref: snap.proposal_ref,
        expected_proposal_commit_oid: snap.proposal_commit_oid,
        target_tip_oid: snap.tip_oid,
        resolutions,
      });
      resolvedTree = built;
      const landed = await landResolvedProposalTree(repoPath, {
        proposal_ref: built.proposal_ref,
        target_branch: targetBranch,
        tree_oid: built.tree_oid,
        expected_target_tip_oid: built.target_tip_oid,
        source_commit_oid: built.source_commit_oid,
        verify_in_scratch: verifyInScratch,
        drop_proposal: true,
      });
      toastStore.success(
        `Landed resolved proposal onto ${landed.output.target_branch} (${landed.output.landed_commit_oid.slice(0, 8)}).`,
      );
      proposalSnap = null;
      activeProposalRef = null;
      resolvedTree = null;
      await refreshAll(true);
      await onBatchLanded?.();
    } catch (err) {
      proposalError = formatError(err);
    } finally {
      proposalLanding = false;
    }
  }

  async function launchPlaybookFix(branch: string, workflowName: string) {
    if (!repoPath || launchingBranch) return;
    launchingBranch = branch;
    try {
      const res = await triggerCiPlaybook(repoPath, {
        branch,
        workflow_name: workflowName,
      });
      playbookStatus = res.status;
      if (res.evaluation.decision === "trigger") {
        toastStore.success(`Queued remediation lane for ${branch}.`);
        await refreshAll(false);
      } else {
        toastStore.warning(`Playbook skipped for ${branch}.`);
      }
    } catch (err) {
      error = reportPanelError("worktrees", err);
    } finally {
      launchingBranch = null;
    }
  }
</script>

<section
  class="mx-1 mb-2 rounded-xl border border-edge-soft bg-surface/60 overflow-hidden"
  data-testid="merge-train-panel"
>
  <!-- Top Workbench Bar -->
  <div class="px-3 py-2 flex flex-wrap items-center justify-between gap-2 bg-surface">
    <div class="flex flex-wrap items-center gap-2 min-w-0">
      <span class="flex items-center gap-1.5 text-body font-semibold text-textPrimary">
        <GitMerge size={14} class="text-accent" />
        <span>Merge Train Coordinator</span>
      </span>
      <span class="h-3.5 w-px bg-edge-soft"></span>
      <label class="flex items-center gap-1.5 text-micro text-textMuted">
        <GitBranch size={12} class="text-accent" />
        <span>Target</span>
        <select
          class="gp-select font-mono text-micro"
          aria-label="Merge train target branch"
          data-testid="merge-train-target-select"
          value={targetBranch}
          onchange={(e) => void onTargetChange((e.currentTarget as HTMLSelectElement).value)}
        >
          {#each localBranches as branch (branch)}
            <option value={branch}>{branch}</option>
          {/each}
        </select>
      </label>
    </div>

    <div class="flex flex-wrap items-center gap-2.5">
      <Checkbox
        label="Verify in scratch"
        checked={verifyInScratch}
        onchange={(next) => void onToggleVerify(next)}
      />
      <Checkbox
        label="Remove worktrees"
        checked={removeWorktrees}
        onchange={(next) => void onToggleRemove(next)}
      />
      <button
        type="button"
        class="gp-icon-btn"
        data-size="sm"
        title="Refresh collision preflight"
        aria-label="Refresh collision preflight"
        disabled={loading}
        onclick={() => void refreshAll(true)}
      >
        <RefreshCw size={12} />
      </button>
      <button
        type="button"
        class="gp-btn flex items-center gap-1.5"
        data-variant="primary"
        data-size="sm"
        data-testid="worktrees-land-queue-btn"
        disabled={running || activeRunCount === 0}
        onclick={() => void runTrain()}
      >
        <Play size={12} />
        <span>{running ? "Running…" : `Run Train (${activeRunCount})`}</span>
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice m-2" data-tone="danger" role="alert">{error}</div>
  {/if}

  <!-- Three-Zone Grid -->
  <div class="grid grid-cols-1 xl:grid-cols-12 gap-2.5 p-2.5">
    <!-- Left Zone: Queued Worktrees & Preflight -->
    <div class="xl:col-span-3 rounded-lg border border-edge-soft bg-surface p-2 flex flex-col gap-2 min-w-0">
      <div class="flex items-center justify-between gap-1 pb-1">
        <span class="text-meta font-semibold text-textPrimary">Queued Worktrees &amp; Preflight</span>
        <span class="font-mono text-micro text-textMuted">{queuedLanes.length} queued</span>
      </div>

      {#if unqueuedWorktrees.length > 0}
        <div class="flex flex-wrap items-center justify-between gap-1">
          <button
            type="button"
            class="gp-btn text-micro"
            data-variant="ghost"
            data-size="sm"
            data-testid="merge-train-enqueue-clean"
            onclick={() => void queueAllClean()}
          >
            <Layers size={11} />
            <span>Queue {unqueuedWorktrees.length} clean</span>
          </button>
          {#each unqueuedWorktrees.slice(0, 2) as wt (wt.path)}
            <button
              type="button"
              class="gp-btn text-micro font-mono truncate max-w-full"
              data-variant="ghost"
              data-size="sm"
              onclick={() => void queueWorktree(wt)}
            >
              + {wt.branch}
            </button>
          {/each}
        </div>
      {/if}

      {#if queuedLanes.length === 0}
        <p class="text-micro text-textMuted py-2">
          No worktrees queued yet. Add clean worktrees or open PR branches to stage a merge train against <code class="font-mono">{targetBranch}</code>.
        </p>
      {:else}
        <div class="flex flex-col gap-2" data-testid="merge-train-lanes">
          {#each queuedLanes as lane, idx (lane.branch)}
            {@const overlaps = overlappingFilesForLane(lane)}
            {@const isSelected = selectedLaneBranch === lane.branch}
            <div
              class="rounded-lg border p-2 flex flex-col gap-1.5 transition-colors cursor-pointer {isSelected
                ? 'border-accent bg-surfaceHover/50'
                : 'border-edge-soft hover:border-edge'}"
              role="button"
              tabindex="0"
              onclick={() => {
                selectedLaneBranch = lane.branch;
                if (lane.proposal_ref) void openProposal(lane.proposal_ref);
              }}
              onkeydown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  selectedLaneBranch = lane.branch;
                  if (lane.proposal_ref) void openProposal(lane.proposal_ref);
                }
              }}
            >
              <div class="flex items-center justify-between gap-1">
                <span class="font-mono text-micro text-textMuted">
                  SLOT {idx + 1}{isSelected ? " · ACTIVE" : ""}
                </span>
                <div class="flex items-center gap-1">
                  <span
                    class="font-mono text-micro px-1.5 py-0.5 rounded {lane.status === 'landed' ||
                    lane.status === 'verified_ready'
                      ? 'text-ok bg-ok/10'
                      : lane.status === 'conflict_paused' || lane.status === 'failed'
                        ? 'text-danger bg-danger/10'
                        : 'text-textMuted bg-surfaceHover/60'}"
                  >
                    {laneStatusLabel(lane.status)}
                  </span>
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    title="Remove worktree from train"
                    aria-label={`Remove ${lane.branch} from train`}
                    onclick={(e) => {
                      e.stopPropagation();
                      void removeLane(lane.branch);
                    }}
                  >
                    <Trash2 size={11} />
                  </button>
                </div>
              </div>
              <div class="font-mono text-meta font-medium text-textPrimary truncate">
                {lane.branch}
                {#if lane.pr_number}
                  <span class="text-micro text-accent"> · PR #{lane.pr_number}</span>
                {/if}
              </div>
              {#if overlaps.length > 0}
                <div class="rounded bg-warn/10 px-1.5 py-1 flex items-start gap-1 text-micro text-warn">
                  <AlertTriangle size={12} class="mt-0.5 shrink-0" />
                  <span class="truncate">
                    Overlaps <code class="font-mono">{overlaps[0]}</code>{overlaps.length > 1 ? ` +${overlaps.length - 1}` : ""}
                  </span>
                </div>
              {:else if lane.status === "queued" && idx > 0}
                <div class="flex items-center gap-1 text-micro text-textMuted">
                  <Clock size={11} />
                  <span>Waiting behind Slot {idx}</span>
                </div>
              {:else if lane.status === "landed"}
                <div class="flex items-center gap-1 text-micro text-ok">
                  <CheckCircle2 size={11} />
                  <span>Landed into {targetBranch}</span>
                </div>
              {/if}
            </div>
          {/each}
        </div>
      {/if}
    </div>

    <!-- Center Zone: Inline Pure-ODB Conflict Resolver -->
    <div class="xl:col-span-6 rounded-lg border border-edge-soft bg-surface p-2.5 flex flex-col gap-2 min-w-0">
      <div class="flex items-center justify-between gap-2 pb-1">
        <div class="flex items-center gap-1.5 min-w-0">
          <FileCode2 size={14} class="text-accent shrink-0" />
          <span class="text-meta font-semibold text-textPrimary truncate">
            {#if proposalSnap}
              Inline Proposal · <span class="font-mono text-accent">{selectedLaneBranch ?? proposalSnap.requested_by}</span> into <span class="font-mono text-textMuted">{targetBranch}</span>
            {:else}
              Inline Pure-ODB Resolver
            {/if}
          </span>
        </div>
        <span class="font-mono text-micro text-textMuted border border-edge-soft rounded px-1.5 py-0.5 shrink-0">
          Pure-ODB
        </span>
      </div>

      {#if proposalError}
        <div class="gp-notice" data-tone="danger" role="alert">{proposalError}</div>
      {/if}

      {#if proposalLoading}
        <p class="text-micro text-textMuted py-4">Loading Pure-ODB conflict proposal…</p>
      {:else if proposalSnap}
        <div class="flex flex-col gap-2 flex-1" data-testid="merge-train-inline-resolver">
          {#each proposalSnap.files as file (file.file_path)}
            {@const choice = proposalChoices[file.file_path]}
            <div class="rounded-lg border border-edge-soft overflow-hidden">
              <div class="px-2.5 py-1.5 bg-surfaceHover/40 flex flex-wrap items-center justify-between gap-2">
                <span class="font-mono text-micro font-medium text-textPrimary">{file.file_path}</span>
                <div class="inline-flex items-center gap-1">
                  <button
                    type="button"
                    class="gp-btn text-micro"
                    data-size="sm"
                    data-variant={isAcceptProposal(choice) ? "primary" : "ghost"}
                    onclick={() => setChoice(file.file_path, "AcceptProposal")}
                  >
                    Accept proposal
                  </button>
                  <button
                    type="button"
                    class="gp-btn text-micro"
                    data-size="sm"
                    data-variant={sideChoice(choice) === "Ours" ? "primary" : "ghost"}
                    onclick={() => setChoice(file.file_path, { SessionChoice: "Ours" })}
                  >
                    Ours
                  </button>
                  <button
                    type="button"
                    class="gp-btn text-micro"
                    data-size="sm"
                    data-variant={sideChoice(choice) === "Theirs" ? "primary" : "ghost"}
                    onclick={() => setChoice(file.file_path, { SessionChoice: "Theirs" })}
                  >
                    Theirs
                  </button>
                </div>
              </div>
              {#if file.proposed_text != null}
                <pre class="m-0 max-h-48 overflow-auto p-2.5 font-mono text-micro leading-relaxed bg-background text-textPrimary">{file.proposed_text}</pre>
              {:else}
                <p class="p-2.5 text-micro text-textMuted">Binary or non-UTF8 conflict; choose Ours or Theirs.</p>
              {/if}
            </div>
          {/each}

          <div class="pt-1.5 flex flex-wrap items-center justify-between gap-2">
            <span class="text-micro text-textMuted">
              {proposalSnap.files.length} of {proposalSnap.files.length} conflict{proposalSnap.files.length === 1 ? "" : "s"} resolved in ODB
            </span>
            <div class="flex items-center gap-2">
              <button
                type="button"
                class="gp-btn flex items-center gap-1.5"
                data-variant="primary"
                data-size="sm"
                data-testid="merge-train-land-proposal-btn"
                disabled={proposalLanding}
                onclick={() => void commitLandAndResume()}
              >
                <Check size={12} />
                <span>{proposalLanding ? "Landing…" : "Commit, land & resume train"}</span>
              </button>
            </div>
          </div>
          {#if resolvedTree}
            <div class="text-micro font-mono text-textMuted">
              Built ODB tree {resolvedTree.tree_oid.slice(0, 12)}
            </div>
          {/if}
        </div>
      {:else}
        <div class="py-4 px-2 text-micro text-textMuted space-y-1.5">
          <p>
            No active conflict proposals paused on <code class="font-mono">{targetBranch}</code>.
          </p>
          {#if snapshot?.collisions && snapshot.collisions.overlapping_files > 0}
            <p class="text-warn">
              Collision preflight detected {snapshot.collisions.overlapping_files} overlapping file{snapshot.collisions.overlapping_files === 1 ? "" : "s"} across {snapshot.collisions.worktrees_involved} worktrees.
            </p>
          {:else}
            <p class="text-ok">Collision preflight is clean across active worktrees.</p>
          {/if}
          {#if snapshot && snapshot.proposals.length > 0}
            <div class="flex flex-wrap gap-1.5 pt-1">
              {#each snapshot.proposals as prop (prop.ref_name)}
                <button
                  type="button"
                  class="gp-btn font-mono text-micro"
                  data-size="sm"
                  onclick={() => void openProposal(prop.ref_name)}
                >
                  Open {prop.ref_name.split("/").slice(-2).join("/")}
                </button>
              {/each}
            </div>
          {/if}
        </div>
      {/if}

      {#if batchResult}
        <div class="pt-2 space-y-0.5" data-testid="worktrees-land-queue-result">
          {#each batchResult.outcomes as out (out.branch)}
            <div class="flex items-center justify-between gap-2 font-mono text-micro">
              <span class="truncate">{out.branch}</span>
              <span class={out.ok ? "text-ok" : "text-danger"}>
                {out.ok ? (out.already_landed ? "already landed" : "landed") : out.error_code ?? "held"}
              </span>
            </div>
          {/each}
        </div>
      {/if}
    </div>

    <!-- Right Zone: Linked Pull Requests & CI Auto-Fix Playbooks -->
    <div class="xl:col-span-3 flex flex-col gap-2.5 min-w-0">
      <!-- Linked Pull Requests -->
      <div class="rounded-lg border border-edge-soft bg-surface p-2 flex flex-col gap-2">
        <div class="flex items-center justify-between pb-1">
          <span class="text-meta font-semibold text-textPrimary">Linked Pull Requests</span>
          <Link2 size={13} class="text-textMuted" />
        </div>
        {#if targetPrs.length === 0}
          <p class="text-micro text-textMuted">No open GitHub pull requests detected.</p>
        {:else}
          {#each targetPrs.slice(0, 3) as pr (pr.number)}
            <div class="rounded border border-edge-soft p-2 flex flex-col gap-1.5">
              <div class="text-micro font-semibold text-textPrimary truncate">
                PR #{pr.number} · {pr.title}
              </div>
              <div class="flex items-center gap-1 font-mono text-micro text-textMuted">
                <span>Head</span>
                <span class="px-1 rounded bg-surfaceHover text-textPrimary truncate">{pr.head_ref}</span>
              </div>
              <button
                type="button"
                class="gp-btn w-full text-micro"
                data-size="sm"
                onclick={() => void queuePrBranch(pr)}
              >
                Queue PR branch
              </button>
            </div>
          {/each}
        {/if}
      </div>

      <!-- CI Auto-Fix Playbooks -->
      <div class="rounded-lg border border-edge-soft bg-surface p-2 flex flex-col gap-2">
        <div class="flex items-center justify-between pb-1">
          <span class="text-meta font-semibold text-textPrimary">CI Auto-Fix Playbooks</span>
          <span
            class="w-2 h-2 rounded-full {playbookStatus?.worker_enabled ? 'bg-ok' : 'bg-textMuted'}"
            title={playbookStatus?.worker_enabled ? "CI watcher active" : "CI watcher paused"}
          ></span>
        </div>

        <div class="flex items-center gap-1.5 rounded border border-edge-soft px-2 py-1 font-mono text-micro text-textMuted">
          <Eye size={12} class="text-ok shrink-0" />
          <span class="truncate">
            Watching {(playbookStatus?.watched_prefixes ?? ["mavi/*", "gitpulse/*"]).join(" and ")}
          </span>
        </div>

        {#if playbookStatus && playbookStatus.recent_events.length > 0}
          {#each playbookStatus.recent_events.slice(0, 2) as ev (ev.id)}
            <div class="rounded border border-edge-soft p-2 flex flex-col gap-1.5">
              <div class="flex items-center justify-between gap-1">
                <span class="font-mono text-micro font-medium text-textPrimary truncate">{ev.branch}</span>
                <span class="font-mono text-micro px-1 rounded bg-danger/10 text-danger">
                  CI failed
                </span>
              </div>
              <p class="text-micro text-textMuted leading-snug">
                {#if ev.decision === "trigger"}
                  {ev.branch} · Auto-fix pass {ev.attempt_number ?? 1} of {ev.max_retries ?? 3} queued
                {:else}
                  {ev.branch} · {ev.skip_reason ?? "Evaluated"}
                {/if}
              </p>
              <button
                type="button"
                class="gp-btn w-full text-micro flex items-center justify-center gap-1"
                data-size="sm"
                disabled={launchingBranch === ev.branch}
                onclick={() => void launchPlaybookFix(ev.branch, ev.workflow_name)}
              >
                <Rocket size={12} class="text-accent" />
                <span>{launchingBranch === ev.branch ? "Launching…" : "Launch fix worktree"}</span>
              </button>
            </div>
          {/each}
        {:else}
          <p class="text-micro text-textMuted">
            Bounded auto-fix remediation runs automatically when settled CI fails on watched branches.
          </p>
        {/if}
      </div>
    </div>
  </div>
</section>
