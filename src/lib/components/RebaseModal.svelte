<script lang="ts">
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { guardedDismiss } from "./modalGuard";
  import { graphStore } from "../stores/graphStore";
  import { fade, scale } from "svelte/transition";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { rebasePlanProblem, moveRebaseItem, seedRebasePlanFromRange, type PlannerAction, type RebaseLaunchRequest, type RebaseStep } from "../rebase/planner";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { reportPanelError } from "../diagnostics/report";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { GitMerge, Check, AlertCircle, ArrowUp, ArrowDown, Loader2 } from "@lucide/svelte";

  const CUSTOM_ONTO_SENTINEL = "__custom__";

  let {
    isOpen = false,
    initialRequest = null,
    onClose,
  }: {
    isOpen?: boolean;
    initialRequest?: RebaseLaunchRequest | null;
    onClose?: () => void;
  } = $props();

  interface EditableRebaseItem {
    id: string;
    action: PlannerAction;
    summary: string;
  }

  let items = $state<EditableRebaseItem[]>([]);
  let ontoBranch = $state("main");
  let customOntoMode = $state(false);
  let customOntoInput = $state("");
  let ontoLabel = $state<string | null>(null);
  let isLoadingRange = $state(false);
  let rangeTruncated = $state(false);
  let rangeMaxCommits = $state(200);
  let rangeHasMerges = $state(false);
  let rangeError = $state<string | null>(null);
  let isExecuting = $state(false);
  let errorMsg = $state<string | null>(null);

  let planRepoPath = $state<string | null>(null);
  let planGeneration = $state(0);
  const planCurrent = $derived(planRepoPath === $repoStore.currentPath && planGeneration === $repoStore.generation);

  const planProblem = $derived(rebasePlanProblem(items));
  const rangeProblem = $derived(
    rangeTruncated
      ? `This range has more than ${rangeMaxCommits} commits. Choose a closer base commit before rebasing.`
      : rangeHasMerges
        ? "This range contains merge commits, which interactive rebase cannot replay yet."
        : null,
  );

  const branchesStore = repoStore.branches;
  const branchOptions = $derived(
    $branchesStore
      .filter((b) => !b.is_head)
      .map((b) => ({
        value: b.name,
        label: b.is_remote ? `${b.name} (remote)` : b.name,
      })),
  );

  const recentCommitOptions = $derived(
    $graphStore.commits.slice(0, 40).map((c) => ({
      value: c.id,
      label: `${c.id.slice(0, 8)} — ${c.summary}`,
    })),
  );

  const knownOntoValues = $derived(
    new Set([
      ...branchOptions.map((b) => b.value),
      ...recentCommitOptions.map((c) => c.value),
    ]),
  );

  let loadSeq = 0;

  async function loadRange(
    targetOnto: string,
    preseed?: { commitId: string; action: PlannerAction } | null,
  ) {
    const trimmed = targetOnto.trim();
    if (!trimmed) {
      items = [];
      rangeTruncated = false;
      rangeHasMerges = false;
      rangeError = null;
      return;
    }
    const seq = ++loadSeq;
    isLoadingRange = true;
    rangeError = null;
    errorMsg = null;
    try {
      const range = await repoStore.rebasePlanCommits(trimmed);
      if (seq !== loadSeq) return;
      if (!range) {
        items = [];
        rangeTruncated = false;
        rangeHasMerges = false;
        return;
      }
      rangeTruncated = range.truncated;
      rangeMaxCommits = range.max_commits;
      rangeHasMerges = range.has_merge_commits;
      items = seedRebasePlanFromRange(range.commits, preseed);
    } catch (err: unknown) {
      if (seq !== loadSeq) return;
      items = [];
      rangeTruncated = false;
      rangeHasMerges = false;
      const reported = reportPanelError("rebase", err);
      rangeError = `Couldn't load commits for ${trimmed}..HEAD. ${reported}`;
    } finally {
      if (seq === loadSeq) {
        isLoadingRange = false;
      }
    }
  }

  let wasOpen = false;
  const repoGeneration = $derived($repoStore.generation);
  const defaultBranch = $derived($repoStore.defaultBranch);

  $effect(() => {
    const open = isOpen;
    const req = initialRequest;
    if (open && !wasOpen) {
      untrack(() => {
        planRepoPath = $currentRepoPath;
        planGeneration = repoGeneration;
        errorMsg = null;
        rangeError = null;
        customOntoMode = false;
        const target = req?.onto || defaultBranch || "main";
        ontoBranch = target;
        ontoLabel = req?.ontoLabel ?? null;
        customOntoInput = target;
        void loadRange(target, req?.preseed ?? null);
      });
    }
    wasOpen = open;
  });

  function handleOntoSelectChange(event: Event) {
    const value = (event.currentTarget as HTMLSelectElement).value;
    if (value === CUSTOM_ONTO_SENTINEL) {
      customOntoMode = true;
      customOntoInput = ontoBranch;
      return;
    }
    customOntoMode = false;
    ontoBranch = value;
    ontoLabel = null;
    void loadRange(value);
  }

  function applyCustomOnto() {
    const trimmed = customOntoInput.trim();
    if (!trimmed) return;
    ontoBranch = trimmed;
    ontoLabel = null;
    void loadRange(trimmed);
  }

  async function executeRebase() {
    // Capture the repo once: a tab switch while the rebase runs must not
    // redirect the completion effects ($repoStore.currentPath re-read after
    // the awaits would target whatever tab is now active).
    const repoPath = $repoStore.currentPath;
    if (!repoPath || items.length === 0 || isExecuting || isLoadingRange || !planCurrent || rangeProblem !== null || planProblem !== null) return;
    isExecuting = true;
    errorMsg = null;

    try {
      const steps: RebaseStep[] = items.map((it) => {
        const action: RebaseStep["action"] =
          it.action === "Reword" ? { Reword: it.summary } : it.action;
        return {
          commit_id: it.id,
          action,
        };
      });

      const result = await repoStore.rebaseInteractive(ontoBranch, steps);
      if (!result.ok) {
        const failure = describeFailure({ verb: "complete", object: "the rebase" }, result.error ?? "");
        errorMsg = result.error ? `${failure.headline} ${failure.detail ?? result.error}` : failure.headline;
        return;
      }
      const outcome = result.output;
      if (outcome?.status === "PausedForConflict") {
        toastStore.info("Rebase paused on conflicts — resolve them to continue.");
      } else if (outcome?.status === "PausedForEdit") {
        toastStore.info("Rebase paused for editing — amend or edit files, then continue.");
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
      class="w-full max-w-xl gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="p-4 flex items-center justify-between gap-3">
        <h2 id="rebase-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary shrink-0">
          <GitMerge size={16} class="text-accent" />
          <span>Interactive rebase</span>
        </h2>
        <div class="flex items-center gap-2 min-w-0">
          <label for="rebase-onto" class="gp-label font-mono shrink-0">Onto</label>
          {#if customOntoMode}
            <input
              id="rebase-onto"
              type="text"
              bind:value={customOntoInput}
              onblur={applyCustomOnto}
              onkeydown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  applyCustomOnto();
                }
              }}
              placeholder="branch, tag, or SHA"
              class="gp-field w-44! font-mono"
            />
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="secondary"
              onclick={() => {
                customOntoMode = false;
              }}
            >
              List
            </button>
          {:else}
            <select
              id="rebase-onto"
              value={ontoBranch}
              onchange={handleOntoSelectChange}
              disabled={isExecuting}
              class="gp-select max-w-60 truncate font-mono"
            >
              {#if ontoBranch && !knownOntoValues.has(ontoBranch)}
                <optgroup label="Selected target">
                  <option value={ontoBranch}>{ontoLabel ?? ontoBranch}</option>
                </optgroup>
              {/if}
              {#if branchOptions.length > 0}
                <optgroup label="Branches">
                  {#each branchOptions as branch (branch.value)}
                    <option value={branch.value}>{branch.label}</option>
                  {/each}
                </optgroup>
              {/if}
              {#if recentCommitOptions.length > 0}
                <optgroup label="Recent commits">
                  {#each recentCommitOptions as commit (commit.value)}
                    <option value={commit.value}>{commit.label}</option>
                  {/each}
                </optgroup>
              {/if}
              <option value={CUSTOM_ONTO_SENTINEL}>Custom ref…</option>
            </select>
          {/if}
        </div>
      </div>

      {#if !planCurrent || rangeProblem || rangeError || planProblem || errorMsg}
        <div class="flex flex-col gap-2 px-4 pb-1">
          {#if !planCurrent}
            <p role="alert" class="gp-notice" data-tone="warn">Repository changed. Close and reopen this plan before rebasing.</p>
          {/if}
          {#if rangeProblem}
            <p role="alert" class="gp-notice" data-tone="warn">{rangeProblem}</p>
          {/if}
          {#if rangeError}
            <p role="alert" class="gp-notice" data-tone="danger">{rangeError}</p>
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
      <div class="p-4 space-y-2 max-h-80 overflow-y-auto scroll-py-8" data-dialog-body use:scrollEdgeFade>
        {#each items as commit}
          {@const idx = items.indexOf(commit)}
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
              aria-label="Action for {commit.id.substring(0, 8)}"
              class="gp-select"
            >
              <option value="Pick">pick</option>
              <option value="Squash">squash</option>
              <option value="Fixup">fixup</option>
              <option value="Reword">reword</option>
              <option value="Edit">edit</option>
              <option value="Drop">drop</option>
            </select>
            <input
              type="text"
              bind:value={commit.summary}
              aria-label="Summary for {commit.id.substring(0, 8)}"
              class="gp-field min-w-0 flex-1"
            />
          </div>
        {/each}
        {#if isLoadingRange}
          <div class="flex items-center justify-center gap-2 py-6 text-textMuted">
            <Loader2 size={14} class="animate-spin" />
            <span>Loading commits in {ontoBranch}..HEAD…</span>
          </div>
        {:else if items.length === 0 && !rangeError}
          <p class="py-6 text-center text-textMuted">
            No commits in <span class="font-mono">{ontoBranch}..HEAD</span> to rebase.
          </p>
        {/if}
      </div>
      </div>

      <div class="p-4 bg-surfaceHover/30 flex items-center justify-between gap-2">
        <span class="text-meta text-textMuted">
          {#if items.length > 0}
            {items.length} {items.length === 1 ? "commit" : "commits"} in range
          {/if}
        </span>
        <div class="flex justify-end gap-2">
          <button type="button" onclick={requestClose} disabled={isExecuting} class="gp-btn" data-variant="secondary">Cancel</button>
          <button
            type="button"
            onclick={executeRebase}
            disabled={isExecuting || isLoadingRange || items.length === 0 || !planCurrent || rangeProblem !== null || planProblem !== null}
            class="gp-btn"
            data-variant="primary"
          >
            <Check size={14} />
            <span>{isExecuting ? "Rebasing…" : "Start rebase"}</span>
          </button>
        </div>
      </div>
    </div>
  </div>
{/if}
