<script module lang="ts">
  export type { DockAgentRow } from "../terminal/dockAgents";
</script>

<script lang="ts">
  import {
    ArrowRight,
    ArrowUpRight,
    CheckCircle2,
    Eye,
    Loader2,
  } from "@lucide/svelte";
  import LauncherIcon from "./LauncherIcon.svelte";
  import RepoLogo from "./RepoLogo.svelte";
  import { formatAge } from "../storage/format";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import {
    dockRowSecondary,
    gatePostureBadge,
    isDockAgentRunning,
    isolationReducedBadge,
    sortDockTriageRows,
    type DockAgentRow,
  } from "../terminal/dockAgents";
  import type { SessionKind } from "../terminal/tabs";

  interface Props {
    here: DockAgentRow[];
    elsewhere: DockAgentRow[];
    launchers: { kind: SessionKind; label: string; disabled: boolean; title: string }[];
    followAgent: boolean;
    canFollow: boolean;
    currentRepoPath?: string | null;
    currentRepoName?: string | null;
    onOpenGlobalAgents?: () => void;
    onSelect: (id: string) => void;
    onGoTo: (id: string) => void;
    onLaunch: (kind: SessionKind) => void;
    onToggleFollow: () => void;
  }

  let {
    here,
    elsewhere,
    launchers,
    followAgent,
    canFollow,
    currentRepoPath = null,
    currentRepoName = null,
    onOpenGlobalAgents = undefined,
    onSelect,
    onGoTo,
    onLaunch,
    onToggleFollow,
  }: Props = $props();

  const ROW_SELECTOR = '[data-testid="dock-agent-row"]:not(:disabled)';

  let now = $state(Date.now());

  const totalCount = $derived(here.length + elsewhere.length);
  const empty = $derived(totalCount === 0);
  const hasActivityTimestamp = $derived(
    here.some((row) => typeof row.lastActivityAt === "number" && row.lastActivityAt > 0) ||
      elsewhere.some((row) => typeof row.lastActivityAt === "number" && row.lastActivityAt > 0),
  );

  $effect(() => {
    if (!hasActivityTimestamp) return;
    now = Date.now();
    return createAdaptiveTimer(() => {
      now = Date.now();
    }, 30_000);
  });

  const sortedHere = $derived(sortDockTriageRows(here));
  const sortedElsewhere = $derived(sortDockTriageRows(elsewhere));

  function rowTitle(row: DockAgentRow, isHere: boolean): string {
    if (isHere) return `Show in Shell \u2014 ${row.title}`;
    return row.detail ? `Go to ${row.title} in ${row.detail}` : `Go to ${row.title}`;
  }

  function attentionTone(label: string): "danger" | "warn" {
    return /fail|error/i.test(label) ? "danger" : "warn";
  }

  /** ArrowUp/ArrowDown/Home/End roving between list row buttons. */
  function onListKeydown(event: KeyboardEvent) {
    if (
      event.key !== "ArrowDown" &&
      event.key !== "ArrowUp" &&
      event.key !== "Home" &&
      event.key !== "End"
    ) {
      return;
    }
    const root = (event.currentTarget as HTMLElement).closest<HTMLElement>('[data-testid="dock-agents"]');
    if (!root) return;
    const rows = Array.from(root.querySelectorAll<HTMLButtonElement>(ROW_SELECTOR));
    if (rows.length === 0) return;
    if (event.key === "Home") {
      event.preventDefault();
      rows[0]?.focus();
      return;
    }
    if (event.key === "End") {
      event.preventDefault();
      rows[rows.length - 1]?.focus();
      return;
    }
    const at = rows.indexOf(document.activeElement as HTMLButtonElement);
    if (at < 0) return;
    const next = rows[at + (event.key === "ArrowDown" ? 1 : -1)];
    if (!next) return;
    event.preventDefault();
    next.focus();
  }
</script>

