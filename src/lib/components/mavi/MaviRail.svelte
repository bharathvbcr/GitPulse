<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Threads, grouped by where they run, each with one status. The most urgent
   * status sorts first within a group ("Needs you" above "Working" above
   * finished work not yet looked at), then the most recent. A thread another
   * one delegated is listed under it, wherever its worktree is (`railGroups`).
   *
   * Each thread can be renamed in place (the pencil, or a double-click on its
   * title) and removed after a confirmation that says what removal ends.
   */
  import { tick } from "svelte";
  import Columns2 from "@lucide/svelte/icons/columns-2";
  import CornerDownRight from "@lucide/svelte/icons/corner-down-right";
  import Plus from "@lucide/svelte/icons/plus";
  import Server from "@lucide/svelte/icons/server";
  import Laptop from "@lucide/svelte/icons/laptop";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import Pencil from "@lucide/svelte/icons/pencil";
  import Search from "@lucide/svelte/icons/search";
  import X from "@lucide/svelte/icons/x";
  import MessagesSquare from "@lucide/svelte/icons/messages-square";
  import { askConfirm } from "../../stores/modalStore";
  import { maviStore } from "../../mavi/store.svelte";
  import { stepRailThreadKey } from "../../mavi/triageJump";
  import { DELEGATION_STATUS_LABEL, DELEGATIONS_UNKNOWN } from "../../mavi/delegation";
  import { acpLaunchers } from "../../mavi/launchers.svelte";
  import { conversationKeptBy, providerLabel } from "../../mavi/providers";
  import { groupDiscoveredSessions, parseSnippetParts, railGroups } from "../../mavi/rail";
  import { backendOf, STATUS_LABEL, statusTone, targetLabel, type ThreadRecord, type ThreadStatus } from "../../mavi/threads";
  import type { MaviDiscoveredSession } from "../../mavi/types";
  import { formatAge } from "../../storage/format";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import MaviMessageSearch from "./MaviMessageSearch.svelte";
  import MaviProviderIcon from "./MaviProviderIcon.svelte";

  let {
    onNew,
    onOpen,
    onOpenSplit,
    onOpenHit,
  }: { onNew: () => void; onOpen: (key: string) => void; onOpenSplit?: (key: string) => void; onOpenHit?: (key: string, query: string) => void } = $props();

  // Relative ages only need re-rendering while the rail is on screen.
  let now = $state(Date.now());
  $effect(() => createAdaptiveTimer(() => (now = Date.now()), 30_000));

  let query = $state("");
  let messageSearch: ReturnType<typeof MaviMessageSearch> | undefined = $state();
  let adoptingId = $state<string | null>(null);

  let groups = $derived(railGroups(maviStore.records, (record) => maviStore.status(record), query));
  let discoveredGroups = $derived(groupDiscoveredSessions(maviStore.discoveredSessions, maviStore.records, query));
  let trimmedQuery = $derived(query.trim());

  $effect(() => {
    const q = trimmedQuery;
    if (!q) {
      maviStore.clearSearch();
      return;
    }
    const timer = setTimeout(() => {
      void maviStore.searchSessions(q);
    }, 150);
    return () => clearTimeout(timer);
  });

  async function openOrAdoptSession(session: MaviDiscoveredSession) {
    const normRoot = session.repoRoot?.trim().replace(/[\\/]+$/, "") ?? "";
    const existing = maviStore.records.find(
      (r) =>
        backendOf(r) === session.backend &&
        r.conversationId?.toLowerCase() === session.resumeId.toLowerCase() &&
        (!normRoot || (r.target.kind === "local" && r.target.root.replace(/[\\/]+$/, "") === normRoot)),
    );
    if (existing) {
      onOpen(existing.key);
      return;
    }
    if (!session.repoRoot) return;
    adoptingId = session.sourcePath;
    try {
      const key = await maviStore.adopt({
        root: session.repoRoot,
        conversationId: session.resumeId,
        mode: "ask",
        title: session.title,
        backend: session.backend,
        launcherId: session.launcherId,
      });
      onOpen(key);
    } finally {
      adoptingId = null;
    }
  }

  let renaming = $state<string | null>(null);
  let draftTitle = $state("");
  let renameField: HTMLInputElement | undefined = $state();
  let navEl: HTMLElement | undefined = $state();
  let focusedKey = $state<string | null>(null);
  const flatKeys = $derived(groups.flatMap((group) => group.rows.map((row) => row.record.key)));

  function focusThreadButton(key: string | null) {
    if (!key || !navEl) return;
    focusedKey = key;
    const target = [...navEl.querySelectorAll<HTMLButtonElement>("[data-thread-key]")].find(
      (btn) => btn.dataset.threadKey === key,
    );
    target?.focus();
  }

  function handleRailKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || renaming !== null) return;
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const target = event.target as HTMLElement | null;
    const isInput =
      target?.tagName === "INPUT" ||
      target?.tagName === "TEXTAREA" ||
      target?.tagName === "SELECT" ||
      target?.isContentEditable === true;

    const lower = event.key.toLowerCase();
    const isDown = event.key === "ArrowDown" || (!isInput && lower === "j");
    const isUp = event.key === "ArrowUp" || (!isInput && lower === "k");

    if (isDown || isUp) {
      if (flatKeys.length === 0) return;
      event.preventDefault();
      const nextKey = stepRailThreadKey(flatKeys, focusedKey ?? maviStore.openKey, isDown ? 1 : -1);
      focusThreadButton(nextKey);
      return;
    }

    // Enter on New, Rename, Remove and the other controls presses that control.
    const onControl = !!target?.closest?.("button, a") && !target.closest("[data-thread-key]");
    if (event.key === "Enter" && !isInput && !onControl) {
      const activeKey =
        (target?.closest?.("[data-thread-key]") as HTMLElement | null)?.dataset.threadKey ??
        focusedKey ??
        maviStore.openKey;
      if (activeKey && flatKeys.includes(activeKey)) {
        event.preventDefault();
        onOpen(activeKey);
      }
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
    const delegated = maviStore.unfinishedDelegations(record.key).length;
    const ok = await askConfirm({
      title: "Remove this thread",
      message:
        `Removes “${record.title}” from Mavi's list` +
        (live ? " and ends its agent" : "") +
        ". " +
        (delegated > 0
          ? `${delegated === 1 ? "The thread it delegated is still running and ends" : `${delegated} threads it delegated are still running and end`} too; what they changed stays in their worktrees. `
          : "") +
        (maviStore.delegationsUnknown(record.key) ? `${DELEGATIONS_UNKNOWN} ` : "") +
        conversationKeptBy(record),
      confirmLabel: "Remove",
    });
    if (ok) maviStore.forget(record.key);
  }

  /** A child's agent is stopped once it settles, so how it settled says more than "Not running". */
  function statusText(record: ThreadRecord, status: ThreadStatus): string {
    const delegation = status === "not_running" ? maviStore.delegationOf(record) : null;
    return delegation ? DELEGATION_STATUS_LABEL[delegation.status] : STATUS_LABEL[status];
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
    <button class="gp-btn ml-auto" data-variant="primary" onclick={onNew} title="Start a new thread">
      <Plus size={12} aria-hidden="true" /> New
    </button>
  </div>
  {#if maviStore.records.length >= 6}
    <div class="mavi-rail-search">
      <div class="relative flex items-center">
        <Search size={12} class="mavi-search-icon text-faint pointer-events-none" aria-hidden="true" />
        <input
          type="text"
          bind:value={query}
          class="gp-field w-full pl-7 {query.length > 0 ? 'pr-7' : ''}"
          style:padding-left="28px"
          data-size="sm"
          placeholder="Filter threads…"
          aria-label="Filter threads"
          onkeydown={(event) => {
            if (event.key !== "Enter" || event.isComposing) return;
            event.preventDefault();
            void messageSearch?.run();
          }}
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
    </div>
  {/if}
  <div class="flex-1 min-h-0 overflow-y-auto py-1">
    {#if trimmedQuery.length > 0 && maviStore.searchHits.length > 0}
      <div class="mavi-section-label gp-label" data-testid="mavi-search-hits-heading">
        Transcript matches ({maviStore.searchHits.length})
      </div>
      <ul data-testid="mavi-search-hits">
        {#each maviStore.searchHits as hit (hit.sourcePath)}
          <li class="mavi-thread">
            <button
              type="button"
              class="mavi-thread-row rounded-lg flex flex-col gap-1 w-full text-left"
              data-testid="mavi-search-hit"
              disabled={adoptingId === hit.sourcePath}
              onclick={() => void openOrAdoptSession(hit)}
            >
              <span class="flex items-center gap-1.5 text-xs text-textPrimary min-w-0 w-full">
                <span class="truncate min-w-0 flex-1 font-medium">{hit.title}</span>
                <MaviProviderIcon backend={hit.backend} size={11} label={providerLabel(hit.backend, hit.launcherId, acpLaunchers.profiles)} />
              </span>
              <span class="mavi-snippet text-micro text-textMuted" data-testid="mavi-search-snippet">
                {#each parseSnippetParts(hit.snippet) as part}
                  {#if part.hit}<mark class="mavi-snippet-hit">{part.text}</mark>{:else}{part.text}{/if}
                {/each}
              </span>
              <span class="block text-micro text-textMuted">
                {hit.repoRoot ? targetLabel({ kind: "local", root: hit.repoRoot }) : "External"}{hit.updatedAtMs ? ` · ${age(hit.updatedAtMs)}` : ""}
              </span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
    {#if maviStore.records.length === 0 && discoveredGroups.length === 0 && maviStore.searchHits.length === 0}
      <div class="flex flex-col items-center text-center px-4 py-8 gap-2">
        <span class="mavi-empty-badge flex items-center justify-center rounded-xl text-textMuted">
          <MessagesSquare size={16} aria-hidden="true" />
        </span>
        <p class="text-xs font-medium text-textPrimary">No threads yet</p>
        <p class="text-meta text-textMuted">A thread is one conversation with an agent in one repository or on one host.</p>
      </div>
    {:else if trimmedQuery.length > 0 && groups.length === 0 && discoveredGroups.length === 0 && maviStore.searchHits.length === 0 && !maviStore.searching}
      <div class="px-3 py-4 text-meta text-textMuted">
        <p>No threads or transcripts match “{trimmedQuery}”.</p>
        <button class="gp-btn mt-1.5" data-variant="ghost" onclick={() => (query = "")}>Clear search</button>
      </div>
    {/if}
    {#each groups as group (group.label + group.ssh)}
      <div class="mavi-group-label flex items-center gap-1.5 gp-label">
        {#if group.ssh}<Server size={11} aria-hidden="true" />{:else}<Laptop size={11} aria-hidden="true" />{/if}
        <span class="truncate" title={group.label}>{group.label}</span>
      </div>
      <ul>
        {#each group.rows as { record, child } (record.key)}
          {@const status = maviStore.status(record)}
          {@const tone = statusTone(status)}
          <li
            class="mavi-thread"
            class:mavi-thread-child={child}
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
                <span class="mavi-dot mt-1.5" class:animate-pulse={tone === "accent"} data-tone={tone} aria-hidden="true"></span>
                <span class="min-w-0 flex-1">
                  <span class="flex items-center gap-1.5 text-xs text-textPrimary min-w-0">
                    {#if child}<CornerDownRight size={11} class="shrink-0 text-textMuted" aria-hidden="true" /><span class="sr-only">Delegated:</span>{/if}
                    <span class="truncate min-w-0">{record.title}</span>
                    <MaviProviderIcon backend={backendOf(record)} size={11} label={providerLabel(backendOf(record), record.launcherId, acpLaunchers.profiles)} />
                  </span>
                  <span class="block text-micro" class:text-warn={tone === "warn"} class:text-danger={tone === "danger"} class:text-textMuted={tone !== "warn" && tone !== "danger"}>
                    {statusText(record, status)}{record.lastActivityAt ? ` · ${age(record.lastActivityAt)}` : ""}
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
                  <Trash2 size={11} aria-hidden="true" />
                </button>
              </span>
            {/if}
          </li>
        {/each}
      </ul>
    {/each}
    {#if onOpenHit && maviStore.records.length >= 6}
      <MaviMessageSearch bind:this={messageSearch} {query} {onOpenHit} />
    {/if}
    {#if discoveredGroups.length > 0}
      <div class="mavi-discovered-section" data-testid="mavi-discovered-sessions">
        <div class="mavi-section-label gp-label">Discovered CLI sessions</div>
        {#each discoveredGroups as dgroup (dgroup.repoRoot ?? "__external__")}
          <div class="mavi-group-label flex items-center gap-1.5 gp-label">
            <Laptop size={11} aria-hidden="true" />
            <span class="truncate" title={dgroup.repoRoot ?? dgroup.label}>{dgroup.label}</span>
          </div>
          <ul>
            {#each dgroup.sessions as session (session.sourcePath)}
              <li class="mavi-thread">
                <button
                  type="button"
                  class="mavi-thread-row rounded-lg flex items-start gap-2 w-full text-left"
                  data-testid="mavi-discovered-item"
                  disabled={adoptingId === session.sourcePath || !session.repoRoot}
                  title={session.repoRoot ? `Resume in ${session.repoRoot}` : "Repository path unavailable"}
                  onclick={() => void openOrAdoptSession(session)}
                >
                  <span class="mavi-dot mt-1.5" data-tone="muted" aria-hidden="true"></span>
                  <span class="min-w-0 flex-1">
                    <span class="flex items-center gap-1.5 text-xs text-textPrimary min-w-0">
                      <span class="truncate min-w-0">{session.title}</span>
                      <MaviProviderIcon backend={session.backend} size={11} label={providerLabel(session.backend, session.launcherId, acpLaunchers.profiles)} />
                    </span>
                    <span class="block text-micro text-textMuted">
                      {adoptingId === session.sourcePath ? "Resuming…" : `${session.turnCount} ${session.turnCount === 1 ? "turn" : "turns"}`}{session.updatedAtMs ? ` · ${age(session.updatedAtMs)}` : ""}
                    </span>
                  </span>
                </button>
              </li>
            {/each}
          </ul>
        {/each}
      </div>
    {/if}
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
    padding: 8px 10px 4px;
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
  .mavi-section-label {
    padding: 10px 12px 2px;
    color: rgb(var(--c-text-muted));
  }
  .mavi-discovered-section {
    margin-top: 8px;
    padding-top: 4px;
    border-top: 1px solid var(--gp-edge-soft);
  }
  .mavi-snippet {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    line-height: 1.35;
  }
  .mavi-snippet-hit {
    background: rgb(var(--c-accent) / 0.22);
    color: rgb(var(--c-text-primary));
    border-radius: var(--gp-r-xs);
    padding: 0 2px;
  }
  .mavi-thread {
    position: relative;
    margin: 2px 6px;
  }
  .mavi-thread-child {
    margin-left: 20px;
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
