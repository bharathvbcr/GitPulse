<script lang="ts">
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { guardedDismiss } from "./modalGuard";
  import { fade, scale } from "svelte/transition";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { rebasePlanProblem, moveRebaseItem, seedRebasePlan, type RebaseStep } from "../rebase/planner";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { reportPanelError } from "../diagnostics/report";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { GitMerge, Check, AlertCircle, ArrowUp, ArrowDown } from "@lucide/svelte";

  const PREVIEW_LIMIT = 25;
  const ONTO_DEBOUNCE_MS = 200;

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  interface EditableRebaseItem {
    id: string;
    action: "Pick" | "Squash" | "Fixup" | "Drop" | "Reword";
    summary: string;
  }

  let items = $state<EditableRebaseItem[]>([]);
  let ontoBranch = $state("main");
  let isExecuting = $state(false);
  let errorMsg = $state<string | null>(null);

  let isLoadingRange = $state(false);
  let rangeLoaded = $state(false);
  let rangeError = $state<string | null>(null);
  let rangeTotalCount = $state(0);
  let maxReplayCommits = $state(200);
  let rangeExceedsLimit = $state(false);
  let mergeCommitOid = $state<string | null>(null);
  let showAllCommits = $state(false);

  let planRepoPath = $state<string | null>(null);
  let planGeneration = $state(0);
  const planCurrent = $derived(planRepoPath === $repoStore.currentPath && planGeneration === $repoStore.generation);

  const planProblem = $derived(rebasePlanProblem(items));
  const trimmedOnto = $derived(ontoBranch.trim());
  const rangeEmpty = $derived(!isLoadingRange && rangeLoaded && !rangeError && items.length === 0 && !rangeExceedsLimit);
  const rangeBlocked = $derived(Boolean(rangeError || rangeExceedsLimit || mergeCommitOid || rangeEmpty));
  const displayedCommitCount = $derived(rangeExceedsLimit ? rangeTotalCount : items.length);
  const commitCountLabel = $derived(
    `${displayedCommitCount} ${displayedCommitCount === 1 ? "commit" : "commits"}`
  );
  const visibleCommitCount = $derived(
    showAllCommits ? items.length : Math.min(items.length, PREVIEW_LIMIT)
  );

  let wasOpen = false;
  let planDirty = $state(false);
  let requestSeq = 0;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;

  const repoGeneration = $derived($repoStore.generation);
  const defaultBranch = $derived($repoStore.defaultBranch);

  function clearDebounceTimer() {
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
  }

  async function loadRange(targetOnto: string, { force = false }: { force?: boolean } = {}) {
    const seq = ++requestSeq;
    const expectedRepoPath = $currentRepoPath;
    const expectedGeneration = $repoStore.generation;
    const refName = targetOnto.trim();

    if (!expectedRepoPath) {
      isLoadingRange = false;
      rangeLoaded = false;
      rangeError = null;
      rangeTotalCount = 0;
      rangeExceedsLimit = false;
      mergeCommitOid = null;
      if (force || !planDirty) {
        items = [];
        showAllCommits = false;
      }
      return;
    }

    if (!refName) {
      isLoadingRange = false;
      rangeLoaded = false;
      rangeError = "Enter a base branch or commit to rebase onto.";
      rangeTotalCount = 0;
      rangeExceedsLimit = false;
      mergeCommitOid = null;
      if (force || !planDirty) {
        items = [];
        showAllCommits = false;
      }
      return;
    }

    isLoadingRange = true;
    rangeError = null;

    try {
      const range = await repoStore.rebaseRange(refName);
      if (
        seq !== requestSeq ||
        !isOpen ||
        $currentRepoPath !== expectedRepoPath ||
        $repoStore.generation !== expectedGeneration
      ) {
        return;
      }
      if (!range) {
        rangeLoaded = false;
        rangeTotalCount = 0;
        rangeExceedsLimit = false;
        mergeCommitOid = null;
        if (force || !planDirty) {
          items = [];
          showAllCommits = false;
        }
        return;
      }
      rangeTotalCount = range.total_count;
      maxReplayCommits = range.max_replay_commits;
      rangeExceedsLimit = range.exceeds_limit;
      mergeCommitOid = range.merge_commit_oid;
      rangeLoaded = true;
      if (force || !planDirty) {
        items = seedRebasePlan(range.commits);
        planDirty = false;
        showAllCommits = false;
      }
    } catch (err: unknown) {
      if (
        seq !== requestSeq ||
        !isOpen ||
        $currentRepoPath !== expectedRepoPath ||
        $repoStore.generation !== expectedGeneration
      ) {
        return;
      }
      const failure = describeFailure({ verb: "load", object: `commits in ${refName}..HEAD` }, err);
      rangeError = failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
      rangeLoaded = false;
      rangeTotalCount = 0;
      rangeExceedsLimit = false;
      mergeCommitOid = null;
      if (force || !planDirty) {
        items = [];
        showAllCommits = false;
      }
    } finally {
      if (seq === requestSeq) {
        isLoadingRange = false;
      }
    }
  }

  function handleOntoInput() {
    if (!isOpen) return;
    clearDebounceTimer();
    const target = ontoBranch;
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      void loadRange(target);
    }, ONTO_DEBOUNCE_MS);
  }

  $effect(() => {
    if (isOpen && !wasOpen) {
      untrack(() => {
        clearDebounceTimer();
        planRepoPath = $currentRepoPath;
        planGeneration = repoGeneration;
        errorMsg = null;
        rangeError = null;
        rangeLoaded = false;
        rangeTotalCount = 0;
        rangeExceedsLimit = false;
        mergeCommitOid = null;
        planDirty = false;
        showAllCommits = false;
        const initialOnto = defaultBranch || "main";
        ontoBranch = initialOnto;
        void loadRange(initialOnto, { force: true });
      });
    } else if (!isOpen && wasOpen) {
      untrack(() => {
        clearDebounceTimer();
        requestSeq += 1;
        isLoadingRange = false;
      });
    }
    wasOpen = isOpen;
  });

  $effect(() => () => {
    clearDebounceTimer();
    requestSeq += 1;
  });

  async function executeRebase() {
    // Capture the repo once: a tab switch while the rebase runs must not
    // redirect the completion effects ($repoStore.currentPath re-read after
    // the awaits would target whatever tab is now active).
    const repoPath = $repoStore.currentPath;
    if (!repoPath || isLoadingRange || items.length === 0 || isExecuting || !planCurrent || rangeBlocked || planProblem !== null) return;
    isExecuting = true;
    errorMsg = null;

    try {
      const steps = items.map((it) => {
        const action: RebaseStep["action"] =
          it.action === "Reword" ? { Reword: it.summary } : it.action;
        return {
          commit_id: it.id,
          action,
        };
      });

      const result = await repoStore.rebaseInteractive(trimmedOnto, steps);
      if (!result.ok) {
        const failure = describeFailure({ verb: "complete", object: "the rebase" }, result.error ?? "");
        errorMsg = result.error ? `${failure.headline} ${failure.detail ?? result.error}` : failure.headline;
        return;
      }
      onClose?.();
    } catch (err: unknown) {
      const reported = reportPanelError("rebase", err);
      errorMsg = `${describeFailure({ verb: "complete", object: "the rebase" }, err).headline} ${reported}`;
    } finally {
      isExecuting = false;
    }
  }

  /** Mid-run dismissal hides progress and completes invisibly later. */
  function requestClose() {
    guardedDismiss(isExecuting, onClose);
  }

  let listEl: HTMLDivElement | undefined = $state();

  function reorderCommit(index: number, delta: -1 | 1) {
    if (isExecuting) return;
    const target = index + delta;
    if (target < 0 || target >= items.length) return;
    items = moveRebaseItem(items, index, delta);
    planDirty = true;
    if (target >= PREVIEW_LIMIT) {
      showAllCommits = true;
    }
    const moved = items[target];
    if (moved && listEl) {
      queueMicrotask(() => {
        const row = listEl?.querySelector<HTMLElement>(`[data-rebase-id="${moved.id}"]`);
        row?.focus();
      });
    }
  }
