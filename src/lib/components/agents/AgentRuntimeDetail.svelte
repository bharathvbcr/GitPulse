<script lang="ts">
  /**
   * Contextual detail pane for checkout, PTY terminal, task run, and child
   * session agents inside the unified master-detail Agents workspace.
   *
   * Never unmounts or terminates PTY sessions when switching selection:
   * reads live session metadata and routes actions (`Show terminal`,
   * `Open task`, `Open checkout`, `Review changes`, `Start …`, `Dismiss`)
   * back to `AgentsView`'s action owners.
   */
  import {
    AlertCircle,
    Check,
    CheckCircle2,
    FileDiff,
    FolderGit2,
    FolderOpen,
    GitBranch,
    Layers,
    ListChecks,
    Loader2,
    Play,
    ShieldAlert,
    SquareTerminal,
  } from "@lucide/svelte";
  import type { AgentRow } from "../../agents/plane";
  import type { AgentRowAction } from "../../agents/rowActions";
  import type { UnifiedAgentItem } from "../../agents/unifiedRoster";
  import { agentKindLabel } from "../../work/agentWorktree";
  import { formatAge } from "../../storage/format";
  import LauncherIcon from "../LauncherIcon.svelte";
  import RepoLogo from "../RepoLogo.svelte";

  interface Props {
    item: UnifiedAgentItem;
    row: AgentRow;
    actions: readonly AgentRowAction[];
    canDismiss?: boolean;
    starting?: boolean;
    now: number;
    onRunAction: (action: AgentRowAction) => void;
    onDismiss?: () => void;
  }

  let {
    item,
    row,
    actions,
    canDismiss = false,
    starting = false,
    now,
    onRunAction,
    onDismiss,
  }: Props = $props();

  const kindName = $derived(agentKindLabel(row.kind) || item.runtimeLabel);
  const statusDotClass = $derived.by(() => {
    switch (item.statusTone) {
      case "danger":
        return "bg-danger";
      case "warn":
        return "bg-warn";
      case "ok":
        return "bg-ok";
      case "accent":
        return "bg-accent";
      default:
        return "bg-textMuted";
    }
  });

  const presenceText = $derived.by(() => {
    if (row.presence === "live") return row.fullyIdle ? "Live (idle)" : "Live process";
    if (row.presence === "exited") return "Exited";
    if (row.presence === "on-disk") return "Checkout on disk";
    return "Not running in this window";
  });

  function actionIcon(kind: AgentRowAction["kind"]) {
    switch (kind) {
      case "terminal":
        return SquareTerminal;
      case "task":
        return ListChecks;
      case "checkout":
        return FolderOpen;
      case "review":
        return FileDiff;
      case "start":
        return Play;
    }
  }
</script>

<section
  class="flex-1 flex flex-col min-w-0 min-h-0 bg-background"
  data-testid="agent-runtime-detail"
  data-agent-id={row.id}
