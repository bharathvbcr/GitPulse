<script lang="ts">
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { guardedDismiss } from "./modalGuard";
  import { graphStore } from "../stores/graphStore";
  import { fade, scale } from "svelte/transition";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { rebasePlanProblem, buildRebasePlan, moveRebaseItem, seedRebasePlan, shouldReseed, type PlannerAction, type RebaseLaunchRequest, type RebaseStep } from "../rebase/planner";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { reportPanelError } from "../diagnostics/report";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { GitMerge, Check, AlertCircle, ArrowUp, ArrowDown, Loader2 } from "@lucide/svelte";

  let {
    isOpen = false,
    launchRequest = null,
    onClose,
  }: {
    isOpen?: boolean;
    launchRequest?: RebaseLaunchRequest | null;
    onClose?: () => void;
  } = $props();

  interface EditableRebaseItem {
    id: string;
    action: PlannerAction;
    summary: string;
  }

  let items = $state<EditableRebaseItem[]>([]);
  let ontoBranch = $state("main");
  let isLoadingRange = $state(false);
  let isExecuting = $state(false);
  let errorMsg = $state<string | null>(null);
  let rangeLoadSeq = 0;

  let planRepoPath = $state<string | null>(null);
  let planGeneration = $state(0);
  const planCurrent = $derived(planRepoPath === $repoStore.currentPath && planGeneration === $repoStore.generation);

  const planProblem = $derived(rebasePlanProblem(items));

  const ontoSuggestions = $derived.by(() => {
    const seen = new Set<string>();
    const options: Array<{ value: string; label: string }> = [];
    for (const branch of $repoStore.branches ?? []) {
      const name = branch.name;
      if (!name || seen.has(name)) continue;
      seen.add(name);
      options.push({ value: name, label: branch.is_remote ? `${name} (remote)` : name });
    }
    for (const commit of ($graphStore.commits ?? []).slice(0, 40)) {
      if (!commit.id || seen.has(commit.id)) continue;
      seen.add(commit.id);
      const short = commit.id.slice(0, 8);
      options.push({ value: commit.id, label: `${short} ${commit.summary}` });
    }
    return options;
  });

  async function loadRange(onto: string, targetCommitId?: string, initialAction?: PlannerAction) {
    const trimmed = onto.trim();
    const repoPath = $currentRepoPath;
    if (!trimmed) {
      items = [];
      errorMsg = null;
      return;
    }
    if (!repoPath) {
      items = seedRebasePlan($graphStore.commits);
      return;
    }
    const seq = ++rangeLoadSeq;
    isLoadingRange = true;
    errorMsg = null;
    try {
      const commits = await repoStore.listRebaseRange(trimmed);
      if (seq !== rangeLoadSeq) return;
      items = buildRebasePlan(commits, targetCommitId, initialAction);
      planDirty = Boolean(targetCommitId && initialAction);
      if (targetCommitId && listEl) {
        queueMicrotask(() => {
          const row = listEl?.querySelector<HTMLElement>(`[data-rebase-id="${targetCommitId}"]`);
          row?.scrollIntoView({ block: "nearest" });
          row?.focus();
        });
      }
    } catch (err: unknown) {
      if (seq !== rangeLoadSeq) return;
      items = [];
      const msg = err instanceof Error ? err.message : String(err);
      errorMsg = msg;
    } finally {
      if (seq === rangeLoadSeq) {
        isLoadingRange = false;
      }
    }
  }

  let wasOpen = false;
  let planDirty = $state(false);
  let seededSignature = "";
  const planSignature = (
    commits: typeof $graphStore.commits,
    req: RebaseLaunchRequest | null,
  ) =>
    `${req?.onto ?? ""}:${req?.targetCommitId ?? ""}:${req?.initialAction ?? ""}:${commits[0]?.id ?? ""}:${commits.length}`;

  const repoGeneration = $derived($repoStore.generation);
  const defaultBranch = $derived($repoStore.defaultBranch);
  $effect(() => {
    const current = planSignature($graphStore.commits, launchRequest);
    // Rebuild the plan only when it cannot destroy user work: on opening, or
    // while pristine and the underlying history actually moved.
    if ((!wasOpen || planCurrent) && shouldReseed({ isOpen, wasOpen, dirty: planDirty, currentSignature: current, seededSignature })) {
      untrack(() => {
        planRepoPath = $currentRepoPath;
        planGeneration = repoGeneration;
        errorMsg = null;
        const initialOnto = launchRequest?.onto?.trim() || defaultBranch || "main";
        ontoBranch = initialOnto;
        seededSignature = current;
        planDirty = false;
        void loadRange(initialOnto, launchRequest?.targetCommitId, launchRequest?.initialAction);
      });
    }
    wasOpen = isOpen;
  });

  async function executeRebase() {
    // Capture the repo once: a tab switch while the rebase runs must not
    // redirect the completion effects ($repoStore.currentPath re-read after
    // the awaits would target whatever tab is now active).
    const repoPath = $repoStore.currentPath;
    if (!repoPath || items.length === 0 || isExecuting || isLoadingRange || !planCurrent || planProblem !== null) return;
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
      <div class="p-4 flex items-center justify-between gap-2">
        <h2 id="rebase-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
          <GitMerge size={16} class="text-accent" />
          <span>Interactive rebase</span>
          {#if items.length > 0}
            <span class="text-meta font-normal text-textMuted">({items.length})</span>
          {/if}
        </h2>
        <div class="flex items-center gap-2">
          <label for="rebase-onto" class="gp-label font-mono">Onto</label>
          <input
            id="rebase-onto"
            type="text"
            list="rebase-onto-options"
            bind:value={ontoBranch}
            disabled={isExecuting}
            onchange={() => void loadRange(ontoBranch)}
            onkeydown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                void loadRange(ontoBranch);
              }
            }}
            placeholder="branch or commit"
            class="gp-field w-40! font-mono"
          />
          <datalist id="rebase-onto-options">
            {#each ontoSuggestions as opt (opt.value)}
              <option value={opt.value}>{opt.label}</option>
            {/each}
          </datalist>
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

      {#if isLoadingRange}
        <div class="px-4 py-3 flex items-center gap-2 text-textMuted">
          <Loader2 size={13} class="animate-spin text-accent" />
          <span>Loading commits in {ontoBranch.trim()}..HEAD…</span>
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
              onchange={() => (planDirty = true)}
              aria-label="Action for {commit.id.substring(0, 8)}"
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
              oninput={() => (planDirty = true)}
              aria-label="Summary for {commit.id.substring(0, 8)}"
              class="gp-field min-w-0 flex-1"
            />
          </div>
        {/each}
        {#if !isLoadingRange && items.length === 0 && !errorMsg}
          <p class="text-center py-4 text-textMuted">No commits in {ontoBranch.trim() || "onto"}..HEAD.</p>
        {/if}
      </div>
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