{#snippet agentRow(row: DockAgentRow, onPick: (id: string) => void, isHere: boolean, showRepoLogo: boolean)}
  {@const running = isDockAgentRunning(row)}
  {@const secondary = dockRowSecondary(row, false)}
  <li>
    <button
      type="button"
      class="gp-menu-item group min-w-0 focus-visible:outline-2 focus-visible:outline-accent {row.active ? 'bg-accent/10' : ''} {row.disabled ? 'opacity-50' : ''}"
      data-testid="dock-agent-row"
      data-agent-id={row.id}
      aria-current={row.active ? "true" : undefined}
      disabled={row.disabled}
      title={rowTitle(row, isHere)}
      onclick={() => onPick(row.id)}
    >
      <LauncherIcon kind={row.launcher} size={14} class="shrink-0" />
      {#if showRepoLogo && row.repoPath}
        <RepoLogo path={row.repoPath} name={row.repoName ?? undefined} size={14} class="shrink-0" />
      {/if}
      <span class="flex min-w-0 flex-1 flex-col">
        <span class="flex min-w-0 items-center gap-2">
          {#if row.parentSessionId}
            <span class="text-accent shrink-0" title="Child session spawned by parent agent" data-testid="dock-agent-child-badge">↳</span>
          {/if}
          <span class="truncate font-medium text-textPrimary">{row.title}</span>
          {#if row.childAlias}
            <span class="gp-chip shrink-0 font-mono" data-tone="neutral" data-kind="label">{row.childAlias}</span>
          {/if}
          {#if gatePostureBadge(row.launcher)}
            {@const gate = gatePostureBadge(row.launcher)}
            {#if gate}
              <span class="gp-chip shrink-0" data-tone="warn" data-kind="label" title={gate.title} data-testid="dock-agent-no-gate">{gate.label}</span>
            {/if}
          {/if}
          {#if isolationReducedBadge(row.isolation)}
            {@const reduced = isolationReducedBadge(row.isolation)}
            {#if reduced}
              <span class="gp-chip shrink-0" data-tone="warn" data-kind="label" title={reduced.title} data-testid="dock-agent-isolation-reduced">{reduced.label}</span>
            {/if}
          {/if}
          {#if row.active}
            <span class="gp-chip shrink-0" data-tone="accent" data-kind="label" data-testid="dock-agent-active">Active</span>
          {/if}
          {#if running}
            <span class="gp-live-dot h-1.5 w-1.5 shrink-0 rounded-full bg-accent" aria-hidden="true" data-testid="dock-agent-live-dot"></span>
          {:else if row.unread}
            <span class="h-1.5 w-1.5 shrink-0 rounded-full bg-accent" aria-hidden="true"></span>
            <span class="sr-only">Unread output</span>
          {/if}
          {#if row.unread && running}
            <span class="sr-only">Unread output</span>
          {/if}
          {#if row.attention}
            <span class="gp-chip shrink-0" data-tone={attentionTone(row.attention)} data-kind="label">{row.attention}</span>
          {/if}
        </span>
        {#if secondary}
          <span class="truncate font-mono text-micro text-textMuted">{secondary}</span>
        {/if}
        {#if row.attentionDetail}
          <span class="truncate text-micro text-textMuted" data-testid="dock-agent-attention-detail">{row.attentionDetail}</span>
        {/if}
      </span>
      <span class="ml-auto flex shrink-0 items-center gap-1.5">
        {#if running}
          <Loader2 size={12} class="gp-agent-spinner animate-spin text-accent shrink-0" aria-hidden="true" data-testid="dock-agent-running" />
        {:else if row.done && !row.attention}
          <CheckCircle2 size={12} class="text-ok shrink-0" aria-hidden="true" data-testid="dock-agent-done" />
        {/if}
        <span class="shrink-0 text-micro {row.status ? row.status.cls : 'text-textMuted'}" data-testid="dock-agent-status">{row.status ? row.status.label : "Idle"}</span>
        {#if typeof row.lastActivityAt === "number" && row.lastActivityAt > 0}
          <span class="shrink-0 tabular-nums text-micro text-textMuted" data-testid="dock-agent-age">{formatAge(row.lastActivityAt, now)}</span>
        {/if}
      </span>
      <ArrowRight size={12} class="shrink-0 text-textMuted opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100" aria-hidden="true" />
    </button>
  </li>
{/snippet}

{#snippet rowList(rows: DockAgentRow[], onPick: (id: string) => void, isHere: boolean, showRepoLogo = false)}
  <!-- Justified: the list only hosts ArrowUp/ArrowDown roving between the
       native row buttons inside it; the buttons are the controls and the
       list itself never takes focus. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <ul role="list" class="flex flex-col gap-0.5" onkeydown={onListKeydown}>
    {#each rows as row (row.id)}
      {@render agentRow(row, onPick, isHere, showRepoLogo)}
    {/each}
  </ul>
{/snippet}

<section
  aria-label="Agents"
  data-testid="dock-agents"
  class="flex h-full min-h-0 flex-col overflow-hidden"
>
  <div class="shrink-0 px-3 pt-3 pb-2" data-testid="dock-agents-pinned-header">
    <!-- What this lens is: the agent sessions themselves live in Shell's tabs;
         this is a list over them (and other repositories'), and picking one
         goes back to it there. -->
    <p class="text-micro text-textMuted pb-2" data-testid="dock-agents-hint">
      Every agent session, here and in other repositories. Pick one to return to it in Shell.
    </p>
    <div class="flex flex-wrap items-center gap-1.5 pb-1">
      <span class="text-micro text-textMuted">Start an agent</span>
      {#each launchers as launcher (launcher.kind)}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="dock-agents-launch-{launcher.kind}"
          disabled={launcher.disabled}
          title={launcher.title}
          onclick={() => onLaunch(launcher.kind)}
        >
          <LauncherIcon kind={launcher.kind} size={12} class="shrink-0" />
          {launcher.label}
        </button>
      {/each}
      <div class="ml-auto flex items-center gap-1.5">
        <button
          type="button"
          class="gp-btn {followAgent ? 'text-accent bg-accent/15' : ''}"
          data-size="sm"
          data-testid="dock-agents-follow"
          aria-pressed={followAgent}
          disabled={!canFollow}
          title={canFollow ? "Show the files agents modify in one split pane" : "Open a repository to follow agent edits"}
          onclick={onToggleFollow}
        >
          <Eye size={12} aria-hidden="true" />
          Follow edits
        </button>
        {#if onOpenGlobalAgents}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="dock-agents-open-global"
            title="Open All Agents"
            onclick={onOpenGlobalAgents}
          >
            Open All Agents
            <ArrowUpRight size={12} aria-hidden="true" />
          </button>
        {/if}
      </div>
    </div>
    {#if launchers.length > 0 && launchers.every((launcher) => launcher.disabled)}
      <!-- A disabled button cannot take focus, so its tooltip is hover-only:
           say in view why nothing can start. -->
      <p class="mt-1.5 text-micro text-warn" role="status" data-testid="dock-agents-blocked">{launchers[0].title}</p>
    {/if}
  </div>

  <div class="flex-1 min-h-0 overflow-y-auto px-3 pb-3" data-testid="dock-agents-list">
    {#if empty}
      <div class="flex flex-col items-center gap-1 py-10 text-center" data-testid="dock-agents-empty">
        <p class="text-meta font-medium text-textPrimary">No agents running</p>
        <p class="text-micro text-textMuted">Start one above — it opens as a tab in Shell, beside your terminals.</p>
      </div>
    {:else}
      <div class="mt-1">
        <h3 class="gp-label mb-1.5 flex items-center gap-1.5">
          {#if currentRepoPath}
            <RepoLogo path={currentRepoPath} name={currentRepoName ?? undefined} size={14} class="shrink-0" />
          {/if}
          <span>In this repository</span>
          <span class="gp-chip" data-kind="count">{sortedHere.length}</span>
        </h3>
        {#if sortedHere.length > 0}
          {@render rowList(sortedHere, onSelect, true)}
        {:else}
          <p class="px-2.5 text-micro text-textMuted">None in this repository</p>
        {/if}
      </div>
      {#if sortedElsewhere.length > 0}
        <div class="mt-4">
          <h3 class="gp-label mb-1.5 flex items-center gap-1.5">
            <span>Other repositories</span>
            <span class="gp-chip" data-kind="count">{sortedElsewhere.length}</span>
          </h3>
          {@render rowList(sortedElsewhere, onGoTo, false, true)}
        </div>
      {/if}
    {/if}
  </div>
</section>

<style>
  @media (prefers-reduced-motion: no-preference) {
    .gp-live-dot {
      animation: gp-dock-live-pulse calc(var(--gp-dur-emphasis) * 3) var(--gp-ease-effect) infinite;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .gp-agent-spinner,
    .gp-live-dot {
      animation: none;
    }
  }
  :global(html[data-motion="reduced"]) .gp-agent-spinner,
  :global(html[data-motion="reduced"]) .gp-live-dot {
    animation: none;
  }
  @keyframes gp-dock-live-pulse {
    50% {
      opacity: 0.4;
    }
  }
</style>
