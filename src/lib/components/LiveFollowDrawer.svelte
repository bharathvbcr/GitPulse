<script lang="ts">
  /**
   * Docked right-hand Live Follow Inspector drawer for `AgentsView.svelte`.
   *
   * Displays the selected agent's live turn state, elapsed time, worktree path,
   * active subagents, normalized execution plan checklist, and collapsible
   * per-file unified diff hunks — for Mavi threads, top-level agent rows, and
   * child sessions alike.
   */
  import {
    Bot,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    Circle,
    Folder,
    Loader2,
    X,
  } from "@lucide/svelte";
  import type { BrokerFileDiff, BrokerPlanStep } from "../agents/broker";
  import type { PlaneSubagent } from "../agents/plane";
  import { elapsed } from "../mavi/progress";
  import MaviHunks from "./mavi/MaviHunks.svelte";

  export interface LiveFollowTarget {
    readonly id: string;
    readonly title: string;
    readonly kindLabel: string;
    readonly checkout: string;
    readonly worktreePath: string;
    readonly state: "working" | "needs_you" | "idle" | "done" | "unknown";
    readonly startedAtMs: number | null;
    readonly entrypoint: string | null;
    readonly plan: readonly BrokerPlanStep[];
    readonly files: readonly BrokerFileDiff[];
    readonly addedLines: number;
    readonly removedLines: number;
    readonly activeSubagents: readonly PlaneSubagent[];
  }

  let {
    target,
    brokerLive = true,
    now = Date.now(),
    onClose,
  }: {
    target: LiveFollowTarget;
    brokerLive?: boolean;
    now?: number;
    onClose: () => void;
  } = $props();

  let expandedPaths = $state<ReadonlySet<string>>(new Set());
  let lastTargetId = $state<string | null>(null);

  // Auto-expand the first modified file whenever the selected session changes.
  $effect(() => {
    const id = target.id;
    if (id !== lastTargetId) {
      lastTargetId = id;
      const first = target.files[0]?.path;
      expandedPaths = first ? new Set([first]) : new Set();
    }
  });

  function toggleFile(path: string) {
    const next = new Set(expandedPaths);
    if (next.has(path)) next.delete(path);
    else next.add(path);
    expandedPaths = next;
  }

  const completedSteps = $derived(target.plan.filter((s) => s.status === "completed").length);
  const planPercent = $derived(
    target.plan.length > 0 ? Math.round((completedSteps / target.plan.length) * 100) : 0,
  );
  const elapsedLabel = $derived(elapsed(target.startedAtMs, now));

  const stateTone = $derived.by<"accent" | "warn" | "neutral" | "ok">(() => {
    if (target.state === "working") return "accent";
    if (target.state === "needs_you") return "warn";
    if (target.state === "done") return "ok";
    return "neutral";
  });

  const stateLabel = $derived.by(() => {
    if (target.state === "working") return "Working";
    if (target.state === "needs_you") return "Needs you";
    if (target.state === "done") return "Done";
    if (target.state === "idle") return "Idle";
    return "Standby";
  });
</script>

<aside
  class="live-follow-drawer flex flex-col min-w-0 h-full bg-surface"
  aria-label="Live Follow inspector"
  data-testid="live-follow-drawer"
