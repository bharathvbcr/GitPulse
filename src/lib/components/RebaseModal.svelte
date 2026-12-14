<script lang="ts">
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { guardedDismiss } from "./modalGuard";
  import { invoke } from "../ipc/invoke";
  import { fade, scale } from "svelte/transition";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { rebasePlanProblem, buildRebaseSteps, moveRebaseItem, seedRebasePlanFromRange, type PlannerItem, type RebaseCommitEntry } from "../rebase/planner";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { reportPanelError } from "../diagnostics/report";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { GitMerge, Check, AlertCircle, ArrowUp, ArrowDown, Plus, Terminal, X, Loader2 } from "@lucide/svelte";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let items = $state<PlannerItem[]>([]);
  let ontoBranch = $state("main");
  let isLoadingRange = $state(false);
  let isExecuting = $state(false);
  let errorMsg = $state<string | null>(null);

  let planRepoPath = $state<string | null>(null);
  let planGeneration = $state(0);
  const planCurrent = $derived(planRepoPath === $repoStore.currentPath && planGeneration === $repoStore.generation);

  const planProblem = $derived(rebasePlanProblem(items));

  let wasOpen = false;
  let loadNonce = 0;
  let execCounter = 0;
  let loadedOnto = "";

  const repoGeneration = $derived($repoStore.generation);
  const defaultBranch = $derived($repoStore.defaultBranch);

  async function loadCommitsForOnto(repoPath: string, onto: string) {
    const trimmed = onto.trim();
    const requestId = ++loadNonce;
    if (!trimmed) {
      items = [];
      loadedOnto = "";
      isLoadingRange = false;
      return;
    }
    isLoadingRange = true;
    errorMsg = null;
    try {
      const commits = await invoke<RebaseCommitEntry[]>("cmd_list_rebase_commits", {
        repoPath,
        ontoCommit: trimmed,
      });
      if (requestId !== loadNonce) return;
      items = seedRebasePlanFromRange(commits);
      loadedOnto = trimmed;
    } catch (err: unknown) {
      if (requestId !== loadNonce) return;
      items = [];
      const failure = describeFailure({ verb: "load", object: `commits since ${trimmed}` }, err);
      errorMsg = failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
    } finally {
      if (requestId === loadNonce) {
        isLoadingRange = false;
      }
    }
  }

  $effect(() => {
    const repoPath = $currentRepoPath;
    if (isOpen && !wasOpen) {
      untrack(() => {
        planRepoPath = repoPath;
        planGeneration = repoGeneration;
        errorMsg = null;
        const initialOnto = defaultBranch || "main";
        ontoBranch = initialOnto;
        loadedOnto = "";
        if (repoPath) {
          void loadCommitsForOnto(repoPath, initialOnto);
        } else {
          items = [];
        }
      });
    } else if (isOpen && wasOpen && planCurrent && repoPath) {
      const trimmed = ontoBranch.trim();
      if (trimmed !== loadedOnto) {
        untrack(() => {
          void loadCommitsForOnto(repoPath, trimmed);
        });
      }
    }
    wasOpen = isOpen;
  });

  function addExecStep() {
    if (isExecuting) return;
    execCounter += 1;
    items = [
      ...items,
      {
        id: `exec-${execCounter}`,
        action: "Exec",
        summary: "",
      },
    ];
  }

  function removeExecStep(index: number) {
    if (isExecuting) return;
    const target = items[index];
    if (!target || target.action !== "Exec") return;
    items = items.filter((_, i) => i !== index);
  }

  async function executeRebase() {
    // Capture the repo once: a tab switch while the rebase runs must not
    // redirect the completion effects ($repoStore.currentPath re-read after
    // the awaits would target whatever tab is now active).
    const repoPath = $repoStore.currentPath;
    if (!repoPath || items.length === 0 || isExecuting || isLoadingRange || !planCurrent || planProblem !== null) return;
    isExecuting = true;
    errorMsg = null;

    try {
      const steps = buildRebaseSteps(items);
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
        <h2 id="rebase-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
          <GitMerge size={16} class="text-accent" />
          <span>Interactive rebase</span>
          {#if items.length > 0}
            <span class="font-mono text-meta text-textMuted">({items.length})</span>
          {/if}
        </h2>
        <div class="flex items-center gap-2">
          <button
            type="button"
            onclick={addExecStep}
            disabled={isExecuting || isLoadingRange}
            class="gp-btn"
            data-size="sm"
            data-variant="secondary"
            data-testid="add-exec-step"
          >
            <Plus size={12} />
            <span>Add exec step</span>
          </button>
          <label for="rebase-onto" class="gp-label font-mono">Onto</label>
          <input
            id="rebase-onto"
            type="text"
            bind:value={ontoBranch}
            class="gp-field w-28! font-mono"
          />
        </div>
      </div>

      {#if !planCurrent || planProblem || errorMsg}
        <div class="flex flex-col gap-2 px-4 pb-1">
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
      {#if isLoadingRange}
        <div class="px-4 py-8 flex items-center justify-center gap-2 text-textMuted">
          <Loader2 size={14} class="animate-spin" />
          <span>Loading commits since {ontoBranch.trim() || "onto"}…</span>
        </div>
      {:else if items.length === 0 && !errorMsg}
        <div class="px-4 py-8 text-center text-textMuted">
          No linear commits found in <span class="font-mono text-textPrimary">{ontoBranch.trim() || "onto"}..HEAD</span>.
        </div>
      {:else}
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
            aria-label={commit.action === "Exec" ? `Exec step ${idx + 1}` : `Rebase commit ${commit.id.substring(0, 8)}`}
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
                aria-label="Move step {idx + 1} up"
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
                aria-label="Move step {idx + 1} down"
                title="Move down (Alt+↓)"
                disabled={isExecuting || idx >= items.length - 1}
                onclick={() => reorderCommit(idx, 1)}
              >
                <ArrowDown size={11} />
              </button>
            </div>
            {#if commit.action === "Exec"}
              <span class="inline-flex items-center gap-1 font-mono text-warn w-20 shrink-0">
                <Terminal size={12} />
                <span>exec</span>
              </span>
              <input
                type="text"
                bind:value={commit.summary}
                placeholder="Shell command, e.g. cargo test"
                aria-label="Shell command for exec step {idx + 1}"
                class="gp-field min-w-0 flex-1 font-mono"
              />
              <button
                type="button"
                class="gp-icon-btn shrink-0"
                data-size="sm"
                aria-label="Remove exec step {idx + 1}"
                title="Remove exec step"
                disabled={isExecuting}
                onclick={() => removeExecStep(idx)}
              >
                <X size={12} />
              </button>
            {:else}
              <span class="font-mono text-accent w-20 truncate shrink-0" title={commit.id}>{commit.id.substring(0, 8)}</span>
              <select
                bind:value={commit.action}
                aria-label="Action for {commit.id.substring(0, 8)}"
                class="gp-select"
              >
                <option value="Pick">pick</option>
                <option value="Edit">edit</option>
                <option value="Squash">squash</option>
                <option value="Fixup">fixup</option>
                <option value="Reword">reword</option>
                <option value="Drop">drop</option>
              </select>
              <input
                type="text"
                bind:value={commit.summary}
                placeholder={commit.action === "Squash" ? "Custom squash message (optional)" : "Commit summary"}
                aria-label="Summary for {commit.id.substring(0, 8)}"
                class="gp-field min-w-0 flex-1"
              />
            {/if}
          </div>
        {/each}
      </div>
      {/if}
      </div>

      <div class="p-4 bg-surfaceHover/30 flex justify-end gap-2">
        <button type="button" onclick={requestClose} disabled={isExecuting} class="gp-btn" data-variant="secondary">Cancel</button>
        <button
          type="button"
          onclick={executeRebase}
          disabled={isExecuting || isLoadingRange || items.length === 0 || !planCurrent || planProblem !== null}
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
