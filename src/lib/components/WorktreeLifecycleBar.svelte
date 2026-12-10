<script lang="ts">
  /**
   * Compact inline worktree lifecycle bar rendered directly below the Terminal
   * Dock tab strip whenever the active tab is bound to a managed Dock worktree.
   *
   * Displays the worktree branch, base branch, dirty file count, and three
   * pill actions: Review Diff, Merge to <Base>, and Discard.
   */
  import { GitBranch, RefreshCw } from "@lucide/svelte";
  import { isTauri } from "../platform";
  import { plural } from "../format";
  import { formatError } from "../ui/formatError";
  import { toastStore } from "../stores/toastStore";
  import { displayWorktreeBranch } from "../workbench/dockWorktree";
  import {
    discardDockWorktree,
    mergeDockWorktree,
    readWorktreeSummary,
    reviewDockWorktree,
  } from "../workbench/attemptWorktree";

  let {
    worktreePath,
    branch = null,
    baseBranch = null,
    onReviewDiff,
    onWorktreeRemoved,
  }: {
    worktreePath: string;
    branch?: string | null;
    baseBranch?: string | null;
    onReviewDiff?: () => void;
    onWorktreeRemoved?: () => Promise<void> | void;
  } = $props();

  let liveBranch = $state<string | null>(null);
  let liveBase = $state<string | null>(null);
  let dirtyFiles = $state<number | null>(null);
  let loading = $state(false);
  let acting = $state<"review" | "merge" | "discard" | null>(null);

  const effectiveBranch = $derived(liveBranch ?? branch);
  const effectiveBase = $derived(liveBase ?? baseBranch ?? "main");
  const branchBadge = $derived(displayWorktreeBranch(effectiveBranch));
  const mergeLabel = $derived(
    effectiveBase === "main" ? "Merge to Main" : `Merge to ${effectiveBase}`,
  );

  async function refreshSummary(path: string) {
    if (!path || !isTauri()) return;
    loading = true;
    try {
      const summary = await readWorktreeSummary(path);
      liveBranch = summary.branch;
      liveBase = summary.baseBranch;
      dirtyFiles = summary.dirtyFiles;
    } catch {
      // Non-fatal: keep last known branch/base metadata.
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    const path = worktreePath;
    liveBranch = null;
    liveBase = null;
    dirtyFiles = null;
    if (!path) return;
    void refreshSummary(path);
    const timer = setInterval(() => {
      if (!acting) void refreshSummary(path);
    }, 8_000);
    return () => clearInterval(timer);
  });

  async function handleReviewDiff() {
    if (acting) return;
    acting = "review";
    try {
      if (onReviewDiff) {
        onReviewDiff();
      } else {
        await reviewDockWorktree({ cwd: worktreePath });
      }
    } catch (cause) {
      toastStore.error(formatError(cause));
    } finally {
      acting = null;
    }
  }

  async function handleMerge() {
    if (acting) return;
    acting = "merge";
    try {
      const result = await mergeDockWorktree({ cwd: worktreePath });
      if (!result) return;
      toastStore.success(result.message);
      if (result.worktreeRemoved) {
        await onWorktreeRemoved?.();
      } else {
        await refreshSummary(worktreePath);
      }
    } catch (cause) {
      toastStore.error(formatError(cause));
    } finally {
      acting = null;
    }
  }

  async function handleDiscard() {
    if (acting) return;
    acting = "discard";
    try {
      const result = await discardDockWorktree({ cwd: worktreePath });
      if (!result) return;
      toastStore.info(result.message);
      if (result.worktreeRemoved) {
        await onWorktreeRemoved?.();
      } else {
        await refreshSummary(worktreePath);
      }
    } catch (cause) {
      toastStore.error(formatError(cause));
    } finally {
      acting = null;
    }
  }
</script>

<div
  data-testid="worktree-lifecycle-bar"
  class="h-9 shrink-0 bg-bgElevated flex items-center justify-between gap-2 px-3 select-none"
>
  <div class="flex items-center gap-2.5 min-w-0">
    <div
      data-testid="worktree-lifecycle-branch"
      class="inline-flex items-center gap-1.5 h-6 px-2 rounded bg-surface border border-border font-mono text-meta text-textPrimary shrink-0"
      title={worktreePath}
    >
      <GitBranch size={12} class="text-accent shrink-0" />
      <span class="truncate max-w-[200px]">{branchBadge}</span>
    </div>

    <div class="flex items-center gap-1.5 font-mono text-micro text-textMuted truncate">
      <span>Base: <span class="text-textPrimary">{effectiveBase}</span></span>
      <span aria-hidden="true">·</span>
      <span data-testid="worktree-lifecycle-dirty">
        {#if dirtyFiles === null}
          Working tree
        {:else if dirtyFiles === 0}
          Clean
        {:else}
          {plural(dirtyFiles, "file")} changed
        {/if}
      </span>
      <button
        type="button"
        class="gp-icon-btn ml-0.5"
        data-size="sm"
        aria-label="Refresh worktree status"
        title="Refresh worktree status"
        disabled={loading || acting !== null}
        onclick={() => void refreshSummary(worktreePath)}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
      </button>
    </div>
  </div>

  <div class="flex items-center gap-1.5 shrink-0">
    <button
      type="button"
      data-testid="worktree-lifecycle-review"
      class="h-6 px-2.5 rounded-full bg-surface border border-border text-textPrimary text-meta font-medium hover:bg-surfaceHover transition-colors disabled:opacity-50"
      disabled={acting !== null}
      onclick={() => void handleReviewDiff()}
    >
      Review Diff
    </button>
    <button
      type="button"
      data-testid="worktree-lifecycle-merge"
      class="h-6 px-2.5 rounded-full bg-accent text-onAccent text-meta font-semibold hover:opacity-90 transition-opacity disabled:opacity-50"
      disabled={acting !== null}
      onclick={() => void handleMerge()}
    >
      {acting === "merge" ? "Merging…" : mergeLabel}
    </button>
    <button
      type="button"
      data-testid="worktree-lifecycle-discard"
      class="h-6 px-2.5 rounded-full border border-danger/65 text-danger text-meta font-medium hover:bg-danger/10 transition-colors disabled:opacity-50"
      disabled={acting !== null}
      onclick={() => void handleDiscard()}
    >
      {acting === "discard" ? "Discarding…" : "Discard"}
    </button>
  </div>
</div>
