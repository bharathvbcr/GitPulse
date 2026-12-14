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
  import { rebasePlanProblem, moveRebaseItem, planToSteps, seedRebasePlanFromRange, type PlannerItem } from "../rebase/planner";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { reportPanelError } from "../diagnostics/report";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { GitMerge, Check, AlertCircle, ArrowUp, ArrowDown, Plus, X } from "@lucide/svelte";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let items = $state<PlannerItem[]>([]);
  let ontoBranch = $state("main");
  let isLoading = $state(false);
  let isExecuting = $state(false);
  let errorMsg = $state<string | null>(null);

  let planRepoPath = $state<string | null>(null);
  let planGeneration = $state(0);
  const planCurrent = $derived(planRepoPath === $repoStore.currentPath && planGeneration === $repoStore.generation);

  const planProblem = $derived(rebasePlanProblem(items));
  const commitCount = $derived(items.filter((it) => it.action !== "Exec").length);
  const rangeLabel = $derived(
    isLoading
      ? `Loading ${ontoBranch.trim() || "onto"}..HEAD…`
      : `${commitCount} ${commitCount === 1 ? "commit" : "commits"} in ${ontoBranch.trim() || "onto"}..HEAD`,
  );

  let wasOpen = false;
  let loadedOnto = "";
  let loadSeq = 0;
  let execCounter = 0;

  const repoGeneration = $derived($repoStore.generation);
  const defaultBranch = $derived($repoStore.defaultBranch);

  async function loadRebaseRange(targetOnto: string) {
    const trimmed = targetOnto.trim();
    const seq = ++loadSeq;
    if (!trimmed) {
      items = [];
      loadedOnto = "";
      isLoading = false;
      return;
    }
    isLoading = true;
    errorMsg = null;
    try {
      const commits = await repoStore.listRebaseCommits(trimmed);
      if (seq !== loadSeq || !isOpen) return;
      items = seedRebasePlanFromRange(commits);
      loadedOnto = trimmed;
    } catch (err: unknown) {
      if (seq !== loadSeq || !isOpen) return;
      items = [];
      loadedOnto = trimmed;
      const reported = reportPanelError("rebase", err);
      errorMsg = `${describeFailure({ verb: "load", object: `commits in ${trimmed}..HEAD` }, err).headline} ${reported}`;
    } finally {
      if (seq === loadSeq) {
        isLoading = false;
      }
    }
  }

  $effect(() => {
    if (isOpen && !wasOpen) {
      untrack(() => {
        const initialOnto = defaultBranch || "main";
        planRepoPath = $currentRepoPath;
        planGeneration = repoGeneration;
        errorMsg = null;
        ontoBranch = initialOnto;
        items = [];
        loadedOnto = "";
        void loadRebaseRange(initialOnto);
      });
    }
    wasOpen = isOpen;
  });

  // Reload the onto..HEAD commit range whenever `ontoBranch` changes while open.
  $effect(() => {
    if (!isOpen) return;
    const trimmed = ontoBranch.trim();
    if (!trimmed || trimmed === loadedOnto) return;
    const timer = setTimeout(() => {
      void loadRebaseRange(trimmed);
    }, 220);
    return () => clearTimeout(timer);
  });

  async function executeRebase() {
    // Capture the repo once: a tab switch while the rebase runs must not
    // redirect the completion effects ($repoStore.currentPath re-read after
    // the awaits would target whatever tab is now active).
    const repoPath = $repoStore.currentPath;
    if (!repoPath || items.length === 0 || isExecuting || isLoading || !planCurrent || planProblem !== null) return;
    isExecuting = true;
    errorMsg = null;

    try {
      const steps = planToSteps(items);
      const result = await repoStore.rebaseInteractive(ontoBranch.trim(), steps);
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
    const moved = items[target];
    if (moved && listEl) {
      queueMicrotask(() => {
        const row = listEl?.querySelector<HTMLElement>(`[data-rebase-id="${moved.id}"]`);
        row?.focus();
      });
    }
  }

  function addExecStep() {
    if (isExecuting) return;
    execCounter += 1;
    const execId = `exec-${execCounter}`;
    items = [
      ...items,
      {
        id: execId,
        action: "Exec",
        summary: "",
        command: "",
      },
    ];
    if (listEl) {
      queueMicrotask(() => {
        const input = listEl?.querySelector<HTMLInputElement>(`[data-rebase-id="${execId}"] input`);
        input?.focus();
      });
    }
  }

  function removeExecStep(index: number) {
    if (isExecuting) return;
    items = items.filter((_, i) => i !== index);
  }

  function handleActionChange(commit: PlannerItem) {
    if (commit.action === "Squash" && commit.squashMessage === undefined) {
      commit.squashMessage = "";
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
      <div class="p-4 flex items-center justify-between gap-3">
        <h2 id="rebase-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary shrink-0">
          <GitMerge size={16} class="text-accent" />
          <span>Interactive rebase</span>
        </h2>
        <div class="flex items-center gap-2 min-w-0">
          <label for="rebase-onto" class="gp-label font-mono shrink-0">Onto</label>
          <input
            id="rebase-onto"
            type="text"
            bind:value={ontoBranch}
            disabled={isExecuting}
            class="gp-field w-28! font-mono shrink-0"
          />
          <span class="text-meta text-textMuted font-mono truncate" data-testid="rebase-range-count">
            {rangeLabel}
          </span>
        </div>
      </div>

      {#if !planCurrent || planProblem || errorMsg}
        <div class="flex flex-col gap-2 px-4 pt-3 pb-1">
          {#if !planCurrent}
            <p role="alert" class="gp-notice" data-tone="warn">Repository changed. Close and reopen this plan before rebasing.</p>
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
      <div class="p-4 space-y-2 max-h-96 overflow-y-auto scroll-py-8" data-dialog-body use:scrollEdgeFade>
        {#each items as commit}
          {@const idx = items.indexOf(commit)}
          <!-- Justified: Alt+ArrowUp/ArrowDown on the row (focused programmatically
               after a move, tabindex -1) is a shortcut for the row's own Move up /
               Move down buttons, which stay the keyboard route. -->
          <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
          <div
            class="flex flex-col gap-2 p-2.5 bg-background rounded-xl text-xs"
            role="group"
            aria-label={commit.action === "Exec" ? "Rebase exec step" : `Rebase commit ${commit.id.substring(0, 8)}`}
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
            <div class="flex items-center gap-2">
              <div class="flex flex-col gap-0.5 shrink-0">
                <button
                  type="button"
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label={commit.action === "Exec" ? "Move exec step up" : `Move commit ${commit.id.substring(0, 8)} up`}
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
                  aria-label={commit.action === "Exec" ? "Move exec step down" : `Move commit ${commit.id.substring(0, 8)} down`}
                  title="Move down (Alt+↓)"
                  disabled={isExecuting || idx >= items.length - 1}
                  onclick={() => reorderCommit(idx, 1)}
                >
                  <ArrowDown size={11} />
                </button>
              </div>

              {#if commit.action === "Exec"}
                <span class="font-mono text-textMuted bg-surface border border-edge rounded px-2 py-0.5 w-20 text-center shrink-0">exec</span>
                <input
                  type="text"
                  bind:value={commit.command}
                  placeholder="Enter shell command…"
                  aria-label="Exec shell command"
                  disabled={isExecuting}
                  class="gp-field min-w-0 flex-1 font-mono"
                />
                <button
                  type="button"
                  class="gp-icon-btn shrink-0"
                  data-size="sm"
                  aria-label="Remove exec step"
                  title="Remove exec step"
                  disabled={isExecuting}
                  onclick={() => removeExecStep(idx)}
                >
                  <X size={13} />
                </button>
              {:else}
                <span class="font-mono text-accent w-20 truncate shrink-0" title={commit.id}>{commit.id.substring(0, 8)}</span>
                <select
                  bind:value={commit.action}
                  onchange={() => handleActionChange(commit)}
                  aria-label="Action for {commit.id.substring(0, 8)}"
                  disabled={isExecuting}
                  class="gp-select"
                >
                  <option value="Pick">pick</option>
                  <option value="Reword">reword</option>
                  <option value="Edit">edit</option>
                  <option value="Squash">squash</option>
                  <option value="Fixup">fixup</option>
                  <option value="Drop">drop</option>
                </select>
                <input
                  type="text"
                  bind:value={commit.summary}
                  aria-label="Summary for {commit.id.substring(0, 8)}"
                  disabled={isExecuting}
                  class="gp-field min-w-0 flex-1"
                />
              {/if}
            </div>

            {#if commit.action === "Squash"}
              <div class="pl-28 pr-1 flex flex-col gap-1" data-testid="squash-message-panel">
                <input
                  type="text"
                  bind:value={commit.squashMessage}
                  placeholder="Enter combined commit message…"
                  aria-label="Custom combined commit message for {commit.id.substring(0, 8)}"
                  disabled={isExecuting}
                  class="gp-field w-full"
                />
                <span class="text-meta text-textMuted">Custom combined commit message</span>
              </div>
            {/if}
          </div>
        {/each}
      </div>
      </div>

      <div class="p-4 bg-surfaceHover/30 flex items-center justify-between gap-2">
        <button
          type="button"
          onclick={addExecStep}
          disabled={isExecuting || !planCurrent}
          class="gp-btn"
          data-variant="secondary"
          data-testid="add-exec-step"
        >
          <Plus size={13} />
          <span>Add exec step</span>
        </button>
        <div class="flex items-center gap-2">
          <button type="button" onclick={requestClose} disabled={isExecuting} class="gp-btn" data-variant="secondary">Cancel</button>
          <button
            type="button"
            onclick={executeRebase}
            disabled={isExecuting || isLoading || items.length === 0 || !planCurrent || planProblem !== null}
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
