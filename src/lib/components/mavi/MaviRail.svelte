<script lang="ts">
  /**
   * Threads, grouped by where they run, each with one status. The most urgent
   * status sorts first within a group ("Needs you" above "Working" above
   * finished work not yet looked at), then the most recent.
   *
   * Each thread can be renamed in place (the pencil, or a double-click on its
   * title) and removed after a confirmation that says what removal ends.
   */
  import { tick, type Snippet } from "svelte";
  import { Columns2, Plus, Puzzle, Server, Laptop, Trash, Pencil, Search, X, MessagesSquare } from "@lucide/svelte";
  import { askConfirm } from "../../stores/modalStore";
  import { harnessIconKind, harnessShortLabel, matchesThreadFilter } from "../../mavi/harnesses";
  import { maviStore } from "../../mavi/store.svelte";
  import { classifyRailKeyAction } from "../../mavi/triageJump";
  import { isHighContext, isRateLimited, railTelemetryBadge } from "../../mavi/telemetry";
  import {
    STATUS_LABEL,
    STATUS_PRIORITY,
    backendLabel,
    canonicalLocalRoot,
    disambiguatedTargetLabels,
    statusTone,
    targetGroupKey,
    type ThreadRecord,
  } from "../../mavi/threads";
  import { formatRateLimitCountdown } from "../../mavi/rateLimit";
  import type { MaviContextTelemetry } from "../../mavi/types";
  import { formatAge } from "../../storage/format";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import LauncherIcon from "../LauncherIcon.svelte";

  let {
    onNew,
    onOpen,
    onOpenSplit,
    headerActions,
  }: {
    onNew: () => void;
    onOpen: (key: string) => void;
    onOpenSplit?: (key: string) => void;
    headerActions?: Snippet;
  } = $props();

  // Relative ages only need re-rendering while the rail is on screen.
  // When any thread is rate-limited with an active countdown, tick every second.
  let now = $state(Date.now());
  $effect(() => createAdaptiveTimer(() => (now = Date.now()), 30_000));
  let hasRateLimited = $derived(
    maviStore.records.some((r) => {
      const s = maviStore.summaryOf(r);
      return s?.phase === "rate_limited" && Boolean(s.rate_limit?.auto_resume && s.rate_limit?.resume_at_ms);
    }),
  );
  $effect(() => {
    if (!hasRateLimited) return;
    now = Date.now();
    const id = setInterval(() => {
      now = Date.now();
    }, 1000);
    return () => clearInterval(id);
  });

  type RailFilter = "all" | "needs_you" | "working" | "failed" | "high_context";

  const FILTER_CHIPS: readonly { id: RailFilter; label: string }[] = [
    { id: "all", label: "All" },
    { id: "needs_you", label: "Needs you" },
    { id: "working", label: "Working" },
    { id: "failed", label: "Failed" },
    { id: "high_context", label: "High context" },
  ];

  let query = $state("");
  let statusFilter = $state<RailFilter>("all");

  function telemetryFor(record: ThreadRecord): MaviContextTelemetry | null {
    return maviStore.summaryOf(record)?.context_telemetry ?? maviStore.timelines[record.key]?.contextTelemetry ?? null;
  }

  let filterCounts = $derived.by(() => {
    const counts: Record<RailFilter, number> = {
      all: maviStore.records.length,
      needs_you: 0,
      working: 0,
      failed: 0,
      high_context: 0,
    };
    for (const record of maviStore.records) {
      const st = maviStore.status(record);
      if (st === "needs_you") counts.needs_you += 1;
      else if (st === "working") counts.working += 1;
      else if (st === "failed") counts.failed += 1;
      const t = telemetryFor(record);
      if (isHighContext(t) || isRateLimited(t)) counts.high_context += 1;
    }
    return counts;
  });

  let groups = $derived.by(() => {
    const disambiguated = disambiguatedTargetLabels(maviStore.records.map((r) => r.target));
    const byTarget = new Map<string, { key: string; label: string; fullPath: string; ssh: boolean; records: ThreadRecord[] }>();
    for (const record of maviStore.records) {
      const st = maviStore.status(record);
      const telemetry = telemetryFor(record);
      if (statusFilter === "needs_you" && st !== "needs_you") continue;
      if (statusFilter === "working" && st !== "working") continue;
      if (statusFilter === "failed" && st !== "failed") continue;
      if (statusFilter === "high_context" && !isHighContext(telemetry) && !isRateLimited(telemetry)) continue;

      const key = targetGroupKey(record.target);
      const label = disambiguated.get(key) ?? (record.target.kind === "ssh" ? `${record.target.host}:${record.target.dir}` : canonicalLocalRoot(record.target.root));
      const fullPath = record.target.kind === "ssh" ? `${record.target.host}:${record.target.dir}` : canonicalLocalRoot(record.target.root);
      if (query.trim().length > 0) {
        const harness = maviStore.harnessOf(record);
        const statusText = STATUS_LABEL[st];
        if (
          !matchesThreadFilter(query, {
            title: record.title,
            // The disambiguated label and the full root path both match.
            targetLabel: `${label} ${fullPath}`,
            statusLabel: statusText,
            // The cached launcher label (for an ACP profile that is off-host) also matches.
            harness: { ...harness, label: `${harness.label} ${backendLabel(record)}` },
          })
        ) {
          continue;
        }
      }
      const group = byTarget.get(key) ?? { key, label, fullPath, ssh: record.target.kind === "ssh", records: [] };
      group.records.push(record);
      byTarget.set(key, group);
    }
    // Each status once, not once per comparison.
    const rank = new Map(maviStore.records.map((r) => [r.key, STATUS_PRIORITY.indexOf(maviStore.status(r))]));
    for (const group of byTarget.values()) {
      group.records.sort((a, b) => rank.get(a.key)! - rank.get(b.key)! || b.lastActivityAt - a.lastActivityAt);
    }
    return [...byTarget.values()];
  });

  let renaming = $state<string | null>(null);
  let draftTitle = $state("");
  let renameField: HTMLInputElement | undefined = $state();
  let navEl: HTMLElement | undefined = $state();
  let focusedKey = $state<string | null>(null);
  const flatKeys = $derived(groups.flatMap((group) => group.records.map((r) => r.key)));

  function focusThreadButton(key: string | null) {
    if (!key || !navEl) return;
    focusedKey = key;
    const target = [...navEl.querySelectorAll<HTMLButtonElement>("[data-thread-key]")].find(
      (btn) => btn.dataset.threadKey === key,
    );
    target?.focus();
  }

  function handleRailKeydown(event: KeyboardEvent) {
    const target = event.target as HTMLElement | null;
    const isInput =
      target?.tagName === "INPUT" ||
      target?.tagName === "TEXTAREA" ||
      target?.tagName === "SELECT" ||
      target?.isContentEditable === true;
    const targetThreadKey =
      (target?.closest?.("[data-thread-key]") as HTMLElement | null)?.dataset.threadKey ?? null;

    const action = classifyRailKeyAction({
      key: event.key,
      defaultPrevented: event.defaultPrevented,
      isComposing: event.isComposing,
      metaKey: event.metaKey,
      ctrlKey: event.ctrlKey,
      altKey: event.altKey,
      renaming: renaming !== null,
      isInput,
      targetThreadKey,
      flatKeys,
      focusedKey,
      openKey: maviStore.openKey,
    });

    if (action.kind === "focus") {
      event.preventDefault();
      focusThreadButton(action.key);
    } else if (action.kind === "open") {
      event.preventDefault();
      onOpen(action.key);
    }
  }

  async function startRename(record: ThreadRecord) {
    renaming = record.key;
    draftTitle = record.title;
    await tick();
    renameField?.select();
  }

  function finishRename(save: boolean) {
    if (renaming && save) maviStore.rename(renaming, draftTitle);
    renaming = null;
  }

  async function remove(record: ThreadRecord) {
    const summary = maviStore.summaryOf(record);
    const live = !!summary && summary.phase !== "ended";
    const backendName = backendLabel(record);
    const ok = await askConfirm({
      title: "Remove this thread",
      message:
        `Removes “${record.title}” from Mavi's list` +
        (live ? " and ends its agent" : "") +
        `. ${backendName} keeps its conversation transcript` +
        (record.conversationId
          ? record.backend === "claude"
            ? `, so it can still be resumed in a terminal with its id ${record.conversationId}.`
            : ` (id ${record.conversationId}).`
          : "."),
      confirmLabel: "Remove",
    });
    if (ok) maviStore.forget(record.key);
  }

  function age(ms: number): string {
    void now;
    return ms ? formatAge(ms) : "";
  }
