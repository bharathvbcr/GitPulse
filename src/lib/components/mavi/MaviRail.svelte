<script lang="ts">
  /**
   * Threads, grouped by canonical repository path or SSH host, each with one
   * status. Supports Active / Archived tabs backed by `mavi_store.sqlite`,
   * SQLite pagination, and cross-repository FTS5 full-text search with turn
   * snippet previews.
   */
  import { tick } from "svelte";
  import {
    Archive,
    ArchiveRestore,
    Columns2,
    Plus,
    Server,
    Laptop,
    Trash2,
    Pencil,
    Search,
    X,
    MessagesSquare,
    LoaderCircle,
  } from "@lucide/svelte";
  import { askConfirm } from "../../stores/modalStore";
  import { maviStore } from "../../mavi/store.svelte";
  import { stepRailThreadKey } from "../../mavi/triageJump";
  import {
    STATUS_LABEL,
    STATUS_PRIORITY,
    canonicalTargetKey,
    disambiguateLocalLabels,
    normalizeLocalRoot,
    statusTone,
    targetLabel,
    type ThreadRecord,
  } from "../../mavi/threads";
  import type { MaviBackend, MaviSearchHit, MaviTarget } from "../../mavi/types";
  import { formatAge } from "../../storage/format";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  let {
    onNew,
    onOpen,
    onOpenSplit,
  }: { onNew: () => void; onOpen: (key: string) => void; onOpenSplit?: (key: string) => void } = $props();

  // Relative ages only need re-rendering while the rail is on screen.
  let now = $state(Date.now());
  $effect(() => createAdaptiveTimer(() => (now = Date.now()), 30_000));

  let query = $state("");
  let tab = $state<"active" | "archived">("active");
  let ftsHits = $state<MaviSearchHit[]>([]);
  let searching = $state(false);
  let loadingMore = $state(false);
  let searchSeq = 0;

  let activeCount = $derived(
    Math.max(maviStore.activeCount, maviStore.records.filter((r) => !r.archived).length),
  );
  let archivedCount = $derived(
    Math.max(maviStore.archivedCount, maviStore.records.filter((r) => Boolean(r.archived)).length),
  );
  let hasMore = $derived(tab === "archived" ? maviStore.hasMoreArchived : maviStore.hasMoreActive);
  let isSearching = $derived(query.trim().length > 0);

  $effect(() => {
    const q = query.trim();
    const currentTab = tab;
    if (!q) {
      ftsHits = [];
      searching = false;
      return;
    }
    const seq = ++searchSeq;
    searching = true;
    const timer = setTimeout(() => {
      void maviStore
        .searchThreads(q, {
          archived: currentTab === "archived" ? true : null,
          limit: 40,
        })
        .then((hits) => {
          if (seq !== searchSeq) return;
          ftsHits = hits;
        })
        .catch(() => {
          if (seq !== searchSeq) return;
          ftsHits = [];
        })
        .finally(() => {
          if (seq === searchSeq) searching = false;
        });
    }, 160);
    return () => clearTimeout(timer);
  });

  function selectTab(next: "active" | "archived") {
    tab = next;
    if (next === "archived") {
      void maviStore.loadArchived();
    }
  }

  async function handleLoadMore() {
    if (loadingMore) return;
    loadingMore = true;
    try {
      await maviStore.loadMore(tab === "archived");
    } finally {
      loadingMore = false;
    }
  }

  function backendLabel(backend: MaviBackend | undefined, target: MaviTarget, stopped: boolean): string | null {
    if (target.kind === "ssh") return stopped ? "SSH · Offline history" : "SSH";
    if (backend === "codex") return "Codex";
    if (backend === "acp") return "ACP";
    return null;
  }

  function parseSnippet(snippet: string): { text: string; mark: boolean }[] {
    const parts: { text: string; mark: boolean }[] = [];
    let cursor = 0;
    while (cursor < snippet.length) {
      const start = snippet.indexOf("«", cursor);
      if (start < 0) {
        parts.push({ text: snippet.slice(cursor), mark: false });
        break;
      }
      if (start > cursor) {
        parts.push({ text: snippet.slice(cursor, start), mark: false });
      }
      const end = snippet.indexOf("»", start + 1);
      if (end < 0) {
        parts.push({ text: snippet.slice(start + 1), mark: false });
        break;
      }
      parts.push({ text: snippet.slice(start + 1, end), mark: true });
      cursor = end + 1;
    }
    return parts;
  }

  let localLabels = $derived.by(() => {
    const roots: string[] = [];
    for (const r of maviStore.records) {
      if (r.target.kind === "local") roots.push(r.target.root);
    }
    for (const h of ftsHits) {
      if (h.target.kind === "local") roots.push(h.target.root);
    }
    return disambiguateLocalLabels(roots);
  });

  function groupLabelFor(target: MaviTarget): { label: string; title: string; ssh: boolean } {
    if (target.kind === "ssh") {
      const label = `${target.host}:${target.dir}`;
      return { label, title: label, ssh: true };
    }
    const norm = normalizeLocalRoot(target.root);
    return {
      label: localLabels.get(norm) ?? targetLabel(target),
      title: norm || target.root,
      ssh: false,
    };
  }

  let groups = $derived.by(() => {
    const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const byTarget = new Map<
      string,
      { key: string; label: string; title: string; ssh: boolean; records: ThreadRecord[] }
    >();
    const wantArchived = tab === "archived";
    for (const record of maviStore.records) {
      if (Boolean(record.archived) !== wantArchived) continue;
      const meta = groupLabelFor(record.target);
      if (tokens.length > 0) {
        const statusText = STATUS_LABEL[maviStore.status(record)].toLowerCase();
        const haystack = `${record.title.toLowerCase()} ${meta.label.toLowerCase()} ${meta.title.toLowerCase()} ${statusText}`;
        if (!tokens.every((token) => haystack.includes(token))) continue;
      }
      const key = canonicalTargetKey(record.target);
      const group = byTarget.get(key) ?? { key, label: meta.label, title: meta.title, ssh: meta.ssh, records: [] };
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

  let searchGroups = $derived.by(() => {
    const byTarget = new Map<
      string,
      { key: string; label: string; title: string; ssh: boolean; hits: MaviSearchHit[] }
    >();
    for (const hit of ftsHits) {
      const meta = groupLabelFor(hit.target);
      const key = canonicalTargetKey(hit.target);
      const group = byTarget.get(key) ?? { key, label: meta.label, title: meta.title, ssh: meta.ssh, hits: [] };
      group.hits.push(hit);
      byTarget.set(key, group);
    }
    return [...byTarget.values()];
  });

  let renaming = $state<string | null>(null);
  let draftTitle = $state("");
  let renameField: HTMLInputElement | undefined = $state();
  let navEl: HTMLElement | undefined = $state();
  let focusedKey = $state<string | null>(null);
  const flatKeys = $derived(
    isSearching && ftsHits.length > 0
      ? searchGroups.flatMap((g) => g.hits.map((h) => h.threadKey))
      : groups.flatMap((group) => group.records.map((r) => r.key)),
  );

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

    if (event.key === "Enter" && !isInput) {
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
    const ok = await askConfirm({
      title: "Remove this thread",
      message:
        `Removes “${record.title}” from Mavi's saved store` +
        (live ? " and ends its agent" : "") +
        ". Claude Code keeps the conversation's transcript" +
        (record.conversationId ? `, so it can still be resumed in a terminal with its id ${record.conversationId}.` : "."),
      confirmLabel: "Remove",
    });
    if (ok) maviStore.forget(record.key);
  }

  async function openHit(hit: MaviSearchHit) {
    focusedKey = hit.threadKey;
    await maviStore.openSearchHit(hit);
    onOpen(hit.threadKey);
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
    {#if activeCount + archivedCount > 0}
      <span class="gp-chip" data-kind="count" data-tone="neutral">{activeCount + archivedCount}</span>
    {/if}
    <button class="gp-btn ml-auto" data-variant="primary" onclick={onNew} title="Start a new thread">
      <Plus size={12} aria-hidden="true" /> New
    </button>
  </div>

  <div class="mavi-rail-search">
    <div class="relative flex items-center">
      <Search size={12} class="mavi-search-icon text-faint pointer-events-none" aria-hidden="true" />
      <input
        type="text"
        bind:value={query}
        class="gp-field w-full pl-7 {query.length > 0 ? 'pr-7' : ''}"
        data-size="sm"
        placeholder="Search all threads & repos…"
        aria-label="Search threads"
      />
      {#if query.length > 0}
        <span class="mavi-search-clear">
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Clear thread search"
            title="Clear search"
            onclick={() => (query = "")}
          >
            <X size={11} aria-hidden="true" />
          </button>
        </span>
      {/if}
    </div>
    <div class="mavi-rail-tabs flex items-center gap-1 mt-2" role="tablist" aria-label="Thread status filter">
      <button
        type="button"
        role="tab"
        aria-selected={tab === "active"}
        class="mavi-rail-tab flex-1 text-micro font-medium"
        class:mavi-rail-tab-active={tab === "active"}
        onclick={() => selectTab("active")}
      >
        Active ({activeCount})
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={tab === "archived"}
        class="mavi-rail-tab flex-1 text-micro font-medium"
        class:mavi-rail-tab-active={tab === "archived"}
        onclick={() => selectTab("archived")}
      >
        Archived ({archivedCount})
      </button>
    </div>
  </div>

  <div class="flex-1 min-h-0 overflow-y-auto py-1">
    {#if isSearching && ftsHits.length > 0}
      <div class="mavi-search-meta flex items-center justify-between px-3 py-1 text-micro text-textMuted">
        <span>{ftsHits.length} {ftsHits.length === 1 ? "match" : "matches"} across repos</span>
        {#if searching}
          <LoaderCircle size={11} class="animate-spin text-accent" aria-hidden="true" />
        {/if}
      </div>
      {#each searchGroups as group (group.key)}
        <div class="mavi-group-label flex items-center gap-1.5 gp-label">
          {#if group.ssh}<Server size={11} aria-hidden="true" />{:else}<Laptop size={11} aria-hidden="true" />{/if}
          <span class="truncate" title={group.title}>{group.label}</span>
        </div>
        <ul>
          {#each group.hits as hit (`${hit.threadKey}:${hit.turn}`)}
            {@const rec = maviStore.record(hit.threadKey)}
            {@const status = rec ? maviStore.status(rec) : "not_running"}
            {@const tone = statusTone(status)}
            {@const backendNote = backendLabel(hit.backend, hit.target, status === "not_running")}
            <li
              class="mavi-thread"
              class:mavi-thread-open={maviStore.openKey === hit.threadKey}
            >
              <button
                class="mavi-thread-row rounded-lg flex items-start gap-2 w-full text-left"
                data-thread-key={hit.threadKey}
                aria-current={maviStore.openKey === hit.threadKey ? "true" : undefined}
                onfocus={() => (focusedKey = hit.threadKey)}
                onclick={() => void openHit(hit)}
              >
                <span class="mavi-dot mt-1.5" data-tone={tone} aria-hidden="true"></span>
                <span class="min-w-0 flex-1">
                  <span class="flex items-center gap-1.5 min-w-0">
                    <span class="truncate text-xs text-textPrimary flex-1">{hit.title}</span>
                    {#if hit.turn > 0}
                      <span class="gp-chip shrink-0" data-tone="accent">Turn {hit.turn}</span>
                    {/if}
                  </span>
                  <span class="block text-micro text-textMuted mt-0.5">
                    {hit.archived ? "Archived" : STATUS_LABEL[status]}{backendNote ? ` · ${backendNote}` : ""}{hit.lastActivityAt ? ` · ${age(hit.lastActivityAt)}` : ""}
                  </span>
                  {#if hit.snippet}
                    <span class="mavi-search-snippet block text-micro text-textMuted mt-1">
                      {#each parseSnippet(hit.snippet) as part, idx (idx)}
                        {#if part.mark}<mark class="mavi-search-mark">{part.text}</mark>{:else}{part.text}{/if}
                      {/each}
                    </span>
                  {/if}
                </span>
              </button>
            </li>
          {/each}
        </ul>
      {/each}
    {:else if !isSearching && tab === "active" && activeCount === 0 && maviStore.records.length === 0}
      <div class="flex flex-col items-center text-center px-4 py-8 gap-2">
        <span class="mavi-empty-badge flex items-center justify-center rounded-xl text-textMuted">
          <MessagesSquare size={16} aria-hidden="true" />
        </span>
        <p class="text-xs font-medium text-textPrimary">No threads yet</p>
        <p class="text-meta text-textMuted">A thread is one conversation with an agent in one repository or on one host.</p>
      </div>
    {:else if !isSearching && groups.length === 0}
      <div class="flex flex-col items-center text-center px-4 py-8 gap-1.5 text-meta text-textMuted">
        <p class="text-xs font-medium text-textPrimary">
          {tab === "archived" ? "No archived threads" : "No active threads"}
        </p>
        <p>
          {tab === "archived"
            ? "Archived threads stay searchable here without cluttering your active list."
            : "Start a new thread or restore an archived one."}
        </p>
      </div>
    {:else if isSearching && searching && groups.length === 0}
      <div class="flex items-center gap-2 px-3 py-4 text-meta text-textMuted">
        <LoaderCircle size={12} class="animate-spin text-accent" aria-hidden="true" />
        <span>Searching saved history…</span>
      </div>
    {:else if groups.length === 0}
      <div class="px-3 py-4 text-meta text-textMuted">
        <p>No threads match “{query.trim()}”.</p>
        <button class="gp-btn mt-1.5" data-variant="ghost" onclick={() => (query = "")}>Clear search</button>
      </div>
    {:else}
      {#each groups as group (group.key)}
        <div class="mavi-group-label flex items-center gap-1.5 gp-label">
          {#if group.ssh}<Server size={11} aria-hidden="true" />{:else}<Laptop size={11} aria-hidden="true" />{/if}
          <span class="truncate" title={group.title}>{group.label}</span>
        </div>
        <ul>
          {#each group.records as record (record.key)}
            {@const status = maviStore.status(record)}
            {@const tone = statusTone(status)}
            {@const backendNote = backendLabel(record.backend, record.target, status === "not_running")}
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
                  <span class="mavi-dot mt-1.5" class:animate-pulse={tone === "accent"} data-tone={tone} aria-hidden="true"></span>
                  <span class="min-w-0 flex-1">
                    <span class="block truncate text-xs text-textPrimary">{record.title}</span>
                    <span class="block text-micro truncate" class:text-warn={tone === "warn"} class:text-danger={tone === "danger"} class:text-textMuted={tone !== "warn" && tone !== "danger"}>
                      {STATUS_LABEL[status]}{backendNote ? ` · ${backendNote}` : ""}{record.lastActivityAt ? ` · ${age(record.lastActivityAt)}` : ""}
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
                    aria-label={record.archived ? `Restore ${record.title}` : `Archive ${record.title}`}
                    title={record.archived ? "Restore to Active" : "Archive thread"}
                    onclick={() => void maviStore.setArchived(record.key, !record.archived)}
                  >
                    {#if record.archived}
                      <ArchiveRestore size={11} aria-hidden="true" />
                    {:else}
                      <Archive size={11} aria-hidden="true" />
                    {/if}
                  </button>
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
      {#if !isSearching && hasMore}
        <div class="px-3 py-2 flex justify-center">
          <button
            type="button"
            class="gp-btn w-full justify-center"
            data-variant="ghost"
            data-size="sm"
            disabled={loadingMore}
            onclick={() => void handleLoadMore()}
          >
            {loadingMore ? "Loading…" : "Load more threads"}
          </button>
        </div>
      {/if}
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
    padding: 8px 10px 6px;
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-rail-search :global(.mavi-search-icon) {
    position: absolute;
    left: 9px;
  }
  .mavi-search-clear {
    position: absolute;
    right: 2px;
  }
  .mavi-rail-tabs {
    padding: 2px;
    border-radius: var(--gp-r-md);
    background: rgb(var(--c-surface) / 0.65);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-rail-tab {
    padding: 4px 8px;
    border-radius: calc(var(--gp-r-md) - 2px);
    color: rgb(var(--c-text-muted));
    transition: background-color var(--gp-dur-instant) var(--gp-ease-effect), color var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-rail-tab:hover {
    color: rgb(var(--c-text));
  }
  .mavi-rail-tab-active {
    background: rgb(var(--c-surface-hover) / 0.9);
    color: rgb(var(--c-text));
    box-shadow: inset 0 0 0 1px var(--gp-edge-soft);
  }
  .mavi-search-snippet {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    line-height: 1.35;
  }
  .mavi-search-mark {
    background: rgb(var(--c-accent) / 0.24);
    color: rgb(var(--c-text));
    border-radius: 2px;
    padding: 0 2px;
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
