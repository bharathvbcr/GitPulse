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
  import { rebasePlanProblem, moveRebaseItem, seedRebasePlan, shouldReseed, squashGroupInfo, type PlannerAction, type RebaseStep } from "../rebase/planner";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { reportPanelError } from "../diagnostics/report";
  import { describeFailure } from "../ui/copy/describeFailure";
  import {
    GitMerge,
    Check,
    AlertCircle,
    ArrowUp,
    ArrowDown,
    Terminal,
    X,
    FilePenLine,
  } from "@lucide/svelte";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  interface EditableRebaseItem {
    id: string;
    action: PlannerAction;
    summary: string;
    squashMessage?: string;
  }

  let items = $state<EditableRebaseItem[]>([]);
  let ontoBranch = $state("main");
  let isExecuting = $state(false);
  let errorMsg = $state<string | null>(null);
  let nextExecSeq = 1;

  let planRepoPath = $state<string | null>(null);
  let planGeneration = $state(0);
  const planCurrent = $derived(planRepoPath === $repoStore.currentPath && planGeneration === $repoStore.generation);

  const planProblem = $derived(rebasePlanProblem(items));

  let wasOpen = false;
  let planDirty = $state(false);
  let seededSignature = "";
  const planSignature = (commits: typeof $graphStore.commits) =>
    commits
      .slice(0, 12)
      .map((c) => c.id)
      .join(",");

  const repoGeneration = $derived($repoStore.generation);
  const defaultBranch = $derived($repoStore.defaultBranch);
  $effect(() => {
    const current = planSignature($graphStore.commits);
    // Rebuild the plan only when it cannot destroy user work: on opening, or
    // while pristine and the underlying history actually moved.
    if ((!wasOpen || planCurrent) && shouldReseed({ isOpen, wasOpen, dirty: planDirty, currentSignature: current, seededSignature })) {
      untrack(() => {
        planRepoPath = $currentRepoPath;
        planGeneration = repoGeneration;
        errorMsg = null;
        ontoBranch = defaultBranch || "main";
        items = seedRebasePlan($graphStore.commits);
        seededSignature = current;
        planDirty = false;
      });
    }
    wasOpen = isOpen;
  });

  function onActionChange(idx: number) {
    planDirty = true;
    const item = items[idx];
    if (item && item.action === "Squash" && item.squashMessage === undefined) {
      const info = squashGroupInfo(items, idx);
      if (info) {
        item.squashMessage = info.defaultMessage;
      }
    }
  }

  function addExecRow() {
    if (isExecuting) return;
    const id = `exec-${nextExecSeq++}`;
    items = [...items, { id, action: "Exec", summary: "" }];
    planDirty = true;
    queueMicrotask(() => {
      const input = listEl?.querySelector<HTMLInputElement>(`[data-exec-input="${id}"]`);
      input?.focus();
    });
  }

  function removeExecRow(idx: number) {
    if (isExecuting) return;
    const target = items[idx];
    if (!target || target.action !== "Exec") return;
    items = items.filter((_, i) => i !== idx);
    planDirty = true;
  }

  async function executeRebase() {
    // Capture the repo once: a tab switch while the rebase runs must not
    // redirect the completion effects ($repoStore.currentPath re-read after
    // the awaits would target whatever tab is now active).
    const repoPath = $repoStore.currentPath;
    if (!repoPath || items.length === 0 || isExecuting || !planCurrent || planProblem !== null) return;
    isExecuting = true;
    errorMsg = null;

    try {
      const steps: RebaseStep[] = items.map((it, idx) => {
        if (it.action === "Exec") {
          return {
            commit_id: "",
            action: { Exec: it.summary.trim() },
          };
        }
        if (it.action === "Reword") {
          return {
            commit_id: it.id,
            action: { Reword: it.summary },
          };
        }
        if (it.action === "Squash") {
          const info = squashGroupInfo(items, idx);
          const message = (it.squashMessage ?? info?.defaultMessage ?? "").trim();
          return {
            commit_id: it.id,
            action: { Squash: message.length > 0 ? message : null },
          };
        }
        return {
          commit_id: it.id,
          action: it.action,
        };
      });

      const result = await repoStore.rebaseInteractive(ontoBranch, steps);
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
      class="w-full max-w-2xl gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="p-4 flex items-center justify-between">
        <h2 id="rebase-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
          <GitMerge size={16} class="text-accent" />
          <span>Interactive rebase</span>
        </h2>
        <div class="flex items-center gap-2">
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
      <div class="p-4 space-y-2 max-h-96 overflow-y-auto scroll-py-8" data-dialog-body use:scrollEdgeFade>
        {#each items as commit}
          {@const idx = items.indexOf(commit)}
          {@const squashGroup = commit.action === "Squash" ? squashGroupInfo(items, idx) : null}
          <div class="flex flex-col">
            <!-- Justified: Alt+ArrowUp/ArrowDown on the row (focused programmatically
                 after a move, tabindex -1) is a shortcut for the row's own Move up /
                 Move down buttons, which stay the keyboard route. -->
            <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
            <div
              class="flex items-center gap-2 p-2.5 bg-background rounded-xl text-xs"
              role="group"
              aria-label={commit.action === "Exec" ? "Rebase exec command" : `Rebase commit ${commit.id.substring(0, 8)}`}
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
                  aria-label={commit.action === "Exec" ? "Move exec command up" : `Move commit ${commit.id.substring(0, 8)} up`}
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
                  aria-label={commit.action === "Exec" ? "Move exec command down" : `Move commit ${commit.id.substring(0, 8)} down`}
                  title="Move down (Alt+↓)"
                  disabled={isExecuting || idx >= items.length - 1}
                  onclick={() => reorderCommit(idx, 1)}
                >
                  <ArrowDown size={11} />
                </button>
              </div>

              {#if commit.action === "Exec"}
                <span class="inline-flex items-center gap-1 px-2 py-1 rounded-lg bg-surfaceHover text-textMuted font-mono text-xs shrink-0">
                  <Terminal size={12} />
                  <span>exec</span>
                </span>
                <input
                  type="text"
                  bind:value={commit.summary}
                  oninput={() => (planDirty = true)}
                  placeholder="Enter shell command…"
                  aria-label="Exec shell command"
                  data-exec-input={commit.id}
                  class="gp-field min-w-0 flex-1 font-mono"
                />
                <button
                  type="button"
                  class="gp-icon-btn shrink-0"
                  data-size="sm"
                  aria-label="Remove exec command"
                  title="Remove exec command"
                  disabled={isExecuting}
                  onclick={() => removeExecRow(idx)}
                >
                  <X size={13} />
                </button>
              {:else}
                <span class="font-mono text-accent w-20 truncate shrink-0" title={commit.id}>{commit.id.substring(0, 8)}</span>
                <select
                  bind:value={commit.action}
                  onchange={() => onActionChange(idx)}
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
              {/if}
            </div>

            {#if squashGroup?.isGroupTail}
              <div class="ml-8 mr-1 mt-1 p-3 bg-surfaceHover/35 rounded-xl flex flex-col gap-1.5" data-testid="squash-message-panel">
                <div class="flex items-center justify-between text-meta">
                  <span class="flex items-center gap-1.5 text-textMuted font-medium">
                    <FilePenLine size={12} class="text-accent" />
                    <span>Combined squash message</span>
                  </span>
                  <span class="text-textMuted">{squashGroup.commitCount} commits combined</span>
                </div>
                <textarea
                  rows="3"
                  value={commit.squashMessage ?? squashGroup.defaultMessage}
                  oninput={(e) => {
                    commit.squashMessage = e.currentTarget.value;
                    planDirty = true;
                  }}
                  aria-label="Combined squash message for {commit.id.substring(0, 8)}"
                  class="gp-field-multi w-full font-mono text-xs resize-y leading-relaxed"
                ></textarea>
              </div>
            {/if}
          </div>
        {/each}
      </div>
      </div>

      <div class="px-4 pb-3 flex items-center">
        <button
          type="button"
          onclick={addExecRow}
          disabled={isExecuting}
          data-testid="add-exec-command"
          class="gp-btn"
          data-size="sm"
          data-variant="secondary"
        >
          <span>+ Add exec command</span>
        </button>
      </div>

      <div class="p-4 bg-surfaceHover/30 flex justify-end gap-2">
        <button type="button" onclick={requestClose} disabled={isExecuting} class="gp-btn" data-variant="secondary">Cancel</button>
        <button
          type="button"
          onclick={executeRebase}
          disabled={isExecuting || items.length === 0 || !planCurrent || planProblem !== null}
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