</script>

<!-- Justified: ArrowUp/ArrowDown and j/k rove between the thread buttons and
     Enter opens the focused one; the keys bubble here from native buttons and
     the nav is not a focus stop. -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<nav
  bind:this={navEl}
  class="mavi-rail flex flex-col min-h-0 h-full"
  aria-label="Mavi threads"
  onkeydown={handleRailKeydown}
>
  <div class="mavi-rail-head flex items-center gap-2">
    <span class="text-xs font-medium text-textPrimary">Threads</span>
    {#if maviStore.records.length > 0}
      <span class="gp-chip" data-kind="count" data-tone="neutral">{maviStore.records.length}</span>
    {/if}
    {#if headerActions}
      <div class="ml-auto flex items-center gap-1 shrink-0">
        {@render headerActions()}
        <button class="gp-btn" data-variant="primary" onclick={onNew} title="Start a new thread">
          <Plus size={12} aria-hidden="true" /> New
        </button>
      </div>
    {:else}
      <button class="gp-btn ml-auto" data-variant="primary" onclick={onNew} title="Start a new thread">
        <Plus size={12} aria-hidden="true" /> New
      </button>
    {/if}
  </div>
  <div class="mavi-rail-search">
    <div class="relative flex items-center">
      <Search size={12} class="mavi-search-icon text-faint pointer-events-none" aria-hidden="true" />
      <input
        type="text"
        bind:value={query}
        class="gp-field w-full pl-7 {query.length > 0 ? 'pr-7' : ''}"
        data-size="sm"
        placeholder="Filter threads by title or agent…"
        aria-label="Filter threads by title or agent"
      />
      {#if query.length > 0}
        <span class="mavi-search-clear">
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Clear thread filter"
            title="Clear filter"
            onclick={() => (query = "")}
          >
            <X size={11} aria-hidden="true" />
          </button>
        </span>
      {/if}
    </div>
    <div class="mavi-rail-filters flex flex-wrap items-center gap-1 mt-1.5" role="group" aria-label="Filter threads by status" data-testid="mavi-rail-filters">
      {#each FILTER_CHIPS as chip (chip.id)}
        {@const active = statusFilter === chip.id}
        {@const count = filterCounts[chip.id]}
        <button
          type="button"
          class="gp-chip mavi-filter-chip"
          data-tone={active ? "accent" : "neutral"}
          data-active={active ? "true" : "false"}
          aria-pressed={active}
          onclick={() => (statusFilter = chip.id)}
        >
          {chip.label}{#if chip.id !== "all" && count > 0}&nbsp;{count}{/if}
        </button>
      {/each}
    </div>
  </div>
  <div class="flex-1 min-h-0 overflow-y-auto py-1">
    {#if maviStore.records.length === 0}
      <div class="flex flex-col items-center text-center px-4 py-8 gap-2">
        <span class="mavi-empty-badge flex items-center justify-center rounded-xl text-textMuted">
          <MessagesSquare size={16} aria-hidden="true" />
        </span>
        <p class="text-xs font-medium text-textPrimary">No threads yet</p>
        <p class="text-meta text-textMuted">A thread is one conversation with an agent in one repository or on one host.</p>
      </div>
    {:else if groups.length === 0}
      <div class="px-3 py-4 text-meta text-textMuted">
        <p>No threads match the current filter.</p>
        <button
          class="gp-btn mt-1.5"
          data-variant="ghost"
          onclick={() => {
            query = "";
            statusFilter = "all";
          }}
        >
          Clear filters
        </button>
      </div>
    {/if}
    {#each groups as group (group.key)}
      <div class="mavi-group-label flex items-center gap-1.5 gp-label" data-group-key={group.key}>
        {#if group.ssh}<Server size={11} aria-hidden="true" />{:else}<Laptop size={11} aria-hidden="true" />{/if}
        <span class="truncate" title={group.fullPath}>{group.label}</span>
      </div>
      <ul>
        {#each group.records as record (record.key)}
          {@const status = maviStore.status(record)}
          {@const tone = statusTone(status)}
          {@const summary = maviStore.summaryOf(record)}
          {@const rlResumeAt =
            status === "rate_limited" && summary?.rate_limit?.auto_resume ? summary.rate_limit.resume_at_ms : null}
          {@const harness = maviStore.harnessOf(record)}
          {@const hIcon = harnessIconKind(harness.id)}
          {@const telemetryBadge = railTelemetryBadge(telemetryFor(record))}
          <li
            class="mavi-thread"
            class:mavi-thread-open={maviStore.openKey === record.key}
            class:mavi-thread-shown={maviStore.openKey !== record.key && !!maviStore.paneShowing(record.key)}
          >
            {#if renaming === record.key}
              <form
                class="mavi-thread-row rounded-lg flex items-center gap-2"
                onsubmit={(e) => {
                  e.preventDefault();
                  finishRename(true);
                }}
              >
                <input
                  bind:this={renameField}
                  bind:value={draftTitle}
                  class="gp-field w-full text-xs"
                  aria-label="Thread name"
                  maxlength="200"
                  onblur={() => finishRename(true)}
                  onkeydown={(e) => {
                    if (e.key === "Escape") {
                      e.preventDefault();
                      finishRename(false);
                    }
                  }}
                />
              </form>
            {:else}
              <button
                class="mavi-thread-row rounded-lg flex items-start gap-2 w-full text-left"
                data-thread-key={record.key}
                aria-current={maviStore.openKey === record.key ? "true" : undefined}
                onfocus={() => (focusedKey = record.key)}
                onclick={() => {
                  focusedKey = record.key;
                  onOpen(record.key);
                }}
                ondblclick={() => void startRename(record)}
              >
                <span
                  class="mavi-dot mt-1.5"
                  class:animate-pulse={tone === "accent" || status === "rate_limited"}
                  data-tone={tone}
                  aria-hidden="true"
                ></span>
                <span class="min-w-0 flex-1">
                  <span class="block truncate text-xs text-textPrimary">{record.title}</span>
                  {#if record.target.kind === "ssh" || (status === "not_running" && record.conversationId)}
                    <span class="block truncate text-micro text-textMuted">
                      {record.target.kind === "ssh" ? "SSH" : ""}{record.target.kind === "ssh" && status === "not_running" && record.conversationId ? " · " : ""}{status === "not_running" && record.conversationId ? "Resumable" : ""}
                    </span>
                  {/if}
                  <span class="mt-0.5 flex items-center justify-between gap-1.5 min-w-0">
                    <span class="flex items-center gap-1.5 text-micro min-w-0">
                      <span
                        class="truncate"
                        class:tabular-nums={rlResumeAt !== null}
                        class:text-warn={tone === "warn"}
                        class:text-danger={tone === "danger"}
                        class:text-textMuted={tone !== "warn" && tone !== "danger"}
                      >
                        {#if rlResumeAt !== null}
                          {STATUS_LABEL[status]} · {formatRateLimitCountdown(rlResumeAt - now)}
                        {:else}
                          {STATUS_LABEL[status]}{record.lastActivityAt ? ` · ${age(record.lastActivityAt)}` : ""}
                        {/if}
                      </span>
                      {#if telemetryBadge}
                        <span
                          class="gp-chip shrink-0 mavi-telemetry-chip"
                          data-tone={telemetryBadge.tone}
                          data-testid="mavi-rail-telemetry-badge"
                          title={telemetryBadge.title}
                        >
                          {telemetryBadge.label}
                        </span>
                      {/if}
                    </span>
                    <span
                      class="mavi-rail-harness inline-flex items-center gap-1 shrink-0 text-micro text-textMuted"
                      title={harness.label}
                      data-testid={`mavi-rail-harness-${record.key}`}
                    >
                      {#if hIcon}
                        <LauncherIcon kind={hIcon} size={10} />
                      {:else}
                        <Puzzle size={10} aria-hidden="true" />
                      {/if}
                      <span class="truncate max-w-20">{harnessShortLabel(harness)}</span>
                    </span>
                  </span>
                </span>
              </button>
              <span class="mavi-thread-actions rounded-full flex items-center gap-0.5">
                {#if onOpenSplit}
                  <button
                    class="gp-icon-btn"
                    data-size="sm"
                    aria-label="Open {record.title} in a split pane"
                    title="Open beside the current conversation"
                    onclick={() => onOpenSplit(record.key)}
                  >
                    <Columns2 size={11} aria-hidden="true" />
                  </button>
                {/if}
                <button
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label="Rename {record.title}"
                  title="Rename"
                  onclick={() => void startRename(record)}
                >
                  <Pencil size={11} aria-hidden="true" />
                </button>
                <button
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label="Remove {record.title} from the list"
                  title="Remove from the list (ends its agent)"
                  onclick={() => void remove(record)}
                >
                  <Trash size={11} aria-hidden="true" />
                </button>
              </span>
            {/if}
          </li>
        {/each}
      </ul>
    {/each}
  </div>
</nav>

<style>
  .mavi-rail {
    border-right: 1px solid var(--gp-edge-soft);
  }
  .mavi-rail-head {
    min-height: 44px;
    padding: 6px 10px 6px 12px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-empty-badge {
    width: 32px;
    height: 32px;
    background: rgb(var(--c-surface) / 0.9);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-rail-search {
    padding: 8px 10px 6px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-filter-chip {
    cursor: pointer;
    border: 1px solid transparent;
    font-size: 10px;
    line-height: 1.2;
    padding: 2px 6px;
  }
  .mavi-filter-chip[data-active="true"] {
    border-color: rgb(var(--c-accent) / 0.45);
  }
  .mavi-telemetry-chip {
    font-size: 10px;
    line-height: 1.1;
    padding: 1px 5px;
  }
  .mavi-rail-search :global(.mavi-search-icon) {
    position: absolute;
    left: 9px;
  }
  .mavi-search-clear {
    position: absolute;
    right: 2px;
  }
  .mavi-group-label {
    padding: 10px 12px 4px;
  }
  .mavi-thread {
    position: relative;
    margin: 2px 6px;
  }
  .mavi-thread-row {
    padding: 8px 10px;
    transition: background-color var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-thread-row:hover,
  .mavi-thread-open .mavi-thread-row {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .mavi-thread-open .mavi-thread-row {
    box-shadow: inset 2px 0 0 rgb(var(--c-accent));
  }
  /* On screen in another pane: marked, but not as the one the rail acts on. */
  .mavi-thread-shown .mavi-thread-row {
    box-shadow: inset 2px 0 0 rgb(var(--c-accent) / 0.35);
  }
  .mavi-thread-actions {
    position: absolute;
    right: 6px;
    top: 50%;
    transform: translateY(-50%);
    padding: 1px 2px;
    background: rgb(var(--c-surface) / 0.9);
    border: 1px solid var(--gp-edge-soft);
    opacity: 0;
    pointer-events: none;
    transition: opacity var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-thread:hover .mavi-thread-actions,
  .mavi-thread:focus-within .mavi-thread-actions {
    opacity: 1;
    pointer-events: auto;
  }
  .mavi-dot {
    flex: 0 0 auto;
    width: 7px;
    height: 7px;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-text-faint));
  }
  .mavi-dot[data-tone="warn"] {
    background: rgb(var(--c-warn));
    box-shadow: 0 0 0 3px rgb(var(--c-warn) / 0.2);
  }
  .mavi-dot[data-tone="accent"] {
    background: rgb(var(--c-accent));
  }
  .mavi-dot[data-tone="danger"] {
    background: rgb(var(--c-danger));
  }
  .mavi-dot[data-tone="ok"] {
    background: rgb(var(--c-ok));
  }
</style>
