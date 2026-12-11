<script lang="ts">
  import { untrack } from "svelte";
  import { fade, fly } from "svelte/transition";
  import {
    AlertCircle,
    ChevronDown,
    ChevronRight,
    GitBranch,
    GitCommit,
    History,
    ListFilter,
    LoaderCircle,
    RefreshCw,
    ShieldCheck,
    X,
  } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { displayName } from "../repos/paths";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { backdropFade, backdropFadeOut } from "../ui/transitions";
  import { DURATION_MS, EXIT_MS } from "../motion/tokens";
  import { portal } from "../dom/portal";
  import Checkbox from "./Checkbox.svelte";
  import {
    explainError,
    getTaskHistory,
    listBoardEvents,
    STATUS_LABELS,
    type BoardEvent,
    type TaskRevision,
  } from "../workbench/client";
  import type { GreenRefEntry, LandIdentityRecord } from "../provenance/types";
  import {
    classifyLandingRecord,
    closeProvenanceInspector,
    describeGreenRefDistance,
    diffTaskRevisions,
    formatRelativeTime,
    listGreenRefs,
    listLandIdentities,
    provenanceInspectorStore,
    shortOid,
    type BadgeTone,
    type ProvenanceTab,
  } from "../provenance/inspector";

  const PAGE_SIZE = 25;

  const TABS: readonly { id: ProvenanceTab; label: string }[] = [
    { id: "revisions", label: "Task revisions" },
    { id: "events", label: "Board events" },
    { id: "landings", label: "Landings" },
    { id: "green-refs", label: "Green refs" },
  ];

  let inspector = $derived($provenanceInspectorStore);
  let repoPath = $derived($currentRepoPath);
  let repoLabel = $derived(repoPath ? displayName(repoPath) : "No repository open");

  // Task revisions tab state
  let taskInput = $state("");
  let revisions = $state<TaskRevision[]>([]);
  let revisionsLoading = $state(false);
  let revisionsError = $state("");
  let revisionsHasMore = $state(false);
  let revisionsCursor = $state<number | null>(null);
  let expandedRevisions = $state<Record<number, boolean>>({});

  // Board events tab state
  let eventQuery = $state("");
  let events = $state<BoardEvent[]>([]);
  let eventsLoading = $state(false);
  let eventsError = $state("");
  let eventsHasMore = $state(false);
  let eventsCursor = $state<number | null>(null);
  let expandedEvents = $state<Record<number, boolean>>({});

  // Landings tab state
  let landings = $state<LandIdentityRecord[]>([]);
  let landingsLoading = $state(false);
  let landingsError = $state("");
  let showReverted = $state(true);

  // Green refs tab state
  let greenRefs = $state<GreenRefEntry[]>([]);
  let greenRefsLoading = $state(false);
  let greenRefsError = $state("");

  // Request generation guards so stale responses never overwrite newer loads.
  let revisionEpoch = 0;
  let eventEpoch = 0;
  let landingEpoch = 0;
  let greenRefEpoch = 0;

  // Keep local task input in sync with externally selected taskId (e.g. TaskContextMenu).
  $effect(() => {
    const incoming = inspector.taskId ?? "";
    untrack(() => {
      if (incoming !== taskInput) {
        taskInput = incoming;
      }
    });
  });

  // Available branch options derived from the repository store plus loaded records.
  let branchOptions = $derived.by(() => {
    const set = new Set<string>();
    for (const b of $repoStore.branches) {
      if (!b.is_remote && b.name) set.add(b.name);
    }
    if (inspector.branch) set.add(stripHeadsPrefix(inspector.branch));
    for (const row of landings) {
      set.add(stripHeadsPrefix(row.target_ref));
    }
    for (const entry of greenRefs) {
      if (entry.branch) set.add(entry.branch);
    }
    return [...set].sort((a, b) => a.localeCompare(b));
  });

  let visibleLandings = $derived(
    showReverted ? landings : landings.filter((row) => row.reverted_by === null),
  );

  let visibleEvents = $derived.by(() => {
    const q = eventQuery.trim().toLowerCase();
    if (!q) return events;
    return events.filter(
      (ev) =>
        ev.kind.toLowerCase().includes(q) ||
        ev.entity_id.toLowerCase().includes(q) ||
        String(ev.sequence).includes(q),
    );
  });

  let canLoadMore = $derived(
    (inspector.tab === "revisions" && revisionsHasMore && !revisionsLoading) ||
      (inspector.tab === "events" && eventsHasMore && !eventsLoading),
  );

  function stripHeadsPrefix(ref: string): string {
    return ref.replace(/^refs\/heads\//, "").replace(/^refs\/gitpulse\/green\//, "");
  }

  function chipClasses(tone: BadgeTone, mono = false): string {
    const font = mono ? "font-mono" : "";
    if (tone === "ok") return `bg-ok/15 border-ok/35 text-ok ${font}`;
    if (tone === "danger") return `bg-danger/15 border-danger/35 text-danger ${font}`;
    if (tone === "warn") return `bg-warn/15 border-warn/35 text-warn ${font}`;
    return `bg-surfaceHover border-border text-textMuted ${font}`;
  }

  async function loadTaskRevisions(reset = true) {
    const targetId = (inspector.taskId ?? "").trim();
    if (!targetId) {
      revisions = [];
      revisionsError = "";
      revisionsHasMore = false;
      revisionsCursor = null;
      return;
    }
    const epoch = ++revisionEpoch;
    revisionsLoading = true;
    revisionsError = "";
    try {
      const beforeRevision = !reset && revisionsCursor !== null ? revisionsCursor : undefined;
      const page = await getTaskHistory(targetId, {
        limit: PAGE_SIZE,
        newestFirst: true,
        beforeRevision,
      });
      if (epoch !== revisionEpoch) return;
      revisions = reset ? page.items : [...revisions, ...page.items];
      revisionsHasMore = page.has_more;
      revisionsCursor = page.has_more ? page.next_cursor : null;
      if (reset) expandedRevisions = {};
    } catch (err) {
      if (epoch !== revisionEpoch) return;
      revisionsError = explainError(err);
    } finally {
      if (epoch === revisionEpoch) revisionsLoading = false;
    }
  }

  async function loadEvents(reset = true) {
    const epoch = ++eventEpoch;
    eventsLoading = true;
    eventsError = "";
    try {
      const after = !reset && eventsCursor !== null ? eventsCursor : undefined;
      const page = await listBoardEvents({ limit: PAGE_SIZE, after });
      if (epoch !== eventEpoch) return;
      events = reset ? page.items : [...events, ...page.items];
      eventsHasMore = page.has_more;
      eventsCursor = page.has_more ? page.next_cursor : null;
      if (reset) expandedEvents = {};
    } catch (err) {
      if (epoch !== eventEpoch) return;
      eventsError = explainError(err);
    } finally {
      if (epoch === eventEpoch) eventsLoading = false;
    }
  }

  async function loadLandings() {
    if (!repoPath) {
      landings = [];
      landingsError = "";
      return;
    }
    const epoch = ++landingEpoch;
    landingsLoading = true;
    landingsError = "";
    try {
      const rows = await listLandIdentities(repoPath, {
        targetRef: inspector.branch ? stripHeadsPrefix(inspector.branch) : null,
        includeAborted: false,
        limit: 50,
      });
      if (epoch !== landingEpoch) return;
      landings = rows;
    } catch (err) {
      if (epoch !== landingEpoch) return;
      landingsError = explainError(err);
    } finally {
      if (epoch === landingEpoch) landingsLoading = false;
    }
  }

  async function loadGreenRefs() {
    if (!repoPath) {
      greenRefs = [];
      greenRefsError = "";
      return;
    }
    const epoch = ++greenRefEpoch;
    greenRefsLoading = true;
    greenRefsError = "";
    try {
      const rows = await listGreenRefs(repoPath, {
        branch: inspector.branch ? stripHeadsPrefix(inspector.branch) : null,
      });
      if (epoch !== greenRefEpoch) return;
      greenRefs = rows;
    } catch (err) {
      if (epoch !== greenRefEpoch) return;
      greenRefsError = explainError(err);
    } finally {
      if (epoch === greenRefEpoch) greenRefsLoading = false;
    }
  }

  // Trigger data load when the drawer is open and the active tab, repo, or scope changes.
  $effect(() => {
    if (!inspector.open) return;
    const tab = inspector.tab;
    const path = repoPath;
    const taskId = inspector.taskId;
    const branch = inspector.branch;
    void path;
    void taskId;
    void branch;
    untrack(() => {
      if (tab === "revisions") void loadTaskRevisions(true);
      else if (tab === "events") void loadEvents(true);
      else if (tab === "landings") void loadLandings();
      else if (tab === "green-refs") void loadGreenRefs();
    });
  });

  function selectTab(tab: ProvenanceTab) {
    provenanceInspectorStore.setTab(tab);
  }

  function applyTaskFilter(event: Event) {
    event.preventDefault();
    const cleaned = taskInput.trim();
    provenanceInspectorStore.setTaskFilter(cleaned || null, null);
  }

  function clearTaskFilter() {
    taskInput = "";
    provenanceInspectorStore.setTaskFilter(null, null);
  }

  function onBranchSelect(event: Event) {
    const value = (event.currentTarget as HTMLSelectElement).value;
    provenanceInspectorStore.setBranchFilter(value === "all" ? null : value);
  }

  function refreshActiveTab() {
    if (inspector.tab === "revisions") void loadTaskRevisions(true);
    else if (inspector.tab === "events") void loadEvents(true);
    else if (inspector.tab === "landings") void loadLandings();
    else void loadGreenRefs();
  }

  function loadMoreActiveTab() {
    if (inspector.tab === "revisions" && revisionsHasMore) void loadTaskRevisions(false);
    else if (inspector.tab === "events" && eventsHasMore) void loadEvents(false);
  }

  function toggleRevision(revision: number) {
    expandedRevisions = { ...expandedRevisions, [revision]: !expandedRevisions[revision] };
  }

  function toggleEvent(sequence: number) {
    expandedEvents = { ...expandedEvents, [sequence]: !expandedEvents[sequence] };
  }

  function onKeydown(event: KeyboardEvent) {
    if (!inspector.open) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeProvenanceInspector();
    }
  }
