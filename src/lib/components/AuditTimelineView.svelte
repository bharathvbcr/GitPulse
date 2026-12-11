<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    CheckCircle2,
    ExternalLink,
    FileDiff,
    FilePenLine,
    GitMerge,
    Kanban,
    Search,
    ShieldCheck,
    Undo2,
    X,
  } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { requestTaskOpen } from "../workbench/taskOpen";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { reportPanelError } from "../diagnostics/report";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import { AUDIT_PAGE_SIZE, fetchAuditTimeline } from "../audit/client";
  import {
    AUDIT_ROW_HEIGHT,
    AUDIT_SOURCES,
    formatAuditClock,
    formatAuditTimestamp,
    formatStatusBadge,
    formatWatermarkDistance,
    inspectorHeading,
    mergeAuditEntries,
    shortOid,
    virtualWindow,
  } from "../audit/timeline";
  import type {
    AuditEntry,
    AuditSourceKind,
    AuditSourceNotice,
    AuditTimelinePage,
    BranchWatermark,
  } from "../audit/types";

  let {
    /** Optional pre-seeded page for tests or fixture previews. */
    initialPage = null,
  }: {
    initialPage?: AuditTimelinePage | null;
  } = $props();

  let entries = $state<AuditEntry[]>(untrack(() => initialPage?.entries ?? []));
  let watermarks = $state<BranchWatermark[]>(untrack(() => initialPage?.watermarks ?? []));
  let notices = $state<AuditSourceNotice[]>(untrack(() => initialPage?.notices ?? []));
  let hasMore = $state<boolean>(untrack(() => initialPage?.has_more ?? false));
  let nextCursor = $state<string | null>(untrack(() => initialPage?.next_cursor ?? null));

  let loading = $state(false);
  let loadingMore = $state(false);
  let errorMsg = $state<string | null>(null);
  let inflight: AsyncGuard | null = null;

  let searchQuery = $state("");
  let branchFilter = $state<string | null>(null);
  let revertedOnly = $state(false);
  let activeSources = $state<AuditSourceKind[]>([
    "task_edit",
    "board_event",
    "landing",
    "green_ref",
  ]);
  let selectedId = $state<string | null>(untrack(() => initialPage?.entries[0]?.id ?? null));

  // Virtualization state for the chronological list
  let scrollTop = $state(0);
  let viewportHeight = $state(480);

  let selectedEntry = $derived.by(() => {
    if (entries.length === 0) return null;
    return entries.find((entry) => entry.id === selectedId) ?? entries[0];
  });

  let windowSlice = $derived(virtualWindow(entries.length, scrollTop, viewportHeight));
  let visibleEntries = $derived(entries.slice(windowSlice.start, windowSlice.end));

  function toggleSource(sourceId: AuditSourceKind) {
    if (activeSources.includes(sourceId)) {
      if (activeSources.length === 1) return;
      activeSources = activeSources.filter((s) => s !== sourceId);
    } else {
      activeSources = [...activeSources, sourceId];
    }
  }

  function toggleBranchWatermark(branch: string) {
    branchFilter = branchFilter === branch ? null : branch;
  }

  async function loadPage(append: boolean) {
    const repo = $currentRepoPath;
    if (!repo) return;

    if (!append) {
      inflight?.cancel();
      loading = true;
    } else {
      if (!hasMore || !nextCursor || loadingMore) return;
      loadingMore = true;
    }

    const guard = createAsyncGuard();
    if (!append) inflight = guard;
    errorMsg = null;

    try {
      const page = await fetchAuditTimeline({
        repoPath: repo,
        sources: activeSources,
        branch: branchFilter,
        query: searchQuery.trim() || null,
        revertedOnly,
        cursor: append ? nextCursor : null,
        limit: AUDIT_PAGE_SIZE,
      });
      if (!append && !guard.isLive()) return;

      watermarks = page.watermarks;
      notices = page.notices;
      hasMore = page.has_more;
      nextCursor = page.next_cursor;

      if (append) {
        entries = mergeAuditEntries(entries, page.entries);
      } else {
        entries = page.entries;
        if (!selectedId || !page.entries.some((e) => e.id === selectedId)) {
          selectedId = page.entries[0]?.id ?? null;
        }
      }
    } catch (err) {
      if (!append && !guard.isLive()) return;
      const failure = describeFailure({ verb: "load", object: "the audit timeline" }, err);
      errorMsg = failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
      reportPanelError("audit-timeline", err);
    } finally {
      if (!append) {
        if (guard.isLive()) loading = false;
      } else {
        loadingMore = false;
      }
    }
  }

  $effect(() => {
    const repo = $currentRepoPath;
    const sourcesKey = activeSources.join(",");
    const branchKey = branchFilter ?? "";
    const queryKey = searchQuery.trim();
    const revertedKey = revertedOnly;
    void sourcesKey;
    void branchKey;
    void queryKey;
    void revertedKey;

    if (!repo || initialPage !== null) return;
    untrack(() => {
      void loadPage(false);
    });
  });

  function handleListScroll(event: Event) {
    const target = event.currentTarget;
    if (!(target instanceof HTMLElement)) return;
    scrollTop = target.scrollTop;
    viewportHeight = target.clientHeight || 480;
  }

  function openTaskInEditor(taskId: string) {
    try {
      requestTaskOpen(taskId);
    } catch (err) {
      const failure = describeFailure({ verb: "open", object: "the task" }, err);
      errorMsg = failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
    }
  }

  function inspectCommitDiff(oid: string, label?: string) {
    repoStore.selectHistoryCommit(oid, label ? { label } : {});
    repoStore.setActiveTab("history", "diff");
  }