>
  <!-- Detail Header -->
  <header class="bg-surface/60 px-5 py-3.5 flex flex-wrap items-start justify-between gap-3 shrink-0">
    <div class="min-w-0 flex-1">
      <div class="flex flex-wrap items-center gap-2 min-w-0">
        <h2 class="text-base font-semibold text-textPrimary truncate">{item.title}</h2>
        <span
          class="gp-chip shrink-0 inline-flex items-center gap-1.5"
          data-tone={item.statusTone}
          data-testid="agent-detail-status"
        >
          <span class="w-1.5 h-1.5 rounded-full {statusDotClass}" aria-hidden="true"></span>
          <span>{item.statusLabel}</span>
        </span>
      </div>
      <div class="mt-1.5 flex flex-wrap items-center gap-2 text-meta text-textMuted">
        <span class="inline-flex items-center gap-1.5 font-medium text-textSecondary">
          {#if row.repoPath}
            <RepoLogo path={row.repoPath} name={item.repoLabel} size={14} class="shrink-0" />
          {:else}
            <FolderGit2 size={13} class="shrink-0 text-textMuted" aria-hidden="true" />
          {/if}
          <span>{item.repoLabel}</span>
        </span>
        <span aria-hidden="true">·</span>
        <span class="inline-flex items-center gap-1 font-mono text-micro bg-surfaceHover/80 px-1.5 py-0.5 rounded text-textSecondary">
          {#if row.launcher}
            <LauncherIcon kind={row.launcher} size={11} class="shrink-0" />
          {/if}
          <span>{kindName}</span>
        </span>
        {#if row.checkout}
          <span aria-hidden="true">·</span>
          <span class="inline-flex items-center gap-1 font-mono text-micro text-textMuted truncate max-w-64" title={row.checkout}>
            <GitBranch size={11} class="shrink-0" aria-hidden="true" />
            <span class="truncate">{row.checkout}</span>
          </span>
        {/if}
        {#if row.attentionAt}
          <span aria-hidden="true">·</span>
          <span class="tabular-nums text-micro text-textMuted">{formatAge(row.attentionAt, now)}</span>
        {/if}
      </div>
    </div>

    <!-- Quick Action Buttons -->
    <div class="flex flex-wrap items-center gap-1.5 shrink-0" data-testid="agent-detail-actions">
      {#each actions as action (`${action.kind}:${action.launcher ?? ""}`)}
        {@const Icon = actionIcon(action.kind)}
        <button
          type="button"
          class="gp-btn inline-flex items-center gap-1.5"
          data-size="sm"
          data-action={action.kind}
          data-testid="agent-detail-action-{action.kind}"
          aria-label={action.ariaLabel}
          title={action.title}
          disabled={starting && action.kind === "start"}
          onclick={() => onRunAction(action)}
        >
          <Icon size={12} aria-hidden="true" />
          <span>{action.label}</span>
        </button>
      {/each}
      {#if canDismiss && onDismiss}
        <button
          type="button"
          class="gp-btn inline-flex items-center gap-1"
          data-size="sm"
          data-action="dismiss"
          aria-label="Dismiss notification for {row.session}"
          title="Dismiss this notification without stopping the terminal"
          onclick={onDismiss}
        >
          <Check size={12} aria-hidden="true" />
          <span>Dismiss</span>
        </button>
      {/if}
    </div>
  </header>

  <!-- Detail Body -->
  <div class="flex-1 overflow-y-auto p-5 space-y-4">
    {#if row.attention.length > 0}
      <div
        class="rounded-lg border border-edge bg-surface p-4 space-y-2 max-w-3xl"
        data-testid="agent-detail-attention-card"
      >
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2 min-w-0">
            {#if item.statusTone === "danger"}
              <AlertCircle size={15} class="text-danger shrink-0" aria-hidden="true" />
            {:else if item.statusTone === "warn"}
              <ShieldAlert size={15} class="text-warn shrink-0" aria-hidden="true" />
            {:else}
              <CheckCircle2 size={15} class="text-ok shrink-0" aria-hidden="true" />
            {/if}
            <h3 class="text-sm font-semibold text-textPrimary truncate">
              {row.attentionLabel || item.statusLabel}
            </h3>
          </div>
          {#if row.attentionAt}
            <span class="text-micro text-textMuted tabular-nums shrink-0">{formatAge(row.attentionAt, now)}</span>
          {/if}
        </div>
        {#if row.attentionDetail}
          <p class="m-0 text-meta text-textSecondary whitespace-pre-wrap break-words">{row.attentionDetail}</p>
        {/if}
      </div>
    {/if}

    <!-- Live Terminal / Process Panel -->
    <div class="rounded-lg border border-edge bg-surface overflow-hidden max-w-3xl" data-testid="agent-detail-terminal-card">
      <div class="px-4 py-2.5 bg-surfaceHover/40 flex items-center justify-between gap-2">
        <div class="flex items-center gap-2 text-meta font-medium text-textPrimary">
          <SquareTerminal size={13} class="text-textMuted shrink-0" aria-hidden="true" />
          <span>Runtime &amp; Terminal</span>
          {#if row.presence === "live" && !row.fullyIdle}
            <span class="inline-flex items-center gap-1 text-micro text-accent">
              <Loader2 size={11} class="animate-spin shrink-0" aria-hidden="true" />
              <span>Active</span>
            </span>
          {/if}
        </div>
        <span class="text-micro text-textMuted">{presenceText}</span>
      </div>
      <div class="p-4 space-y-3">
        <p class="m-0 text-meta text-textSecondary">{row.presenceDetail || presenceText}</p>
        {#if row.sessionId}
          <div class="rounded-md bg-background/80 border border-edge px-3 py-2 font-mono text-micro text-textSecondary space-y-1">
            <div class="flex items-center justify-between gap-2">
              <span class="text-textMuted">Session</span>
              <span class="truncate">{row.sessionId}</span>
            </div>
            {#if row.worktreePath}
              <div class="flex items-center justify-between gap-2">
                <span class="text-textMuted">Working dir</span>
                <span class="truncate" title={row.worktreePath}>{row.worktreePath}</span>
              </div>
            {/if}
            {#if row.attentionDetail}
              <div class="pt-2 mt-1 text-textPrimary whitespace-pre-wrap break-words">
                {row.attentionDetail}
              </div>
            {/if}
          </div>
        {/if}

        {#if row.activeSubagents.length > 0}
          <div class="space-y-1.5">
            <h4 class="gp-label">Active subagents</h4>
            <ul class="space-y-1">
              {#each row.activeSubagents as sub (sub.agentId)}
                <li class="flex items-center justify-between gap-2 rounded bg-background/60 px-2.5 py-1.5 text-micro">
                  <span class="font-mono text-textPrimary truncate">{sub.agentId}</span>
                  <span class="text-textMuted truncate">{sub.detail || sub.state}</span>
                </li>
              {/each}
            </ul>
          </div>
        {/if}
      </div>
    </div>

    <!-- Checkout Metadata Grid -->
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-3 max-w-3xl" data-testid="agent-detail-metadata">
      <div class="rounded-lg border border-edge bg-surface p-3 space-y-1">
        <div class="text-micro text-textMuted flex items-center gap-1.5">
          <FileDiff size={12} aria-hidden="true" />
          <span>Uncommitted changes</span>
        </div>
        <div class="text-sm font-semibold text-textPrimary tabular-nums">
          {row.dirtyKnown ? `${row.dirtyFiles ?? 0} ${row.dirtyFiles === 1 ? "file" : "files"}` : "Not read"}
        </div>
      </div>

      <div class="rounded-lg border border-edge bg-surface p-3 space-y-1">
        <div class="text-micro text-textMuted flex items-center gap-1.5">
          <Layers size={12} aria-hidden="true" />
          <span>Parallel checkouts</span>
        </div>
        <div class="text-sm font-semibold text-textPrimary tabular-nums">
          {row.parallelFloor ? `At least ${row.parallelCount}` : row.parallelCount}
        </div>
      </div>

      <div class="rounded-lg border border-edge bg-surface p-3 space-y-1">
        <div class="text-micro text-textMuted flex items-center gap-1.5">
          <FolderGit2 size={12} aria-hidden="true" />
          <span>Origin</span>
        </div>
        <div class="text-sm font-semibold text-textPrimary capitalize">
          {row.origin}
        </div>
      </div>
    </div>

    {#if row.children.length > 0}
      <div class="rounded-lg border border-edge bg-surface p-4 space-y-2 max-w-3xl">
        <h3 class="text-meta font-semibold text-textPrimary">Nested sessions ({row.children.length})</h3>
        <ul class="space-y-1.5">
          {#each row.children as child (child.id)}
            <li class="flex items-center justify-between gap-2 rounded-md bg-background/70 px-3 py-2 text-meta">
              <div class="min-w-0">
                <div class="font-medium text-textPrimary truncate">{child.session || child.checkout}</div>
                <div class="text-micro text-textMuted truncate">{child.presenceDetail}</div>
              </div>
              <span class="gp-chip shrink-0" data-tone={child.presence === "live" ? "ok" : "neutral"}>
                {child.presence === "live" ? "Live" : child.presence}
              </span>
            </li>
          {/each}
        </ul>
      </div>
    {/if}
  </div>
</section>
