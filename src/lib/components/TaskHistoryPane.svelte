<script lang="ts">
  import { untrack } from "svelte";
  import { formatRelativeTime } from "../format";
  import {
    explainError,
    getTaskHistory,
    HISTORY_PAGE_SIZE,
    type Repository,
    type Task,
  } from "../workbench/client";
  import { diffTaskRevisions } from "../workbench/taskRevisionDiff";

  let {
    taskId,
    currentRevision,
    repositories = [],
    disabled = false,
    onRestore,
  }: {
    taskId: string;
    currentRevision: number;
    repositories?: Repository[];
    disabled?: boolean;
    onRestore: (revision: Task) => void;
  } = $props();

  let revisions = $state<Task[]>([]);
  let loading = $state(false);
  let loadingMore = $state(false);
  let error = $state("");
  let hasMore = $state(false);
  let nextCursor = $state<number | null>(null);
  let selectedRev = $state<number | null>(null);
  let compareAgainstRev = $state<number | null>(null);
  let requestToken = 0;

  const repoNameMap = $derived(new Map(repositories.map((repo) => [repo.id, repo.name])));

  async function loadInitial(id: string) {
    const token = ++requestToken;
    loading = true;
    error = "";
    try {
      const page = await getTaskHistory(id, { limit: HISTORY_PAGE_SIZE, newestFirst: true });
      if (token !== requestToken) return;
      revisions = page.items;
      hasMore = page.has_more;
      nextCursor = page.has_more ? page.next_cursor : null;
      // Default selection: second-newest revision if available so the diff shows the latest change,
      // matching the "Rev 3 vs Rev 4" comparison flow.
      if (page.items.length >= 2) {
        selectedRev = page.items[1].revision;
        compareAgainstRev = page.items[0].revision;
      } else if (page.items.length === 1) {
        selectedRev = page.items[0].revision;
        compareAgainstRev = null;
      } else {
        selectedRev = null;
        compareAgainstRev = null;
      }
    } catch (cause) {
      if (token !== requestToken) return;
      error = explainError(cause);
    } finally {
      if (token === requestToken) loading = false;
    }
  }

  async function loadOlder() {
    if (loadingMore || !hasMore || nextCursor === null) return;
    const token = requestToken;
    loadingMore = true;
    error = "";
    try {
      const page = await getTaskHistory(taskId, {
        limit: HISTORY_PAGE_SIZE,
        newestFirst: true,
        beforeRevision: nextCursor,
      });
      if (token !== requestToken) return;
      const seen = new Set(revisions.map((r) => r.revision));
      const appended = page.items.filter((r) => !seen.has(r.revision));
      revisions = [...revisions, ...appended];
      hasMore = page.has_more;
      nextCursor = page.has_more ? page.next_cursor : null;
    } catch (cause) {
      if (token !== requestToken) return;
      error = explainError(cause);
    } finally {
      if (token === requestToken) loadingMore = false;
    }
  }

  $effect(() => {
    const id = taskId;
    void currentRevision;
    if (!id) return;
    untrack(() => {
      void loadInitial(id);
    });
  });

  function selectRevision(rev: Task, index: number) {
    selectedRev = rev.revision;
    if (index > 0) {
      compareAgainstRev = revisions[index - 1].revision;
    } else if (revisions.length > 1) {
      compareAgainstRev = revisions[1].revision;
    } else {
      compareAgainstRev = null;
    }
  }

  const selectedTask = $derived(revisions.find((r) => r.revision === selectedRev) ?? revisions[0] ?? null);
  const compareTask = $derived(
    compareAgainstRev !== null
      ? (revisions.find((r) => r.revision === compareAgainstRev) ?? null)
      : null,
  );

  // Order comparison chronologically (older -> newer) so added/removed lines read naturally.
  const orderedPair = $derived.by(() => {
    if (!selectedTask || !compareTask || selectedTask.revision === compareTask.revision) return null;
    return selectedTask.revision < compareTask.revision
      ? { older: selectedTask, newer: compareTask }
      : { older: compareTask, newer: selectedTask };
  });

  const diffs = $derived(
    orderedPair ? diffTaskRevisions(orderedPair.older, orderedPair.newer, repoNameMap) : [],
  );