</script>

<div class="flex-1 flex flex-col min-h-0 bg-background text-textPrimary gap-px" data-testid="audit-timeline-view">
  <!-- 1. Verified Watermarks Strip -->
  <div
    class="bg-surface/70 px-4 py-1.5 shrink-0 flex items-center gap-3 overflow-x-auto"
    data-testid="audit-watermarks-strip"
  >
    <span class="gp-label text-faint shrink-0 flex items-center gap-1.5">
      <ShieldCheck class="w-3.5 h-3.5 text-ok" />
      <span>Verified Watermarks</span>
    </span>
    <div class="h-3.5 w-px bg-edgeSoft shrink-0"></div>
    <div class="flex items-center gap-2">
      {#if watermarks.length === 0}
        <span class="text-meta font-mono text-textMuted">No verified green refs recorded</span>
      {:else}
        {#each watermarks as wm (wm.ref_name)}
          {@const selected = branchFilter === wm.branch}
          <button
            type="button"
            onclick={() => toggleBranchWatermark(wm.branch)}
            class="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-md border font-mono text-meta transition-colors cursor-pointer {selected
              ? 'bg-ok/20 border-ok/35 text-ok'
              : 'bg-background border-edge text-textMuted hover:text-textPrimary hover:bg-surfaceHover'}"
            title="Filter timeline by {wm.ref_name}"
          >
            <span class="w-1.5 h-1.5 rounded-full bg-ok shrink-0"></span>
            <span>{wm.branch} · green {shortOid(wm.verified_oid)} ({formatWatermarkDistance(wm)})</span>
          </button>
        {/each}
      {/if}
    </div>
  </div>

  <!-- 2. Partial-source availability notice (non-blocking) -->
  {#if notices.length > 0}
    <div
      class="bg-warn/10 px-4 py-1.5 shrink-0 flex flex-wrap items-center gap-2 text-meta text-warn"
      role="status"
      data-testid="audit-source-notices"
    >
      <AlertTriangle class="w-3.5 h-3.5 shrink-0" />
      {#each notices as notice (notice.source)}
        <span>{notice.message}</span>
      {/each}
    </div>
  {/if}

  <!-- 3. Filter Toolbar -->
  <div class="bg-surface/50 px-4 py-2 shrink-0 flex flex-wrap items-center justify-between gap-3">
    <div class="flex flex-wrap items-center gap-2.5 flex-1 min-w-[260px]">
      <!-- Search input -->
      <div class="relative flex-1 max-w-md min-w-[180px]">
        <Search class="w-3.5 h-3.5 text-faint absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
        <input
          type="text"
          bind:value={searchQuery}
          placeholder="Filter by task, branch, or commit…"
          aria-label="Filter audit timeline"
          class="w-full h-7 pl-8 pr-7 rounded-md bg-background border border-edge text-xs text-textPrimary placeholder:text-faint focus:outline-none focus:border-accent transition-colors"
        />
        {#if searchQuery}
          <button
            type="button"
            onclick={() => (searchQuery = "")}
            aria-label="Clear filter"
            class="absolute right-2 top-1/2 -translate-y-1/2 text-faint hover:text-textPrimary cursor-pointer"
          >
            <X class="w-3.5 h-3.5" />
          </button>
        {/if}
      </div>

      <!-- Four Source Category Chips -->
      <div class="flex items-center gap-1.5" role="group" aria-label="Audit sources">
        {#each AUDIT_SOURCES as src (src.id)}
          {@const active = activeSources.includes(src.id)}
          <button
            type="button"
            aria-pressed={active}
            onclick={() => toggleSource(src.id)}
            class="h-7 px-2.5 rounded-md border text-meta font-medium flex items-center gap-1.5 transition-colors cursor-pointer {active
              ? 'bg-accent/15 border-accent/35 text-accent hover:bg-accent/20'
              : 'bg-background border-edge text-textMuted hover:text-textPrimary hover:bg-surfaceHover'}"
          >
            <span class="w-1.5 h-1.5 rounded-full {active ? 'bg-accent' : 'bg-faint'}"></span>
            <span>{src.label}</span>
          </button>
        {/each}
      </div>

      {#if branchFilter}
        <button
          type="button"
          onclick={() => (branchFilter = null)}
          class="h-7 px-2 rounded-md bg-ok/15 border border-ok/35 text-ok text-meta font-mono flex items-center gap-1 cursor-pointer hover:bg-ok/20 transition-colors"
          title="Clear branch filter"
        >
          <span>branch: {branchFilter}</span>
          <X class="w-3 h-3" />
        </button>
      {/if}
    </div>

    <!-- Reverted only switch -->
    <div class="flex items-center gap-2 shrink-0">
      <button
        type="button"
        role="switch"
        aria-checked={revertedOnly}
        onclick={() => (revertedOnly = !revertedOnly)}
        class="h-7 px-2.5 rounded-md border text-meta font-medium flex items-center gap-2 transition-colors cursor-pointer {revertedOnly
          ? 'bg-danger/15 border-danger/35 text-danger'
          : 'bg-background border-edge text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
      >
        <span
          class="w-6 h-3.5 rounded-full border relative inline-flex items-center transition-colors {revertedOnly
            ? 'bg-danger/30 border-danger/35'
            : 'bg-surface border-edge'}"
        >
          <span
            class="w-2.5 h-2.5 rounded-full transition-transform {revertedOnly
              ? 'translate-x-3 bg-danger'
              : 'translate-x-0.5 bg-faint'}"
          ></span>
        </span>
        <span>Reverted only</span>
      </button>
    </div>
  </div>

  <!-- 4. Main 2-Column Split Pane -->
  <div class="flex-1 flex min-h-0 overflow-hidden gap-px bg-edgeSoft/40">
    <!-- Left Pane (58%): Virtualized Chronological Timeline -->
    <section class="w-[58%] h-full flex flex-col bg-background min-w-0">
      <div class="px-4 py-1.5 bg-surface/40 flex items-center justify-between shrink-0">
        <span class="gp-label text-textMuted">
          Chronological Audit Timeline
        </span>
        <span class="font-mono text-meta text-faint">
          {entries.length} {entries.length === 1 ? "event" : "events"}
        </span>
      </div>

      {#if errorMsg}
        <div class="p-4 text-xs text-danger flex items-center justify-between gap-2 bg-danger/10">
          <span>{errorMsg}</span>
          <button
            type="button"
            onclick={() => loadPage(false)}
            class="px-2.5 py-1 rounded-md border border-edge bg-surface hover:bg-surfaceHover text-textPrimary text-meta cursor-pointer"
          >
            Refresh
          </button>
        </div>
      {/if}

      {#if loading && entries.length === 0}
        <div class="p-4 space-y-2">
          <Skeleton class="h-8 w-full" />
          <Skeleton class="h-8 w-full" />
          <Skeleton class="h-8 w-full" />
          <Skeleton class="h-8 w-full" />
        </div>
      {:else if entries.length === 0}
        <div class="flex-1 flex items-center justify-center p-6">
          <EmptyState
            icon={ShieldCheck}
            title="No audit events match"
            hint="Adjust the source chips, search query, or revert toggle to inspect repository provenance."
          />
        </div>
      {:else}
        <div
          class="flex-1 overflow-y-auto"
          onscroll={handleListScroll}
          role="listbox"
          aria-label="Chronological audit timeline"
        >
          <div style="padding-top: {windowSlice.padTop}px; padding-bottom: {windowSlice.padBottom}px;" class="flex flex-col gap-px p-1.5">
            {#each visibleEntries as entry (entry.id)}
              {@const isSelected = selectedEntry?.id === entry.id}
              {@const badge = formatStatusBadge(entry)}
              <button
                type="button"
                role="option"
                aria-selected={isSelected}
                onclick={() => (selectedId = entry.id)}
                style="height: {AUDIT_ROW_HEIGHT}px;"
                class="w-full text-left px-3 rounded-md flex items-center justify-between gap-3 transition-colors cursor-pointer {isSelected
                  ? 'bg-accent/15 ring-1 ring-inset ring-accent/40 text-textPrimary'
                  : 'hover:bg-surface/70 text-textMuted'}"
              >
                <div class="flex items-center gap-3 min-w-0">
                  <span class="font-mono text-meta text-faint shrink-0 w-16">
                    {formatAuditClock(entry.timestamp_ms)}
                  </span>
                  {#if entry.is_reverted}
                    <Undo2 class="w-4 h-4 text-danger shrink-0" />
                  {:else if entry.source === "landing"}
                    <GitMerge class="w-4 h-4 text-ok shrink-0" />
                  {:else if entry.source === "green_ref"}
                    <ShieldCheck class="w-4 h-4 text-ok shrink-0" />
                  {:else if entry.source === "board_event"}
                    <Kanban class="w-4 h-4 text-accent shrink-0" />
                  {:else}
                    <FilePenLine class="w-4 h-4 text-textMuted shrink-0" />
                  {/if}
                  <span class="text-xs truncate {isSelected ? 'text-textPrimary font-medium' : 'text-textPrimary/90'}">
                    {entry.title}
                  </span>
                </div>
                <div class="flex items-center gap-2 shrink-0">
                  {#if entry.actor}
                    <span class="font-mono text-meta text-faint">@{entry.actor}</span>
                  {/if}
                  {#if badge}
                    <span
                      class="px-2 py-0.5 rounded-full text-micro font-medium border {entry.is_reverted
                        ? 'bg-danger/15 border-danger/35 text-danger'
                        : entry.source === 'landing' || entry.source === 'green_ref'
                          ? 'bg-ok/15 border-ok/35 text-ok'
                          : 'bg-surface border-edge text-textMuted'}"
                    >
                      {badge}
                    </span>
                  {/if}
                </div>
              </button>
            {/each}
          </div>

          {#if hasMore}
            <div class="p-3 flex justify-center">
              <button
                type="button"
                disabled={loadingMore}
                onclick={() => loadPage(true)}
                class="h-7 px-3 rounded-md border border-edge bg-surface hover:bg-surfaceHover text-xs text-textPrimary transition-colors cursor-pointer disabled:opacity-50"
              >
                {loadingMore ? "Loading…" : "Load more events"}
              </button>
            </div>
          {/if}
        </div>
      {/if}
    </section>

    <!-- Right Pane (42%): Synchronized Detail Inspector -->
    <aside class="w-[42%] h-full flex flex-col bg-surface/35 min-w-0" data-testid="audit-inspector">
      <div class="px-4 py-1.5 bg-surface/50 flex items-center justify-between shrink-0">
        <span class="gp-label text-textMuted">
          {inspectorHeading(selectedEntry)}
        </span>
        {#if selectedEntry}
          <span class="font-mono text-meta text-faint truncate max-w-[160px]">
            {selectedEntry.id}
          </span>
        {/if}
      </div>

      {#if !selectedEntry}
        <div class="flex-1 flex items-center justify-center p-6 text-xs text-textMuted">
          Select an audit entry to inspect its provenance and details.
        </div>
      {:else}
        {@const badge = formatStatusBadge(selectedEntry)}
        <div class="flex-1 overflow-y-auto p-4 space-y-4">
          <!-- Summary Card -->
          <div class="p-3 rounded-lg bg-surface border border-edge space-y-1.5">
            <div class="flex items-center justify-between gap-2">
              <span class="gp-label text-faint">
                Selected Event
              </span>
              {#if badge}
                <span
                  class="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-full text-micro font-medium border {selectedEntry.is_reverted
                    ? 'bg-danger/15 border-danger/35 text-danger'
                    : 'bg-ok/15 border-ok/35 text-ok'}"
                >
                  <span
                    class="w-1.5 h-1.5 rounded-full {selectedEntry.is_reverted ? 'bg-danger' : 'bg-ok'}"
                  ></span>
                  <span>{badge}</span>
                </span>
              {/if}
            </div>
            <p class="text-sm font-semibold text-textPrimary leading-snug">
              {selectedEntry.title}
            </p>
            <p class="text-xs text-textMuted">
              {selectedEntry.summary}
            </p>
          </div>

          <!-- Metadata Grid -->
          <div class="rounded-lg bg-surface border border-edge p-1.5 space-y-1 text-xs">
            <div class="px-2.5 py-1.5 rounded bg-background/50 flex items-center justify-between gap-3">
              <span class="text-textMuted">Recorded at</span>
              <span class="font-mono text-meta text-textPrimary">
                {formatAuditTimestamp(selectedEntry.timestamp_ms)}
              </span>
            </div>

            {#if selectedEntry.branch}
              <div class="px-2.5 py-1.5 rounded bg-background/50 flex items-center justify-between gap-3">
                <span class="text-textMuted">Target branch</span>
                <span class="font-mono text-meta text-textPrimary bg-background px-2 py-0.5 rounded border border-edgeSoft">
                  {selectedEntry.branch}
                </span>
              </div>
            {/if}

            {#if selectedEntry.source_oid}
              <div class="px-2.5 py-1.5 rounded bg-background/50 flex items-center justify-between gap-3">
                <span class="text-textMuted">Source commit</span>
                <span class="font-mono text-meta text-accent bg-background px-2 py-0.5 rounded border border-edgeSoft">
                  {shortOid(selectedEntry.source_oid)}
                </span>
              </div>
            {/if}

            {#if selectedEntry.landed_oid}
              <div class="px-2.5 py-1.5 rounded bg-background/50 flex items-center justify-between gap-3">
                <span class="text-textMuted">
                  {selectedEntry.source === "green_ref" ? "Verified commit" : "Landed commit"}
                </span>
                <span class="font-mono text-meta text-accent bg-background px-2 py-0.5 rounded border border-edgeSoft">
                  {shortOid(selectedEntry.landed_oid)}
                </span>
              </div>
            {/if}

            {#if selectedEntry.reverted_by}
              <div class="px-2.5 py-1.5 rounded bg-background/50 flex items-center justify-between gap-3">
                <span class="text-textMuted">Reverted by</span>
                <span class="font-mono text-meta text-danger bg-danger/10 px-2 py-0.5 rounded border border-danger/35">
                  {shortOid(selectedEntry.reverted_by)}
                </span>
              </div>
            {/if}

            {#if selectedEntry.status}
              <div class="px-2.5 py-1.5 rounded bg-background/50 flex items-center justify-between gap-3">
                <span class="text-textMuted">Status</span>
                <span class="inline-flex items-center gap-1 font-medium {selectedEntry.is_reverted ? 'text-danger' : 'text-ok'}">
                  <CheckCircle2 class="w-3.5 h-3.5" />
                  <span>{badge ?? selectedEntry.status}</span>
                </span>
              </div>
            {/if}

            {#if selectedEntry.task_id}
              <div class="px-2.5 py-1.5 rounded bg-background/50 flex items-center justify-between gap-3">
                <span class="text-textMuted">Linked task</span>
                <span class="font-mono text-meta text-textPrimary">{selectedEntry.task_id}</span>
              </div>
            {/if}

            {#if selectedEntry.revision !== null}
              <div class="px-2.5 py-1.5 rounded bg-background/50 flex items-center justify-between gap-3">
                <span class="text-textMuted">Revision</span>
                <span class="font-mono text-meta text-textPrimary">Rev {selectedEntry.revision}</span>
              </div>
            {/if}

            {#if selectedEntry.event_kind}
              <div class="px-2.5 py-1.5 rounded bg-background/50 flex items-center justify-between gap-3">
                <span class="text-textMuted">Event kind</span>
                <span class="font-mono text-meta text-textPrimary">{selectedEntry.event_kind}</span>
              </div>
            {/if}
          </div>

          <!-- Task Revision Field-by-Field Diff -->
          {#if selectedEntry.field_diffs.length > 0}
            <div class="rounded-lg bg-surface border border-edge overflow-hidden" data-testid="audit-field-diffs">
              <div class="px-3 py-1.5 bg-background/50 gp-label text-textMuted">
                Field Changes
              </div>
              <div class="p-2 space-y-2">
                {#each selectedEntry.field_diffs as diff (diff.field)}
                  <div class="p-2 rounded bg-background/40 space-y-1 text-xs">
                    <div class="font-medium text-textPrimary">{diff.field}</div>
                    {#if diff.before !== null}
                      <div class="font-mono text-meta text-danger bg-danger/10 px-2 py-0.5 rounded break-words">
                        - {diff.before}
                      </div>
                    {/if}
                    {#if diff.after !== null}
                      <div class="font-mono text-meta text-ok bg-ok/10 px-2 py-0.5 rounded break-words">
                        + {diff.after}
                      </div>
                    {/if}
                  </div>
                {/each}
              </div>
            </div>
          {/if}

          <!-- Board Event JSON Payload Summary -->
          {#if selectedEntry.source === "board_event" && selectedEntry.payload_summary}
            <div class="rounded-lg bg-surface border border-edge overflow-hidden" data-testid="audit-event-payload">
              <div class="px-3 py-1.5 bg-background/50 gp-label text-textMuted">
                Event Payload
              </div>
              <pre class="p-3 text-meta font-mono text-textPrimary overflow-x-auto whitespace-pre-wrap break-words">{selectedEntry.payload_summary}</pre>
            </div>
          {/if}

          <!-- Deep-link Action Buttons -->
          <div class="flex flex-wrap items-center gap-2 pt-1">
            {#if selectedEntry.task_id}
              <button
                type="button"
                onclick={() => openTaskInEditor(selectedEntry.task_id!)}
                class="h-8 px-3 rounded-md bg-accent hover:bg-accent/90 text-onAccent text-xs font-semibold flex items-center gap-1.5 transition-colors cursor-pointer"
              >
                <ExternalLink class="w-3.5 h-3.5" />
                <span>Open task</span>
              </button>
            {/if}

            {#if selectedEntry.landed_oid}
              <button
                type="button"
                onclick={() => inspectCommitDiff(selectedEntry.landed_oid!, selectedEntry.title)}
                class="h-8 px-3 rounded-md bg-background hover:bg-surfaceHover border border-edge text-textPrimary text-xs font-medium flex items-center gap-1.5 transition-colors cursor-pointer"
              >
                <FileDiff class="w-3.5 h-3.5" />
                <span>Inspect commit diff</span>
              </button>
            {/if}

            {#if selectedEntry.reverted_by}
              <button
                type="button"
                onclick={() => inspectCommitDiff(selectedEntry.reverted_by!, `Revert ${shortOid(selectedEntry.reverted_by)}`)}
                class="h-8 px-3 rounded-md bg-danger/15 hover:bg-danger/20 border border-danger/35 text-danger text-xs font-medium flex items-center gap-1.5 transition-colors cursor-pointer"
              >
                <Undo2 class="w-3.5 h-3.5" />
                <span>Inspect revert commit</span>
              </button>
            {/if}
          </div>
        </div>
      {/if}
    </aside>
  </div>
</div>
