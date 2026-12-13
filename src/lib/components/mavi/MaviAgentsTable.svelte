<script lang="ts">
  /**
   * Mavi threads in the Agents window, under the plane's own rows and in its
   * columns, so the window counts every agent at work. Kept out of the plane's
   * treegrid on purpose: a thread is neither a PTY nor a worktree, and the
   * plane's projection is about those (see `mavi/agentsRows.ts`).
   */
  import {
    MessagesSquare,
    Square,
    ArrowUpRight,
    Loader2,
    Plus,
    AlertCircle,
    ShieldAlert,
    CheckCircle2,
    Radar,
    Wallet,
    Pause,
  } from "@lucide/svelte";
  import type { MaviAgentRow } from "../../mavi/agentsRows";
  import type { MaviBudgetSummary, MaviOverlapItem } from "../../mavi/types";
  import { maviStore } from "../../mavi/store.svelte";
  import { composeMaviThread, showMaviThread } from "../../mavi/navigate";
  import { statusTone, type ThreadStatus } from "../../mavi/threads";
  import { toastStore } from "../../stores/toastStore";
  import RepoLogo from "../RepoLogo.svelte";

  let {
    rows,
    compact = false,
    columnVisible,
    initialExpandedKeys = [],
  }: {
    rows: readonly MaviAgentRow[];
    compact?: boolean;
    columnVisible: (key: "checkout" | "presence" | "attention" | "parallel" | "changes") => boolean;
    initialExpandedKeys?: readonly string[];
  } = $props();

  let expandedKeys = $state<ReadonlySet<string>>(new Set());

  $effect.pre(() => {
    if (initialExpandedKeys.length > 0 && expandedKeys.size === 0) {
      expandedKeys = new Set(initialExpandedKeys);
    }
  });

  const visibleColCount = $derived(
    1 +
      (columnVisible("checkout") ? 1 : 0) +
      (columnVisible("presence") ? 1 : 0) +
      (columnVisible("attention") ? 1 : 0) +
      (columnVisible("parallel") ? 1 : 0) +
      (columnVisible("changes") ? 1 : 0),
  );

  function toggleExpanded(key: string) {
    const next = new Set(expandedKeys);
    if (next.has(key)) next.delete(key);
    else next.add(key);
    expandedKeys = next;
  }

  function formatUsd(amount: number): string {
    return `$${amount.toFixed(2)}`;
  }

  function spendBarInfo(row: MaviAgentRow): {
    percent: number;
    label: string;
    tone: "accent" | "warn" | "danger";
  } | null {
    const b: MaviBudgetSummary | null = row.budget ?? null;
    if (!b) return null;
    const spent = b.session_spent_usd;
    const cap = b.session_cap_usd ?? b.daily_cap_usd;
    const effectiveSpent = b.session_cap_usd != null ? b.session_spent_usd : b.daily_spent_usd;
    if (cap == null && spent <= 0 && !b.gate_active) return null;
    const ratio = cap != null && cap > 0 ? effectiveSpent / cap : 0;
    const percent = cap != null && cap > 0 ? Math.min(100, Math.max(0, Math.round(ratio * 100))) : 0;
    const label =
      b.session_cap_usd != null
        ? `${formatUsd(b.session_spent_usd)} / ${formatUsd(b.session_cap_usd)} cap`
        : b.daily_cap_usd != null
          ? `${formatUsd(b.daily_spent_usd)} / ${formatUsd(b.daily_cap_usd)} daily`
          : `${formatUsd(spent)} spent`;
    const overlaps = row.overlaps ?? [];
    const tone: "accent" | "warn" | "danger" =
      b.exhausted || ratio >= 1 ? "danger" : ratio >= 0.8 || overlaps.length > 0 ? "warn" : "accent";
    return { percent, label, tone };
  }

  function verdictPill(item: MaviOverlapItem): { label: string; tone: "warn" | "danger" | "neutral" } {
    switch (item.verdict.kind) {
      case "shared_symbol": {
        const syms = item.verdict.shared_symbols.slice(0, 2).join(", ");
        const more = item.verdict.shared_symbols.length > 2 ? ` +${item.verdict.shared_symbols.length - 2}` : "";
        return {
          label: syms ? `Shared symbol: ${syms}${more}` : "Shared symbol",
          tone: "warn",
        };
      }
      case "contended_line":
        return { label: "Contended lines", tone: "danger" };
      case "disjoint_symbols":
        return { label: "Disjoint symbols", tone: "neutral" };
      default:
        return { label: "File-level overlap", tone: "neutral" };
    }
  }

  function branchSummary(overlaps: readonly MaviOverlapItem[]): string {
    const names: string[] = [];
    const seen = new Set<string>();
    for (const item of overlaps) {
      for (const wt of item.worktrees) {
        const label = wt.branch?.trim() || wt.path.split(/[\\/]/).filter(Boolean).pop() || wt.path;
        if (!seen.has(label)) {
          seen.add(label);
          names.push(label);
        }
      }
    }
    return names.slice(0, 3).join(" ↔ ");
  }

  function attentionChipTone(status: ThreadStatus): "warn" | "danger" | "ok" {
    if (status === "failed") return "danger";
    if (status === "needs_you") return "warn";
    return "ok";
  }

  async function end(row: MaviAgentRow) {
    try {
      await maviStore.stop(row.key);
    } catch (error) {
      toastStore.warning(`Couldn't end “${row.title}”: ${error instanceof Error ? error.message : String(error)}`);
    }
  }

  async function pause(row: MaviAgentRow) {
    try {
      if (row.status === "working" || row.presence === "Working") {
        await maviStore.interrupt(row.key);
      } else {
        await maviStore.stop(row.key);
      }
    } catch (error) {
      toastStore.warning(`Couldn't pause “${row.title}”: ${error instanceof Error ? error.message : String(error)}`);
    }
  }