</script>

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="rebase-modal-title"
    tabindex="-1"
    onclick={(e) => e.target === e.currentTarget && requestClose()}
    onkeydown={(e) => e.key === "Escape" && requestClose()}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.MODAL}"
  >
    <!-- Modal Card -->
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="w-full max-w-2xl gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="px-5 pt-4 pb-2">
        <div class="flex items-center justify-between gap-4">
          <div class="flex items-center gap-2 min-w-0">
            <h2 id="rebase-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
              <GitMerge size={16} class="text-accent shrink-0" />
              <span>Interactive rebase</span>
            </h2>
            {#if rangeLoaded && !rangeError}
              <span
                class="gp-chip text-meta font-medium text-textMuted shrink-0"
                data-testid="rebase-commit-count"
              >{commitCountLabel}</span>
            {/if}
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <label for="rebase-onto" class="gp-label font-mono">Onto</label>
            <input
              id="rebase-onto"
              type="text"
              bind:value={ontoBranch}
              oninput={handleOntoInput}
              disabled={isExecuting}
              class="gp-field w-28! font-mono"
            />
          </div>
        </div>
        <p class="text-meta text-textMuted mt-1">
          <span class="font-mono">{trimmedOnto || "…"}..HEAD</span> · oldest commit applied first
        </p>
      </div>

      {#if !planCurrent || rangeError || rangeExceedsLimit || mergeCommitOid || rangeEmpty || planProblem || errorMsg}
        <div class="flex flex-col gap-2 px-5 pt-3">
          {#if !planCurrent}
            <p role="alert" class="gp-notice" data-tone="warn">Repository changed. Close and reopen this plan before rebasing.</p>
          {/if}
          {#if rangeError}
            <p role="alert" class="gp-notice" data-tone="danger">{rangeError}</p>
          {/if}
          {#if rangeExceedsLimit}
            <p role="alert" class="gp-notice" data-tone="warn">
              {trimmedOnto || "Base"}..HEAD has {rangeTotalCount} commits, which exceeds the {maxReplayCommits}-commit interactive rebase limit.
            </p>
          {/if}
          {#if mergeCommitOid}
            <p role="alert" class="gp-notice" data-tone="warn">
              {trimmedOnto || "Base"}..HEAD contains merge commit {mergeCommitOid.substring(0, 8)}, which interactive rebase cannot replay.
            </p>
          {/if}
          {#if rangeEmpty}
            <p role="alert" class="gp-notice" data-tone="warn">
              No commits in {trimmedOnto || "Base"}..HEAD to rebase.
            </p>
          {/if}
          {#if planProblem}
            <p role="alert" class="gp-notice" data-tone="warn">{planProblem}</p>
          {/if}
          {#if errorMsg}
            <div class="gp-notice" data-tone="danger">
              <AlertCircle size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
              <span class="min-w-0 flex-1 break-words">{errorMsg}</span>
            </div>
          {/if}
        </div>
      {/if}

      <div bind:this={listEl}>
      {#if isLoadingRange && items.length === 0}
        <div class="px-5 py-8 text-center text-meta text-textMuted" role="status">
          Loading commits in {trimmedOnto || "…"}..HEAD…
        </div>
      {/if}
      <div class="p-4 space-y-2 max-h-80 overflow-y-auto scroll-py-8" data-dialog-body use:scrollEdgeFade>
        {#each items as commit}
          {@const idx = items.indexOf(commit)}
          {#if showAllCommits || idx < PREVIEW_LIMIT}
            <!-- Justified: Alt+ArrowUp/ArrowDown on the row (focused programmatically
                 after a move, tabindex -1) is a shortcut for the row's own Move up /
                 Move down buttons, which stay the keyboard route. -->
            <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
            <div
              class="flex items-center gap-2 p-2.5 bg-background rounded-xl text-xs"
              role="group"
              aria-label="Rebase commit {commit.id.substring(0, 8)}"
              data-rebase-id={commit.id}
              tabindex="-1"
              onkeydown={(e) => {
                if (e.altKey && !e.metaKey && !e.ctrlKey && !e.shiftKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
                  e.preventDefault();
                  e.stopPropagation();
                  reorderCommit(idx, e.key === "ArrowUp" ? -1 : 1);
                }
              }}
            >
              <div class="flex flex-col gap-0.5 shrink-0">
                <button
                  type="button"
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label="Move commit {commit.id.substring(0, 8)} up"
                  title="Move up (Alt+↑)"
                  disabled={isExecuting || idx <= 0}
                  onclick={() => reorderCommit(idx, -1)}
                >
                  <ArrowUp size={11} />
                </button>
                <button
                  type="button"
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label="Move commit {commit.id.substring(0, 8)} down"
                  title="Move down (Alt+↓)"
                  disabled={isExecuting || idx >= items.length - 1}
                  onclick={() => reorderCommit(idx, 1)}
                >
                  <ArrowDown size={11} />
                </button>
              </div>
              <span class="font-mono text-accent w-20 truncate" title={commit.id}>{commit.id.substring(0, 8)}</span>
              <select
                bind:value={commit.action}
                onchange={() => (planDirty = true)}
                aria-label="Action for {commit.id.substring(0, 8)}"
                class="gp-select"
              >
                <option value="Pick">pick</option>
                <option value="Squash">squash</option>
                <option value="Fixup">fixup</option>
                <option value="Reword">reword</option>
                <option value="Drop">drop</option>
              </select>
              <input
                type="text"
                bind:value={commit.summary}
                oninput={() => (planDirty = true)}
                aria-label="Summary for {commit.id.substring(0, 8)}"
                class="gp-field min-w-0 flex-1"
              />
            </div>
          {/if}
        {/each}
      </div>
      </div>

      {#if items.length > PREVIEW_LIMIT}
        <div
          class="px-5 py-2 flex items-center justify-between text-meta"
          data-testid="rebase-range-status"
        >
          <span class="text-textMuted">Showing {visibleCommitCount} of {items.length} commits</span>
          <button
            type="button"
            onclick={() => (showAllCommits = !showAllCommits)}
            class="text-accent font-medium hover:underline cursor-pointer"
            data-testid="rebase-show-all-toggle"
          >
            {showAllCommits ? `Show first ${PREVIEW_LIMIT} commits` : `Show all ${items.length} commits`}
          </button>
        </div>
      {/if}

      <div class="px-5 py-3.5 bg-surfaceHover/30 flex justify-end gap-2">
        <button type="button" onclick={requestClose} disabled={isExecuting} class="gp-btn" data-variant="secondary">Cancel</button>
        <button
          type="button"
          onclick={executeRebase}
          disabled={isExecuting || isLoadingRange || items.length === 0 || !planCurrent || planProblem !== null || rangeBlocked}
          class="gp-btn"
          data-variant="primary"
        >
          <Check size={14} />
          <span>{isExecuting ? "Rebasing…" : "Start rebase"}</span>
        </button>
      </div>
    </div>
  </div>
{/if}