</script>

<svelte:window onkeydown={onKeydown} />

{#if inspector.open}
  <div
    use:portal={"body"}
    class="fixed inset-0 flex justify-end"
    style="z-index: {LAYERS.MODAL};"
    data-provenance-inspector
  >
    <!-- Dimming scrim -->
    <button
      type="button"
      aria-label="Close provenance inspector"
      tabindex="-1"
      class="fixed inset-0 bg-background/60 cursor-default"
      in:fade={backdropFade}
      out:fade={backdropFadeOut}
      onclick={() => closeProvenanceInspector()}
    ></button>

    <!-- Right-side slide-over drawer -->
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-label="Provenance inspector"
      class="provenance-drawer relative h-full w-[440px] max-w-[calc(100vw-2rem)] bg-surface text-textPrimary flex flex-col shrink-0 shadow-2xl"
      in:fly={{ x: 24, duration: DURATION_MS.fast }}
      out:fly={{ x: 24, duration: EXIT_MS.fast }}
    >
      <!-- Header -->
      <header class="drawer-section px-4 py-3 flex items-start justify-between gap-2 shrink-0">
        <div class="min-w-0">
          <h2 class="text-base font-semibold text-textPrimary leading-tight">Provenance inspector</h2>
          <p class="text-xs text-textMuted mt-0.5 truncate" title={repoPath ?? undefined}>
            Repository: {repoLabel}
          </p>
        </div>
        <div class="flex items-center gap-1 shrink-0">
          <button
            type="button"
            class="w-7 h-7 rounded-md flex items-center justify-center text-textMuted hover:bg-surfaceHover hover:text-textPrimary transition-[color,background-color] duration-(--gp-dur-fast) ease-(--gp-ease-effect)"
            aria-label="Refresh current tab"
            title="Refresh"
            onclick={refreshActiveTab}
          >
            <RefreshCw size={14} />
          </button>
          <button
            type="button"
            class="w-7 h-7 rounded-md flex items-center justify-center text-textMuted hover:bg-surfaceHover hover:text-textPrimary transition-[color,background-color] duration-(--gp-dur-fast) ease-(--gp-ease-effect)"
            aria-label="Close inspector"
            title="Close (Esc)"
            onclick={() => closeProvenanceInspector()}
          >
            <X size={15} />
          </button>
        </div>
      </header>

      <!-- 4-Segment Tab Bar -->
      <div class="drawer-section px-4 py-2 shrink-0">
        <div
          class="tab-track grid grid-cols-4 gap-0.5 p-0.5 bg-background"
          role="tablist"
          aria-label="Provenance stores"
        >
          {#each TABS as tab (tab.id)}
            {@const active = inspector.tab === tab.id}
            <button
              type="button"
              role="tab"
              aria-selected={active}
              data-provenance-tab={tab.id}
              class="px-2 py-1.5 text-meta font-medium truncate transition-[color,background-color] duration-(--gp-dur-fast) ease-(--gp-ease-effect) {active
                ? 'tab-active bg-surfaceHover text-accent'
                : 'text-textMuted hover:text-textPrimary'}"
              onclick={() => selectTab(tab.id)}
            >
              {tab.label}
            </button>
          {/each}
        </div>
      </div>

      <!-- Tab-Specific Filter Row -->
      {#if inspector.tab === "revisions"}
        <form
          class="drawer-filter px-4 py-2.5 flex items-center gap-2 bg-background/40 shrink-0"
          onsubmit={applyTaskFilter}
        >
          <input
            type="text"
            bind:value={taskInput}
            placeholder="Enter task ID (e.g. task-123)"
            aria-label="Task ID filter"
            class="gp-field flex-1 min-w-0 text-xs font-mono"
          />
          <button type="submit" class="gp-btn shrink-0" data-size="sm">Inspect</button>
          {#if inspector.taskId}
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              onclick={clearTaskFilter}
            >
              Clear
            </button>
          {/if}
        </form>
      {:else if inspector.tab === "events"}
        <div class="drawer-filter px-4 py-2.5 flex items-center gap-2 bg-background/40 shrink-0">
          <ListFilter size={13} class="text-textMuted shrink-0" aria-hidden="true" />
          <input
            type="text"
            bind:value={eventQuery}
            placeholder="Filter by event kind or entity ID…"
            aria-label="Filter board events"
            class="gp-field flex-1 min-w-0 text-xs"
          />
        </div>
      {:else if inspector.tab === "landings"}
        <div class="drawer-filter px-4 py-2.5 flex items-center justify-between gap-3 bg-background/40 shrink-0">
          <div class="relative min-w-0">
            <select
              aria-label="Branch filter"
              class="gp-select text-xs pr-7 max-w-[230px] truncate"
              value={inspector.branch ? stripHeadsPrefix(inspector.branch) : "all"}
              onchange={onBranchSelect}
            >
              <option value="all">All branches</option>
              {#each branchOptions as branch (branch)}
                <option value={branch}>refs/heads/{branch}</option>
              {/each}
            </select>
          </div>
          <div class="shrink-0">
            <Checkbox
              label="Show reverted"
              checked={showReverted}
              onchange={(next) => { showReverted = next; }}
            />
          </div>
        </div>
      {:else}
        <div class="drawer-filter px-4 py-2.5 flex items-center justify-between gap-3 bg-background/40 shrink-0">
          <div class="relative min-w-0">
            <select
              aria-label="Branch filter"
              class="gp-select text-xs pr-7 max-w-[250px] truncate"
              value={inspector.branch ? stripHeadsPrefix(inspector.branch) : "all"}
              onchange={onBranchSelect}
            >
              <option value="all">All branches</option>
              {#each branchOptions as branch (branch)}
                <option value={branch}>refs/gitpulse/green/{branch}</option>
              {/each}
            </select>
          </div>
          <span class="text-meta text-textMuted shrink-0">
            {greenRefs.length} {greenRefs.length === 1 ? "watermark" : "watermarks"}
          </span>
        </div>
      {/if}

      <!-- Scrollable Body -->
      <div class="flex-1 min-h-0 overflow-y-auto" role="tabpanel">
        <!-- TAB 1: Task revisions -->
        {#if inspector.tab === "revisions"}
          {#if !inspector.taskId}
            <div class="px-6 py-10 text-center flex flex-col items-center gap-2">
              <History size={20} class="text-textMuted" aria-hidden="true" />
              <p class="text-sm font-medium text-textPrimary">Select a task to inspect revisions</p>
              <p class="text-xs text-textMuted max-w-[280px]">
                Right-click any card on the Tasks board and choose View provenance, or enter a task ID above.
              </p>
            </div>
          {:else if revisionsError}
            <div class="p-4 m-4 rounded-md bg-danger/15 border border-danger/35 text-xs text-danger flex flex-col gap-2">
              <div class="flex items-center gap-1.5 font-medium">
                <AlertCircle size={14} aria-hidden="true" />
                <span>Couldn't load task revisions</span>
              </div>
              <p class="text-textPrimary">{revisionsError}</p>
              <div>
                <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadTaskRevisions(true)}>
                  Try again
                </button>
              </div>
            </div>
          {:else if revisionsLoading && revisions.length === 0}
            <div class="px-4 py-10 flex items-center justify-center gap-2 text-xs text-textMuted">
              <LoaderCircle size={14} class="animate-spin" aria-hidden="true" />
              <span>Loading task revisions…</span>
            </div>
          {:else if revisions.length === 0}
            <div class="px-6 py-10 text-center flex flex-col items-center gap-2">
              <History size={20} class="text-textMuted" aria-hidden="true" />
              <p class="text-sm font-medium text-textPrimary">No revisions recorded</p>
              <p class="text-xs text-textMuted font-mono">{inspector.taskId}</p>
            </div>
          {:else}
            {#if inspector.taskTitle}
              <div class="drawer-row px-4 py-2 bg-background/30 text-xs text-textMuted truncate">
                Task: <span class="text-textPrimary font-medium">{inspector.taskTitle}</span>
              </div>
            {/if}
            {#each revisions as rev, index (rev.revision)}
              {@const previous = revisions[index + 1] ?? null}
              {@const diffs = diffTaskRevisions(rev, previous)}
              {@const expanded = Boolean(expandedRevisions[rev.revision])}
              <div class="drawer-row px-4 py-3 hover:bg-surfaceHover/40 transition-[background-color] duration-(--gp-dur-instant) ease-(--gp-ease-effect)">
                <button
                  type="button"
                  class="w-full text-left flex items-center justify-between gap-2"
                  aria-expanded={expanded}
                  onclick={() => toggleRevision(rev.revision)}
                >
                  <div class="flex items-center gap-2 min-w-0">
                    {#if expanded}
                      <ChevronDown size={13} class="text-textMuted shrink-0" aria-hidden="true" />
                    {:else}
                      <ChevronRight size={13} class="text-textMuted shrink-0" aria-hidden="true" />
                    {/if}
                    <span class="font-mono text-xs text-accent shrink-0">r{rev.revision}</span>
                    <span class="text-xs text-textPrimary truncate">{rev.title}</span>
                  </div>
                  <span class="text-meta text-textMuted shrink-0">
                    {formatRelativeTime(rev.updated_at)}
                  </span>
                </button>
                <div class="mt-1.5 pl-5 flex items-center gap-1.5 flex-wrap">
                  <span class="inline-flex items-center px-2 py-0.5 rounded-md border text-meta font-medium {chipClasses('neutral')}">
                    {STATUS_LABELS[rev.status]}
                  </span>
                  {#if rev.deleted}
                    <span class="inline-flex items-center px-2 py-0.5 rounded-md border text-meta font-medium {chipClasses('danger')}">
                      Deleted
                    </span>
                  {:else if rev.archived}
                    <span class="inline-flex items-center px-2 py-0.5 rounded-md border text-meta font-medium {chipClasses('warn')}">
                      Archived
                    </span>
                  {/if}
                  <span class="text-meta text-textMuted">
                    {diffs.length} {diffs.length === 1 ? "field change" : "field changes"}
                  </span>
                </div>
                {#if expanded}
                  <div class="mt-2.5 ml-5 p-2.5 rounded-md bg-background/70 flex flex-col gap-1.5 text-meta">
                    {#if diffs.length === 0}
                      <span class="text-textMuted">No tracked field changes compared to the previous loaded revision.</span>
                    {:else}
                      {#each diffs as diff (diff.field)}
                        <div class="flex flex-col gap-0.5">
                          <span class="font-medium text-textPrimary">{diff.field}</span>
                          <div class="font-mono text-textMuted break-all">
                            <span class="text-danger">− {diff.before}</span>
                          </div>
                          <div class="font-mono text-textPrimary break-all">
                            <span class="text-ok">+ {diff.after}</span>
                          </div>
                        </div>
                      {/each}
                    {/if}
                  </div>
                {/if}
              </div>
            {/each}
          {/if}

        <!-- TAB 2: Board events -->
        {:else if inspector.tab === "events"}
          {#if eventsError}
            <div class="p-4 m-4 rounded-md bg-danger/15 border border-danger/35 text-xs text-danger flex flex-col gap-2">
              <div class="flex items-center gap-1.5 font-medium">
                <AlertCircle size={14} aria-hidden="true" />
                <span>Couldn't load board events</span>
              </div>
              <p class="text-textPrimary">{eventsError}</p>
              <div>
                <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadEvents(true)}>
                  Try again
                </button>
              </div>
            </div>
          {:else if eventsLoading && events.length === 0}
            <div class="px-4 py-10 flex items-center justify-center gap-2 text-xs text-textMuted">
              <LoaderCircle size={14} class="animate-spin" aria-hidden="true" />
              <span>Loading board events…</span>
            </div>
          {:else if visibleEvents.length === 0}
            <div class="px-6 py-10 text-center flex flex-col items-center gap-2">
              <History size={20} class="text-textMuted" aria-hidden="true" />
              <p class="text-sm font-medium text-textPrimary">
                {events.length === 0 ? "No board events yet" : "No matching events"}
              </p>
              <p class="text-xs text-textMuted">
                {events.length === 0
                  ? "Task, workspace, and run mutations appear here as they are recorded."
                  : "Adjust or clear the filter above to see all loaded events."}
              </p>
            </div>
          {:else}
            {#each visibleEvents as ev (ev.sequence)}
              {@const expanded = Boolean(expandedEvents[ev.sequence])}
              <div class="drawer-row px-4 py-3 hover:bg-surfaceHover/40 transition-[background-color] duration-(--gp-dur-instant) ease-(--gp-ease-effect)">
                <button
                  type="button"
                  class="w-full text-left flex items-center justify-between gap-2"
                  aria-expanded={expanded}
                  onclick={() => toggleEvent(ev.sequence)}
                >
                  <div class="flex items-center gap-2 min-w-0">
                    {#if expanded}
                      <ChevronDown size={13} class="text-textMuted shrink-0" aria-hidden="true" />
                    {:else}
                      <ChevronRight size={13} class="text-textMuted shrink-0" aria-hidden="true" />
                    {/if}
                    <span class="font-mono text-meta text-textMuted shrink-0">#{ev.sequence}</span>
                    <span class="font-mono text-xs text-textPrimary truncate">{ev.kind}</span>
                  </div>
                  <span class="text-meta text-textMuted shrink-0">{formatRelativeTime(ev.at)}</span>
                </button>
                <div class="mt-1 pl-5 flex items-center gap-2 text-meta text-textMuted font-mono truncate">
                  <span class="truncate">{ev.entity_id}</span>
                  <span aria-hidden="true">·</span>
                  <span>r{ev.revision}</span>
                </div>
                {#if expanded}
                  <pre class="mt-2 ml-5 p-2 rounded-md bg-background/70 text-micro font-mono text-textMuted overflow-x-auto max-h-48">{JSON.stringify(ev.payload, null, 2)}</pre>
                {/if}
              </div>
            {/each}
          {/if}

        <!-- TAB 3: Landings -->
        {:else if inspector.tab === "landings"}
          {#if !repoPath}
            <div class="px-6 py-10 text-center flex flex-col items-center gap-2">
              <GitCommit size={20} class="text-textMuted" aria-hidden="true" />
              <p class="text-sm font-medium text-textPrimary">No repository open</p>
              <p class="text-xs text-textMuted">Open a Git repository to inspect landing records.</p>
            </div>
          {:else if landingsError}
            <div class="p-4 m-4 rounded-md bg-danger/15 border border-danger/35 text-xs text-danger flex flex-col gap-2">
              <div class="flex items-center gap-1.5 font-medium">
                <AlertCircle size={14} aria-hidden="true" />
                <span>Couldn't load landing records</span>
              </div>
              <p class="text-textPrimary">{landingsError}</p>
              <div>
                <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadLandings()}>
                  Try again
                </button>
              </div>
            </div>
          {:else if landingsLoading && landings.length === 0}
            <div class="px-4 py-10 flex items-center justify-center gap-2 text-xs text-textMuted">
              <LoaderCircle size={14} class="animate-spin" aria-hidden="true" />
              <span>Loading landing records…</span>
            </div>
          {:else if visibleLandings.length === 0}
            <div class="px-6 py-10 text-center flex flex-col items-center gap-2">
              <GitCommit size={20} class="text-textMuted" aria-hidden="true" />
              <p class="text-sm font-medium text-textPrimary">No landing records found</p>
              <p class="text-xs text-textMuted">
                {inspector.branch
                  ? `No landings recorded for refs/heads/${stripHeadsPrefix(inspector.branch)}.`
                  : "Verified landings recorded in .devcouncil/ledger.sqlite will appear here."}
              </p>
            </div>
          {:else}
            {#each visibleLandings as row (row.id)}
              {@const badge = classifyLandingRecord(row)}
              <div
                class="drawer-row px-4 py-3 hover:bg-surfaceHover/40 transition-[background-color] duration-(--gp-dur-instant) ease-(--gp-ease-effect)"
                data-landing-row
              >
                <div class="flex items-center justify-between gap-2 mb-1.5">
                  <span class="font-mono text-xs text-textPrimary truncate" title="{row.target_ref} · {row.source_oid} → {row.landed_oid}">
                    {row.target_ref} · {shortOid(row.source_oid)} → {shortOid(row.landed_oid)}
                  </span>
                  <span class="text-meta text-textMuted shrink-0">
                    {formatRelativeTime(row.recorded_at)}
                  </span>
                </div>
                <div class="flex items-center gap-2">
                  <span
                    class="inline-flex items-center px-2 py-0.5 rounded-md border text-meta font-medium {chipClasses(badge.tone, badge.mono)}"
                  >
                    {badge.label}
                  </span>
                </div>
              </div>
            {/each}
          {/if}

        <!-- TAB 4: Green refs -->
        {:else}
          {#if !repoPath}
            <div class="px-6 py-10 text-center flex flex-col items-center gap-2">
              <ShieldCheck size={20} class="text-textMuted" aria-hidden="true" />
              <p class="text-sm font-medium text-textPrimary">No repository open</p>
              <p class="text-xs text-textMuted">Open a Git repository to inspect green watermarks.</p>
            </div>
          {:else if greenRefsError}
            <div class="p-4 m-4 rounded-md bg-danger/15 border border-danger/35 text-xs text-danger flex flex-col gap-2">
              <div class="flex items-center gap-1.5 font-medium">
                <AlertCircle size={14} aria-hidden="true" />
                <span>Couldn't load green refs</span>
              </div>
              <p class="text-textPrimary">{greenRefsError}</p>
              <div>
                <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadGreenRefs()}>
                  Try again
                </button>
              </div>
            </div>
          {:else if greenRefsLoading && greenRefs.length === 0}
            <div class="px-4 py-10 flex items-center justify-center gap-2 text-xs text-textMuted">
              <LoaderCircle size={14} class="animate-spin" aria-hidden="true" />
              <span>Loading green refs…</span>
            </div>
          {:else if greenRefs.length === 0}
            <div class="px-6 py-10 text-center flex flex-col items-center gap-2">
              <ShieldCheck size={20} class="text-textMuted" aria-hidden="true" />
              <p class="text-sm font-medium text-textPrimary">No green refs recorded</p>
              <p class="text-xs text-textMuted">
                {inspector.branch
                  ? `No refs/gitpulse/green/${stripHeadsPrefix(inspector.branch)} watermark exists yet.`
                  : "Verified landings advance refs/gitpulse/green/<branch> watermarks automatically."}
              </p>
            </div>
          {:else}
            {#each greenRefs as entry (entry.green_ref)}
              {@const distance = describeGreenRefDistance(entry)}
              <div
                class="drawer-row px-4 py-3 hover:bg-surfaceHover/40 transition-[background-color] duration-(--gp-dur-instant) ease-(--gp-ease-effect)"
                data-green-ref-row
              >
                <div class="flex items-center justify-between gap-2 mb-1.5">
                  <div class="flex items-center gap-1.5 min-w-0">
                    <GitBranch size={13} class="text-ok shrink-0" aria-hidden="true" />
                    <span class="font-mono text-xs text-textPrimary truncate" title={entry.green_ref}>
                      {entry.green_ref}
                    </span>
                  </div>
                  <span class="text-meta text-textMuted shrink-0">
                    {formatRelativeTime(entry.green_committed_at)}
                  </span>
                </div>
                <div class="flex items-center justify-between gap-2 flex-wrap">
                  <span class="inline-flex items-center px-2 py-0.5 rounded-md border text-meta font-medium {chipClasses(distance.tone)}">
                    {distance.label}
                  </span>
                  <span class="font-mono text-meta text-textMuted">
                    green {shortOid(entry.green_oid)}{#if entry.branch_tip_oid} · tip {shortOid(entry.branch_tip_oid)}{/if}
                  </span>
                </div>
              </div>
            {/each}
          {/if}
        {/if}
      </div>

      <!-- Quiet Footer -->
      <footer class="drawer-footer px-4 py-2.5 bg-background/60 flex items-center justify-between gap-2 shrink-0">
        <span class="text-meta text-textMuted truncate">
          Read-only audit view · Open from Command Palette
        </span>
        {#if canLoadMore}
          <button
            type="button"
            class="px-2.5 py-1 rounded-md text-xs font-medium text-accent hover:bg-surfaceHover shrink-0 transition-[color,background-color] duration-(--gp-dur-fast) ease-(--gp-ease-effect)"
            onclick={loadMoreActiveTab}
          >
            Load more
          </button>
        {/if}
      </footer>
    </div>
  </div>
{/if}

<style>
  .provenance-drawer {
    border-left: 1px solid var(--gp-edge);
  }
  .drawer-section {
    border-bottom: 1px solid var(--gp-edge);
  }
  .drawer-filter {
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .drawer-row {
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .drawer-footer {
    border-top: 1px solid var(--gp-edge);
  }
  .tab-track {
    border: 1px solid var(--gp-edge-soft);
    border-radius: var(--gp-r-sm);
  }
  .tab-active {
    border: 1px solid var(--gp-edge-soft);
    border-radius: var(--gp-r-xs);
  }
</style>