>
  <header class="live-follow-header flex items-center justify-between gap-2 px-4 py-3 shrink-0">
    <div class="min-w-0">
      <h2 class="m-0 text-sm font-semibold text-textPrimary truncate">Live Follow</h2>
      <p class="m-0 mt-0.5 flex items-center gap-1.5 text-micro text-textMuted">
        <span
          class="live-follow-dot"
          class:live-follow-dot-live={brokerLive}
          aria-hidden="true"
        ></span>
        <span>{brokerLive ? "Local broker · live" : "Local broker · standby"}</span>
      </p>
    </div>
    <button
      type="button"
      class="gp-icon-btn shrink-0"
      aria-label="Close Live Follow"
      title="Close Live Follow"
      data-testid="live-follow-close"
      onclick={onClose}
    >
      <X size={15} aria-hidden="true" />
    </button>
  </header>

  <div class="flex-1 min-h-0 overflow-y-auto">
    <!-- Section 1: Session Header -->
    <section class="live-follow-section px-4 py-3 space-y-2" aria-label="Selected session">
      <div class="flex items-center justify-between gap-2 min-w-0">
        <div class="min-w-0 flex items-center gap-1.5">
          <span class="text-sm font-semibold text-textPrimary truncate" data-testid="live-follow-title">
            {target.kindLabel} · {target.checkout || target.title}
          </span>
          {#if target.entrypoint}
            <span class="gp-chip shrink-0" data-tone="neutral">{target.entrypoint}</span>
          {/if}
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <span class="gp-chip font-medium" data-tone={stateTone} data-testid="live-follow-state">
            {#if target.state === "working"}
              <Loader2 size={11} class="animate-spin shrink-0" aria-hidden="true" />
            {/if}
            <span>{stateLabel}</span>
          </span>
          {#if elapsedLabel}
            <span class="font-mono text-micro text-textMuted tabular-nums">{elapsedLabel}</span>
          {/if}
        </div>
      </div>

      {#if target.worktreePath}
        <div
          class="live-follow-path flex items-center gap-1.5 px-2 py-1 font-mono text-micro text-textSecondary truncate"
          title={target.worktreePath}
        >
          <Folder size={12} class="text-textMuted shrink-0" aria-hidden="true" />
          <span class="truncate">{target.worktreePath}</span>
        </div>
      {/if}

      {#if target.activeSubagents.length > 0}
        <div class="flex flex-wrap items-center gap-1.5 pt-0.5" data-testid="live-follow-subagents">
          {#each target.activeSubagents as sub (sub.agentId)}
            <span class="gp-chip" data-tone={sub.state === "blocked" ? "warn" : "accent"}>
              <Bot size={11} aria-hidden="true" />
              <span class="truncate">{sub.detail || sub.agentId}</span>
            </span>
          {/each}
        </div>
      {/if}
    </section>

    <!-- Section 2: Execution Plan -->
    <section class="live-follow-section px-4 py-3 space-y-2" aria-label="Execution plan" data-testid="live-follow-plan">
      <div class="flex items-center justify-between gap-2">
        <h3 class="m-0 text-xs font-semibold text-textPrimary">
          {#if target.plan.length > 0}
            Execution plan ({completedSteps} of {target.plan.length})
          {:else}
            Execution plan
          {/if}
        </h3>
        {#if target.plan.length > 0}
          <span class="font-mono text-micro text-textMuted tabular-nums">{planPercent}%</span>
        {/if}
      </div>

      {#if target.plan.length === 0}
        <p class="m-0 text-meta text-textMuted">No plan steps reported for this session yet.</p>
      {:else}
        <ul class="m-0 p-0 list-none space-y-2 text-meta">
          {#each target.plan as step (step.id)}
            <li class="flex items-start gap-2 min-w-0" data-plan-status={step.status}>
              {#if step.status === "completed"}
                <CheckCircle2 size={14} class="text-ok shrink-0 mt-0.5" aria-hidden="true" />
                <span class="text-textMuted line-through min-w-0 break-words">{step.content}</span>
              {:else if step.status === "in_progress"}
                <Loader2 size={14} class="text-accent animate-spin shrink-0 mt-0.5" aria-hidden="true" />
                <span class="text-textPrimary font-medium min-w-0 break-words">
                  {step.activeForm ?? step.content}
                </span>
              {:else}
                <Circle size={14} class="text-textMuted shrink-0 mt-0.5" aria-hidden="true" />
                <span class="text-textSecondary min-w-0 break-words">{step.content}</span>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>

    <!-- Section 3: Modified Files -->
    <section class="live-follow-section px-4 py-3 space-y-2" aria-label="Modified files" data-testid="live-follow-files">
      <div class="flex items-center justify-between gap-2">
        <h3 class="m-0 text-xs font-semibold text-textPrimary">
          Modified files ({target.files.length})
        </h3>
        {#if target.addedLines > 0 || target.removedLines > 0}
          <span class="font-mono text-micro tabular-nums">
            <span class="text-ok">+{target.addedLines}</span>
            <span class="text-danger ml-1">-{target.removedLines}</span>
          </span>
        {/if}
      </div>

      {#if target.files.length === 0}
        <p class="m-0 text-meta text-textMuted">No attributed file changes yet.</p>
      {:else}
        <div class="live-follow-file-list overflow-hidden">
          {#each target.files as file (file.path)}
            {@const isOpen = expandedPaths.has(file.path)}
            <div class="live-follow-file-item">
              <button
                type="button"
                class="live-follow-file-row w-full px-2.5 py-2 flex items-center justify-between gap-2 text-left hover:bg-surfaceHover"
                aria-expanded={isOpen}
                data-testid="live-follow-file-row"
                data-file-path={file.path}
                onclick={() => toggleFile(file.path)}
              >
                <span class="flex items-center gap-1.5 min-w-0">
                  {#if isOpen}
                    <ChevronDown size={14} class="text-textMuted shrink-0" aria-hidden="true" />
                  {:else}
                    <ChevronRight size={14} class="text-textMuted shrink-0" aria-hidden="true" />
                  {/if}
                  <span
                    class="font-mono text-micro truncate"
                    class:text-textPrimary={isOpen}
                    class:text-textSecondary={!isOpen}
                    title={file.path}
                  >{file.path}</span>
                </span>
                <span class="font-mono text-micro tabular-nums shrink-0">
                  {#if file.binary}
                    <span class="text-textMuted">binary</span>
                  {:else}
                    <span class="text-ok">+{file.added}</span>
                    <span class="text-danger ml-1">-{file.removed}</span>
                  {/if}
                </span>
              </button>
              {#if isOpen}
                <div class="live-follow-file-diff px-2 pb-2">
                  {#if file.hunks.length > 0}
                    <MaviHunks hunks={file.hunks} numbered={true} maxLines={240} />
                  {:else if file.binary}
                    <p class="m-0 px-2 py-1.5 text-micro text-textMuted">Binary file changed.</p>
                  {:else}
                    <p class="m-0 px-2 py-1.5 text-micro text-textMuted">
                      File write attributed via {file.source}; waiting for diff hunks.
                    </p>
                  {/if}
                </div>
              {/if}
            </div>
          {/each}
        </div>
      {/if}
    </section>
  </div>
</aside>

<style>
  .live-follow-drawer {
    width: min(42%, 34rem);
    min-width: 21rem;
    flex-shrink: 0;
    border-left: 1px solid var(--gp-edge);
  }
  .live-follow-header {
    border-bottom: 1px solid var(--gp-edge);
  }
  .live-follow-section {
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .live-follow-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background-color: rgb(var(--c-text-muted));
    flex-shrink: 0;
  }
  .live-follow-dot-live {
    background-color: rgb(var(--c-ok));
  }
  .live-follow-path {
    border-radius: var(--gp-r-sm);
    border: 1px solid var(--gp-edge-soft);
    background-color: rgb(var(--c-bg) / 0.65);
  }
  .live-follow-file-list {
    border-radius: var(--gp-r-sm);
    border: 1px solid var(--gp-edge);
    background-color: rgb(var(--c-bg) / 0.5);
  }
  .live-follow-file-item + .live-follow-file-item {
    border-top: 1px solid var(--gp-edge-soft);
  }
  .live-follow-file-row {
    background: transparent;
    border: 0;
    cursor: pointer;
  }
</style>
