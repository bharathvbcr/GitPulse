<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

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
  import { rebasePlanProblem, moveRebaseItem, seedRebasePlan, autosquashRebasePlan, type PlannerAction, type RebaseStep } from "../rebase/planner";
  import Checkbox from "./Checkbox.svelte";
  import { trapFocus } from "../ui/focusTrap";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { LAYERS } from "../ui/layers";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { reportPanelError } from "../diagnostics/report";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { toastStore } from "../stores/toastStore";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import Check from "@lucide/svelte/icons/check";
  import AlertCircle from "@lucide/svelte/icons/alert-circle";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import Loader2 from "@lucide/svelte/icons/loader-2";

  let {
    isOpen = false,
    initialOnto = null,
    onClose,
  }: {
    isOpen?: boolean;
    initialOnto?: string | null;
    onClose?: () => void;
  } = $props();

  interface EditableRebaseItem {
    id: string;
    action: PlannerAction;
    summary: string;
  }

  let items = $state<EditableRebaseItem[]>([]);
  let ontoBranch = $state("main");
  let loadedOnto = $state("");
  let pendingOnto = $state<string | null>(null);
  let isLoadingRange = $state(false);
  let rangeError = $state<string | null>(null);
  let isExecuting = $state(false);
  let updateRefs = $state(false);
  let errorMsg = $state<string | null>(null);

  let planRepoPath = $state<string | null>(null);
  let planGeneration = $state(0);
  const planCurrent = $derived(planRepoPath === $repoStore.currentPath && planGeneration === $repoStore.generation);

  const planProblem = $derived(rebasePlanProblem(items));

  let wasOpen = false;
  let planDirty = $state(false);
  let loadRequestId = 0;
  let ontoDebounceTimer: ReturnType<typeof setTimeout> | undefined;

  const repoGeneration = $derived($repoStore.generation);
  const defaultBranch = $derived($repoStore.defaultBranch);
  // Notifies only when the branches change, not on every repoStore publish.
  const branchesStore = repoStore.branches;
  const branchOptions = $derived.by(() => {
    const seen = new Set<string>();
    const ordered: string[] = [];
    const add = (name: string | null | undefined) => {
      const trimmed = name?.trim();
      if (trimmed && !seen.has(trimmed)) {
        seen.add(trimmed);
        ordered.push(trimmed);
      }
    };
    add(defaultBranch);
    for (const branch of $branchesStore) {
      if (!branch.is_remote) add(branch.name);
    }
    for (const branch of $branchesStore) {
      if (branch.is_remote) add(branch.name);
    }
    return ordered;
  });

  async function loadRangeCommits(targetOnto: string) {
    const trimmed = targetOnto.trim();
    const reqId = ++loadRequestId;
    const targetRepo = $repoStore.currentPath;
    const targetGeneration = $repoStore.generation;
    errorMsg = null;

    if (!trimmed) {
      items = [];
      loadedOnto = "";
      isLoadingRange = false;
      rangeError = "Enter a target branch or commit revision.";
      return;
    }

    if (!targetRepo) {
      items = [];
      loadedOnto = trimmed;
      isLoadingRange = false;
      rangeError = null;
      return;
    }

    isLoadingRange = true;
    rangeError = null;

    try {
      const commits = await repoStore.listRebaseCommits(trimmed);
      if (
        reqId !== loadRequestId ||
        !isOpen ||
        $repoStore.currentPath !== targetRepo ||
        $repoStore.generation !== targetGeneration ||
        ontoBranch.trim() !== trimmed
      ) {
        return;
      }
      items = seedRebasePlan(commits);
      loadedOnto = trimmed;
      planDirty = false;
      pendingOnto = null;
      rangeError = null;
    } catch (err: unknown) {
      if (
        reqId !== loadRequestId ||
        !isOpen ||
        $repoStore.currentPath !== targetRepo ||
        $repoStore.generation !== targetGeneration ||
        ontoBranch.trim() !== trimmed
      ) {
        return;
      }
      items = [];
      loadedOnto = trimmed;
      planDirty = false;
      pendingOnto = null;
      const failure = describeFailure({ verb: "load", object: `commits for ${trimmed}..HEAD` }, err);
      const raw = err instanceof Error ? err.message : typeof err === "string" ? err : "";
      rangeError = raw ? `${failure.headline} ${failure.detail ?? raw}` : failure.headline;
    } finally {
      if (reqId === loadRequestId) {
        isLoadingRange = false;
      }
    }
  }

  function clearOntoDebounce() {
    if (ontoDebounceTimer !== undefined) {
      clearTimeout(ontoDebounceTimer);
      ontoDebounceTimer = undefined;
    }
  }

  function handleOntoInput() {
    clearOntoDebounce();
    const trimmed = ontoBranch.trim();
    if (trimmed === loadedOnto) {
      pendingOnto = null;
      return;
    }
    if (planDirty) {
      pendingOnto = trimmed;
      return;
    }
    ontoDebounceTimer = setTimeout(() => {
      ontoDebounceTimer = undefined;
      void loadRangeCommits(trimmed);
    }, 250);
  }

  function confirmOntoChange() {
    const next = pendingOnto ?? ontoBranch.trim();
    pendingOnto = null;
    planDirty = false;
    void loadRangeCommits(next);
  }

  function cancelOntoChange() {
    ontoBranch = loadedOnto;
    pendingOnto = null;
  }

  $effect(() => {
    if (isOpen && !wasOpen) {
      untrack(() => {
        clearOntoDebounce();
        const resolvedOnto = initialOnto?.trim() || defaultBranch || "main";
        planRepoPath = $currentRepoPath;
        planGeneration = repoGeneration;
        errorMsg = null;
        rangeError = null;
        pendingOnto = null;
        ontoBranch = resolvedOnto;
        loadedOnto = "";
        items = [];
        planDirty = false;
        updateRefs = false;
        void loadRangeCommits(resolvedOnto);
      });
    } else if (!isOpen && wasOpen) {
      untrack(() => {
        clearOntoDebounce();
        loadRequestId += 1;
        isLoadingRange = false;
      });
    }
    wasOpen = isOpen;
    return () => {
      clearOntoDebounce();
    };
  });

  async function executeRebase() {
    // Capture the repo once: a tab switch while the rebase runs must not
    // redirect the completion effects ($repoStore.currentPath re-read after
    // the awaits would target whatever tab is now active).
    const repoPath = $repoStore.currentPath;
    const targetOnto = loadedOnto || ontoBranch.trim();
    if (!repoPath || !targetOnto || items.length === 0 || isExecuting || isLoadingRange || rangeError !== null || pendingOnto !== null || !planCurrent || planProblem !== null) return;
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

      const result = await repoStore.rebaseInteractive(targetOnto, steps, updateRefs);
      if (!result.ok) {
        const failure = describeFailure({ verb: "complete", object: "the rebase" }, result.error ?? "");
        errorMsg = result.error ? `${failure.headline} ${failure.detail ?? result.error}` : failure.headline;
        return;
      }
      // A conflict or an edit stop is explained by the operation banner; what
      // git said about any other stop is shown nowhere else.
      if (result.output?.status === "paused" && result.output.detail) {
        toastStore.warning(`The rebase stopped. ${result.output.detail}`);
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

  function applyAutosquash() {
    if (isExecuting || isLoadingRange || items.length === 0) return;
    const next = autosquashRebasePlan(items);
    const changed = next.some(
      (item, idx) => item.id !== items[idx]?.id || item.action !== items[idx]?.action,
    );
    items = next;
    if (changed) {
      planDirty = true;
    }
  }

  function reorderCommit(index: number, delta: -1 | 1) {
    if (isExecuting) return;
    const target = index + delta;
    if (target < 0 || target >= items.length) return;
    items = moveRebaseItem(items, index, delta);
    planDirty = true;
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
    onkeydown={(e) => isDialogEscape(e) && requestClose()}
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
        <h2 id="rebase-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
          <GitMerge size={16} class="text-accent" />
          <span>Interactive rebase</span>
        </h2>
        <div class="flex items-center gap-2">
          <label for="rebase-onto" class="gp-label font-mono">Onto</label>
          <input
            id="rebase-onto"
            type="text"
            list="rebase-onto-branches"
            bind:value={ontoBranch}
            oninput={handleOntoInput}
            disabled={isExecuting}
            placeholder="Branch or commit"
            class="gp-field w-40! font-mono"
          />
          <datalist id="rebase-onto-branches">
            {#each branchOptions as branch (branch)}
              <option value={branch}></option>
            {/each}
          </datalist>
          <button
            type="button"
            onclick={applyAutosquash}
            disabled={isExecuting || isLoadingRange || items.length === 0}
            title="Reorder fixup!, amend!, and squash! commits after their target commits"
            data-testid="rebase-autosquash-btn"
            class="gp-btn shrink-0"
            data-variant="secondary"
          >
            Autosquash
          </button>
        </div>
      </div>

      {#if !planCurrent || pendingOnto !== null || planProblem || errorMsg}
        <div class="flex flex-col gap-2 px-4 pb-1">
          {#if !planCurrent}
            <p role="alert" class="gp-notice" data-tone="warn">Repository changed. Close and reopen this plan before rebasing.</p>
          {/if}
          {#if pendingOnto !== null}
            <div class="gp-notice flex-wrap items-center justify-between gap-2" data-tone="warn" data-testid="rebase-dirty-confirm">
              <span class="min-w-0 flex-1">Target changed to <span class="font-mono">{pendingOnto || "(empty)"}</span>. Loading commits will replace your edits.</span>
              <div class="flex items-center gap-1.5 shrink-0">
                <button type="button" onclick={cancelOntoChange} class="gp-btn" data-variant="secondary">Keep edits</button>
                <button type="button" onclick={confirmOntoChange} class="gp-btn" data-variant="primary">Discard edits &amp; load</button>
              </div>
            </div>
          {/if}
          {#if planProblem}
            <p role="alert" class="gp-notice" data-tone="warn">{planProblem}</p>
          {/if}
          {#if errorMsg}
            <div role="alert" class="gp-notice" data-tone="danger">
              <AlertCircle size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
              <span class="min-w-0 flex-1 break-words">{errorMsg}</span>
            </div>
          {/if}
        </div>
      {/if}

      <div bind:this={listEl}>
      <div class="p-4 space-y-2 max-h-80 overflow-y-auto scroll-py-8" data-dialog-body use:scrollEdgeFade>
        {#if isLoadingRange}
          <div role="status" aria-live="polite" class="flex items-center justify-center gap-2 py-8 text-textMuted" data-testid="rebase-loading-state">
            <Loader2 size={14} class="animate-spin shrink-0 text-accent" />
            <span>Loading commits in <span class="font-mono">{ontoBranch.trim() || "onto"}..HEAD</span>…</span>
          </div>
        {:else if rangeError}
          <div role="alert" class="gp-notice flex-wrap items-center justify-between gap-2" data-tone="danger" data-testid="rebase-range-error">
            <div class="flex items-center gap-2 min-w-0 flex-1">
              <AlertCircle size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
              <span class="min-w-0 flex-1 break-words">{rangeError}</span>
            </div>
            <button type="button" onclick={() => void loadRangeCommits(ontoBranch)} class="gp-btn shrink-0" data-variant="secondary">Try again</button>
          </div>
        {:else if items.length === 0}
          <div class="py-8 text-center text-textMuted space-y-1" data-testid="rebase-empty-state">
            <p class="text-textPrimary font-medium">No commits in <span class="font-mono">{loadedOnto || ontoBranch.trim() || "onto"}..HEAD</span> to rebase.</p>
            <p>Choose a different base branch or commit revision in Onto.</p>
          </div>
        {:else}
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
              onchange={() => (planDirty = true)}
              aria-label="Action for {commit.id.substring(0, 8)}"
              class="gp-select"
            >
              <option value="Pick">pick</option>
              <option value="Squash">squash</option>
              <option value="Fixup">fixup</option>
              <option value="FixupAmend">fixup -C</option>
              <option value="Reword">reword</option>
              <option value="Edit">edit</option>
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
        {/each}
        {/if}
      </div>
      </div>

      <div class="p-4 bg-surfaceHover/30 flex items-center justify-between gap-3">
        <div class="min-w-0">
          <Checkbox
            label="Update stacked branch refs"
            checked={updateRefs}
            disabled={isExecuting}
            testId="rebase-update-refs"
            onchange={(next) => (updateRefs = next)}
          />
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <button type="button" onclick={requestClose} disabled={isExecuting} class="gp-btn" data-variant="secondary">Cancel</button>
          <button
            type="button"
            onclick={executeRebase}
            disabled={isExecuting || isLoadingRange || rangeError !== null || pendingOnto !== null || items.length === 0 || !planCurrent || planProblem !== null}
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