</script>

<section class="mt-6" aria-label="Mavi threads">
  <div class="flex items-center gap-2 px-4 pb-2">
    <MessagesSquare size={14} class="text-textMuted shrink-0" aria-hidden="true" />
    <h2 class="m-0 text-xs font-semibold text-textPrimary">Mavi threads</h2>
    <span class="gp-chip" data-kind="count" data-tone="neutral">{rows.length}</span>
    <button
      type="button"
      class="gp-btn ml-auto"
      data-size="sm"
      title="Start a new Mavi thread"
      onclick={() => composeMaviThread()}
    >
      <Plus size={11} aria-hidden="true" />
      <span>New Mavi thread</span>
    </button>
  </div>
  <table
    class="w-full text-left border-collapse {compact ? 'text-meta' : 'text-xs'}"
    data-testid="agents-mavi"
    aria-label="Mavi threads"
  >
    <thead class="text-textMuted">
      <tr>
        <th scope="col" class="px-4 py-2 font-medium">Agent</th>
        {#if columnVisible("checkout")}<th scope="col" class="px-3 py-2 font-medium">Checkout</th>{/if}
        {#if columnVisible("presence")}<th scope="col" class="px-3 py-2 font-medium">Presence</th>{/if}
        {#if columnVisible("attention")}<th scope="col" class="px-3 py-2 font-medium">Attention</th>{/if}
        {#if columnVisible("parallel")}<th scope="col" class="px-3 py-2 font-medium">Parallel</th>{/if}
        {#if columnVisible("changes")}<th scope="col" class="px-3 py-2 font-medium">Changes</th>{/if}
      </tr>
    </thead>
    <tbody>
      {#each rows as row (row.key)}
        {@const tone = statusTone(row.status)}
        {@const cellPad = compact ? "py-2" : "py-2.5"}
        {@const spend = spendBarInfo(row)}
        {@const overlaps = row.overlaps ?? []}
        {@const expanded = expandedKeys.has(row.key) || (expandedKeys.size === 0 && initialExpandedKeys.includes(row.key))}
        <tr
          class="hover:bg-surfaceHover/60 {expanded ? 'bg-surfaceHover/50' : ''}"
          data-testid="agents-mavi-row"
          data-thread={row.key}
        >
          <th scope="row" class="{cellPad} pl-4 pr-4 font-normal text-left align-top">
            <div class="flex items-center gap-2 min-w-0">
              <span class="mavi-status-dot shrink-0" class:animate-pulse={tone === "accent"} data-tone={tone} aria-hidden="true"></span>
              <span class="font-medium text-textPrimary truncate">{row.title}</span>
            </div>
            <div class="mt-1 flex items-center gap-1.5 text-textMuted min-w-0 pl-4">
              {#if row.root}
                <RepoLogo path={row.root} name={row.where} size={14} />
              {/if}
              <span class="truncate">Mavi thread{row.ssh ? " · SSH host" : ""}{!columnVisible("checkout") && row.where ? ` · ${row.where}` : ""}</span>
            </div>
            {#if spend}
              <div class="mt-1.5 flex items-center gap-2 pl-4" data-testid="mavi-spend-bar">
                <div
                  class="mavi-spend-track"
                  role="progressbar"
                  aria-label="Spend utilization"
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={spend.percent}
                >
                  <div class="mavi-spend-fill" data-tone={spend.tone} style="width: {spend.percent}%"></div>
                </div>
                <span class="text-micro text-textMuted tabular-nums">{spend.label}</span>
              </div>
            {/if}
            <div class="mt-1.5 flex flex-wrap items-center gap-1.5 pl-4">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                aria-label="Open Mavi thread {row.title}"
                title="Open this conversation in Mavi"
                onclick={() => void showMaviThread(row.key)}
              >
                <ArrowUpRight size={11} aria-hidden="true" /> <span>Open</span>
              </button>
              {#if row.live}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  aria-label="End Mavi thread {row.title}"
                  title="End this thread's agent; the conversation can be resumed"
                  onclick={() => void end(row)}
                >
                  <Square size={11} aria-hidden="true" /> <span>End</span>
                </button>
              {/if}
            </div>
          </th>
          {#if columnVisible("checkout")}
            <td class="px-3 {cellPad} align-top text-textSecondary">{row.where}</td>
          {/if}
          {#if columnVisible("presence")}
            <td class="px-3 {cellPad} align-top">
              {#if row.presence === "Working" || row.status === "working"}
                <span class="inline-flex items-center gap-1.5 text-accent font-medium" data-testid="mavi-running-indicator">
                  <Loader2 size={11} class="gp-agent-spinner animate-spin shrink-0" aria-hidden="true" />
                  <span>{row.presence}</span>
                </span>
              {:else}
                <span class="text-textSecondary">{row.presence}</span>
              {/if}
            </td>
          {/if}
          {#if columnVisible("attention")}
            <td class="px-3 {cellPad} align-top">
              {#if row.attention}
                {@const attTone = attentionChipTone(row.status)}
                <span class="gp-chip font-medium" data-tone={attTone}>
                  {#if attTone === "danger"}
                    <AlertCircle size={11} aria-hidden="true" />
                  {:else if attTone === "warn"}
                    <ShieldAlert size={11} aria-hidden="true" />
                  {:else}
                    <CheckCircle2 size={11} aria-hidden="true" />
                  {/if}
                  <span>{row.attention}</span>
                </span>
              {:else}
                <span class="text-textMuted">—</span>
              {/if}
            </td>
          {/if}
          {#if columnVisible("parallel")}
            <td class="px-3 {cellPad} align-top">
              {#if overlaps.length > 0}
                <button
                  type="button"
                  class="gp-chip mavi-overlap-btn font-medium tabular-nums"
                  data-tone="warn"
                  data-testid="mavi-overlap-toggle"
                  aria-expanded={expanded}
                  aria-label="Toggle cross-worktree overlap details for {row.title}"
                  onclick={() => toggleExpanded(row.key)}
                >
                  <span class="mavi-overlap-dot" aria-hidden="true"></span>
                  <span>{overlaps.length} overlapping {expanded ? "▾" : "▸"}</span>
                </button>
              {:else}
                <span class="text-textMuted" title="No cross-worktree overlaps detected for this thread">—</span>
              {/if}
            </td>
          {/if}
          {#if columnVisible("changes")}
            <td class="px-3 {cellPad} align-top tabular-nums {row.edited === null ? 'text-textMuted' : 'text-textSecondary'}" title="Files the agent edited with its own tools">
              {row.edited === null ? "Not read" : `${row.edited} edited`}
            </td>
          {/if}
        </tr>
        {#if expanded}
          <tr class="mavi-supervision-drawer" data-testid="mavi-supervision-drawer" data-thread={row.key}>
            <td colspan={visibleColCount} class="px-4 py-3">
              <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
                <div class="mavi-drawer-card flex flex-col gap-2">
                  <div class="flex items-center justify-between gap-2">
                    <div class="flex items-center gap-1.5 min-w-0">
                      <Radar size={14} class="text-warn shrink-0" aria-hidden="true" />
                      <span class="font-semibold text-textPrimary truncate">Collision Radar · Cross-worktree overlap</span>
                    </div>
                    {#if branchSummary(overlaps)}
                      <span class="text-micro text-textMuted shrink-0">{branchSummary(overlaps)}</span>
                    {/if}
                  </div>
                  <div class="mavi-overlap-list divide-y divide-border/60">
                    {#each overlaps as item (item.path)}
                      {@const pill = verdictPill(item)}
                      <div class="flex items-center justify-between gap-2 px-2.5 py-1.5">
                        <span class="font-mono text-meta text-textPrimary truncate" title={item.path}>{item.path}</span>
                        <span
                          class="gp-chip shrink-0"
                          data-tone={pill.tone}
                          data-testid="mavi-verdict-pill"
                          title={item.verdict.reason}
                        >
                          {pill.label}
                        </span>
                      </div>
                    {/each}
                  </div>
                </div>

                <div class="mavi-drawer-card flex flex-col justify-between gap-2.5">
                  <div class="flex items-center justify-between gap-2">
                    <div class="flex items-center gap-1.5 min-w-0">
                      <Wallet size={14} class="text-accent shrink-0" aria-hidden="true" />
                      <span class="font-semibold text-textPrimary truncate">Pre-flight budget broker</span>
                    </div>
                    {#if row.budget?.exhausted}
                      <span class="gp-chip shrink-0" data-tone="danger" data-testid="mavi-budget-gate-pill">Budget exhausted</span>
                    {:else if row.budget?.gate_active}
                      <span class="gp-chip shrink-0" data-tone="accent" data-testid="mavi-budget-gate-pill">Pre-flight gate active</span>
                    {:else}
                      <span class="gp-chip shrink-0" data-tone="neutral" data-testid="mavi-budget-gate-pill">No cap configured</span>
                    {/if}
                  </div>

                  <div class="grid grid-cols-2 gap-2">
                    <div class="mavi-metric-box">
                      <div class="text-micro text-textMuted">Daily spend</div>
                      <div class="mt-0.5 font-medium text-textPrimary tabular-nums" data-testid="mavi-daily-spend">
                        {#if row.budget}
                          {formatUsd(row.budget.daily_spent_usd)}{row.budget.daily_cap_usd != null ? ` / ${formatUsd(row.budget.daily_cap_usd)}` : ""}
                        {:else}
                          —
                        {/if}
                      </div>
                    </div>
                    <div class="mavi-metric-box">
                      <div class="text-micro text-textMuted">Session spend</div>
                      <div class="mt-0.5 font-medium text-textPrimary tabular-nums" data-testid="mavi-session-spend">
                        {#if row.budget}
                          {formatUsd(row.budget.session_spent_usd)}{row.budget.session_cap_usd != null ? ` / ${formatUsd(row.budget.session_cap_usd)}` : ""}
                        {:else if row.costUsd != null}
                          {formatUsd(row.costUsd)}
                        {:else}
                          —
                        {/if}
                      </div>
                    </div>
                  </div>

                  {#if row.budget && !row.budget.hook_available}
                    <div class="text-micro text-warn">
                      waylode-hook is not on PATH — using host turn-boundary spend and claim checks.
                    </div>
                  {/if}

                  <div class="flex items-center justify-end gap-2">
                    {#if row.live}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-testid="mavi-pause-thread"
                        onclick={() => void pause(row)}
                      >
                        <Pause size={11} aria-hidden="true" />
                        <span>Pause thread</span>
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="primary"
                      data-testid="mavi-open-from-drawer"
                      onclick={() => void showMaviThread(row.key)}
                    >
                      <span>Open in Mavi</span>
                    </button>
                  </div>
                </div>
              </div>
            </td>
          </tr>
        {/if}
      {/each}
    </tbody>
  </table>
</section>

<style>
  .mavi-status-dot {
    width: 7px;
    height: 7px;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-text-faint));
  }
  .mavi-status-dot[data-tone="warn"] {
    background: rgb(var(--c-warn));
    box-shadow: 0 0 0 3px rgb(var(--c-warn) / 0.2);
  }
  .mavi-status-dot[data-tone="accent"] {
    background: rgb(var(--c-accent));
  }
  .mavi-status-dot[data-tone="danger"] {
    background: rgb(var(--c-danger));
  }
  .mavi-status-dot[data-tone="ok"] {
    background: rgb(var(--c-ok));
  }
  .mavi-spend-track {
    width: 7rem;
    height: 6px;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-bg-sunken, var(--c-surface)));
    border: 1px solid rgb(var(--c-border) / 0.7);
    overflow: hidden;
    flex-shrink: 0;
  }
  .mavi-spend-fill {
    height: 100%;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-accent));
    transition: width 150ms ease;
  }
  .mavi-spend-fill[data-tone="warn"] {
    background: rgb(var(--c-warn));
  }
  .mavi-spend-fill[data-tone="danger"] {
    background: rgb(var(--c-danger));
  }
  .mavi-overlap-btn {
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    gap: 0.375rem;
  }
  .mavi-overlap-dot {
    width: 6px;
    height: 6px;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-warn));
    flex-shrink: 0;
  }
  .mavi-supervision-drawer {
    background: rgb(var(--c-surface-elevated, var(--c-surface)) / 0.55);
  }
  .mavi-drawer-card {
    border-radius: 0.5rem;
    border: 1px solid rgb(var(--c-border) / 0.8);
    background: rgb(var(--c-surface));
    padding: 0.75rem;
  }
  .mavi-overlap-list {
    border-radius: 0.375rem;
    border: 1px solid rgb(var(--c-border) / 0.7);
    background: rgb(var(--c-bg-sunken, var(--c-surface)) / 0.65);
  }
  .mavi-metric-box {
    border-radius: 0.375rem;
    border: 1px solid rgb(var(--c-border) / 0.7);
    background: rgb(var(--c-bg-sunken, var(--c-surface)) / 0.65);
    padding: 0.375rem 0.625rem;
  }
  @media (prefers-reduced-motion: reduce) {
    :global(.gp-agent-spinner),
    .mavi-status-dot {
      animation: none;
    }
  }
  :global(html[data-motion="reduced"]) :global(.gp-agent-spinner),
  :global(html[data-motion="reduced"]) .mavi-status-dot {
    animation: none;
  }
</style>