</script>

<div class="history-pane" data-testid="task-history-pane">
  {#if error}
    <div class="gp-notice gp-notice-error" role="alert">
      <span>{error}</span>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadInitial(taskId)}>Refresh</button>
    </div>
  {/if}

  {#if loading && revisions.length === 0}
    <p class="history-empty">Loading revision history…</p>
  {:else if revisions.length === 0}
    <p class="history-empty">No saved revisions yet.</p>
  {:else}
    <div class="history-split">
      <div class="history-rail" role="listbox" aria-label="Task revisions" data-testid="task-history-rail">
        {#each revisions as rev, index (rev.revision)}
          {@const active = selectedTask?.revision === rev.revision}
          <button
            type="button"
            role="option"
            aria-selected={active}
            class="rev-row transition-colors"
            data-active={active ? "true" : "false"}
            data-testid="task-history-rev-{rev.revision}"
            onclick={() => selectRevision(rev, index)}
          >
            <span class="rev-label">Rev {rev.revision}</span>
            <span class="rev-time">{formatRelativeTime(Math.floor(rev.updated_at / 1000))}</span>
          </button>
        {/each}
        {#if hasMore}
          <button
            type="button"
            class="gp-btn load-older"
            data-size="sm"
            data-variant="ghost"
            disabled={loadingMore}
            data-testid="task-history-load-more"
            onclick={() => void loadOlder()}
          >
            {loadingMore ? "Loading…" : "Load older"}
          </button>
        {/if}
      </div>

      <div class="history-diff" data-testid="task-history-diff">
        {#if orderedPair}
          <div class="diff-header">
            <span class="diff-title">
              Comparing Rev {orderedPair.older.revision} against Rev {orderedPair.newer.revision}
            </span>
            <span class="diff-count tabular-nums">
              {diffs.length} {diffs.length === 1 ? "field" : "fields"} changed
            </span>
          </div>

          {#if revisions.length > 2}
            <div class="compare-picker">
              <label class="compare-label">
                <span>Compare with</span>
                <select
                  class="gp-select"
                  aria-label="Compare against revision"
                  data-testid="task-history-compare-select"
                  value={compareAgainstRev ?? ""}
                  onchange={(e) => {
                    const next = Number((e.currentTarget as HTMLSelectElement).value);
                    if (Number.isFinite(next) && next > 0) compareAgainstRev = next;
                  }}
                >
                  {#each revisions as rev (rev.revision)}
                    {#if rev.revision !== selectedTask?.revision}
                      <option value={rev.revision}>Rev {rev.revision}</option>
                    {/if}
                  {/each}
                </select>
              </label>
            </div>
          {/if}

          {#if diffs.length === 0}
            <p class="history-empty">No field differences between these revisions.</p>
          {:else}
            <div class="diff-cards">
              {#each diffs as entry (entry.field)}
                <div class="diff-card" data-testid="task-history-field-{entry.field}">
                  <div class="diff-card-head">
                    <span>{entry.label}</span>
                    <span class="gp-chip" data-tone={entry.kind === "added" ? "ok" : entry.kind === "removed" ? "danger" : "neutral"}>
                      {entry.kind}
                    </span>
                  </div>
                  <div class="diff-lines">
                    {#each entry.lines as line, idx (idx)}
                      <div
                        class="diff-line"
                        data-kind={line.kind}
                      >
                        <span class="diff-prefix" aria-hidden="true">
                          {line.kind === "add" ? "+" : line.kind === "remove" ? "-" : " "}
                        </span>
                        <span class="diff-text">{line.text}</span>
                      </div>
                    {/each}
                  </div>
                </div>
              {/each}
            </div>
          {/if}
        {:else if selectedTask}
          <div class="diff-header">
            <span class="diff-title">Revision {selectedTask.revision}</span>
            <span class="diff-count">Initial revision</span>
          </div>
          <div class="diff-cards">
            <div class="diff-card">
              <div class="diff-card-head"><span>Title</span></div>
              <div class="diff-lines">
                <div class="diff-line" data-kind="same">
                  <span class="diff-prefix" aria-hidden="true"> </span>
                  <span class="diff-text">{selectedTask.title}</span>
                </div>
              </div>
            </div>
          </div>
        {/if}

        {#if selectedTask}
          <div class="history-actions">
            <button
              type="button"
              class="gp-btn"
              disabled={disabled}
              data-testid="task-history-restore"
              onclick={() => onRestore(selectedTask)}
            >
              Restore to draft
            </button>
          </div>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .history-pane {
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-height: 240px;
  }
  .history-empty {
    margin: 12px 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .history-split {
    display: flex;
    gap: 12px;
    min-height: 260px;
    align-items: flex-start;
  }
  .history-rail {
    width: 148px;
    flex-shrink: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding-right: 10px;
    border-right: 1px solid rgb(var(--c-border) / 0.35);
  }
  .rev-row {
    width: 100%;
    text-align: left;
    padding: 7px 8px;
    border-radius: var(--gp-r-md);
    border: 0;
    border-left: 2px solid transparent;
    background: transparent;
    color: rgb(var(--c-text-muted));
    display: flex;
    flex-direction: column;
    gap: 2px;
    cursor: pointer;
    font-size: var(--text-meta);
  }
  .rev-row:hover {
    background: rgb(var(--c-surface-hover));
    color: rgb(var(--c-text));
  }
  .rev-row[data-active="true"] {
    background: rgb(var(--c-accent) / 0.14);
    border-left-color: rgb(var(--c-accent));
    color: rgb(var(--c-accent));
    font-weight: 500;
  }
  .rev-time {
    font-size: var(--text-micro);
    opacity: 0.8;
  }
  .load-older {
    margin-top: 4px;
    align-self: flex-start;
  }
  .history-diff {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .diff-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .diff-title {
    font-weight: 500;
    color: rgb(var(--c-text));
  }
  .diff-count {
    font-size: var(--text-micro);
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  }
  .compare-picker {
    display: flex;
    align-items: center;
  }
  .compare-label {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--text-micro);
    color: rgb(var(--c-text-muted));
  }
  .diff-cards {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .diff-card {
    border: 1px solid rgb(var(--c-border) / 0.35);
    border-radius: var(--gp-r-md);
    background: rgb(var(--c-bg) / 0.55);
    overflow: hidden;
  }
  .diff-card-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 10px;
    background: rgb(var(--c-surface) / 0.8);
    border-bottom: 1px solid rgb(var(--c-border) / 0.35);
    font-size: var(--text-meta);
    font-weight: 500;
  }
  .diff-lines {
    padding: 6px;
    display: flex;
    flex-direction: column;
    gap: 3px;
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    font-size: var(--text-micro);
    line-height: 1.45;
  }
  .diff-line {
    display: flex;
    gap: 6px;
    padding: 3px 6px;
    border-radius: var(--gp-r-xs);
    border-left: 2px solid transparent;
    overflow-wrap: anywhere;
    white-space: pre-wrap;
  }
  .diff-line[data-kind="remove"] {
    background: rgb(var(--c-danger) / 0.14);
    border-left-color: rgb(var(--c-danger));
    color: rgb(var(--c-danger));
  }
  .diff-line[data-kind="add"] {
    background: rgb(var(--c-ok) / 0.14);
    border-left-color: rgb(var(--c-ok));
    color: rgb(var(--c-ok));
  }
  .diff-line[data-kind="same"] {
    color: rgb(var(--c-text-muted));
  }
  .diff-prefix {
    flex-shrink: 0;
    user-select: none;
  }
  .history-actions {
    display: flex;
    justify-content: flex-end;
    padding-top: 6px;
    border-top: 1px solid rgb(var(--c-border) / 0.35);
  }
</style>
