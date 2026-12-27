<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The task sheet's History pane: each saved revision and what it changed.
   *
   * Agents rewrite tasks as well as people, and the store keeps every version;
   * this is where a person sees what a save did to the one they wrote. It only
   * reads. The store does not record who made a save, so none is named.
   */
  import { onDestroy, untrack } from "svelte";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Skeleton from "./Skeleton.svelte";
  import { formatDate, formatRelativeTime } from "../format";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { explainError, getTaskHistory, type Repository, type Task, type WorkspaceCard } from "../workbench/client";
  import { bounded } from "../workbench/taskActions";
  import { diffTaskRevisions, type RevisionLine } from "../workbench/taskRevisionDiff";

  let { taskId, revision, repositories = [], workspaces = [] }: {
    taskId: string;
    /** The revision the sheet holds: a save reads the history again. */
    revision: number;
    repositories?: Repository[];
    workspaces?: WorkspaceCard[];
  } = $props();

  let saved = $state.raw<Task[]>([]);
  /** Where the next older page starts; null once the oldest kept revision is loaded. */
  let before = $state<number | null>(null);
  let loading = $state(false);
  let error = $state("");
  /** The read that failed was Load older: trying again reads that page, and keeps what is on screen. */
  let failedOlder = $state(false);
  let open = $state<ReadonlySet<number>>(new Set());
  let ticket = 0;
  onDestroy(() => { ticket++; });

  async function load(older = false) {
    const mine = ++ticket;
    loading = true; error = "";
    try {
      const page = await bounded(getTaskHistory(taskId, older && before !== null ? before : undefined));
      if (mine !== ticket) return;
      saved = older ? [...saved, ...page.items] : page.items;
      before = page.before;
      // The newest save is what most readers came for.
      if (!older) open = new Set(page.items.slice(0, 1).map((item) => item.revision));
    } catch (cause) {
      if (mine !== ticket) return;
      failedOlder = older;
      const copy = describeFailure({ verb: "read", object: "this task's history" }, explainError(cause));
      error = [copy.headline, copy.detail].filter(Boolean).join(" ");
    } finally { if (mine === ticket) loading = false; }
  }
  $effect(() => {
    void taskId; void revision;
    untrack(() => { void load(); });
  });

  const names = $derived(new Map([...repositories, ...workspaces].map((entry) => [entry.id, entry.name])));
  const rows = $derived(saved.map((item, index) => {
    const older = saved[index + 1] ?? null;
    return { item, older, changes: older ? diffTaskRevisions(older, item, names) : [] };
  }));

  function toggle(target: number) {
    const next = new Set(open);
    if (!next.delete(target)) next.add(target);
    open = next;
  }
  const MARK: Record<RevisionLine["kind"], string> = { add: "+", remove: "−", same: "", gap: "" };
</script>

<div class="history" data-testid="task-history">
  {#if error}<div class="gp-notice" data-tone="danger" role="alert"><span class="min-w-0 flex-1">{error}</span><button class="gp-btn shrink-0" data-size="sm" type="button" onclick={() => load(failedOlder)} disabled={loading}>Try again</button></div>{/if}
  {#if !saved.length && loading}<Skeleton variant="text" count={3} />{/if}
  <ol>
    {#each rows as { item, older, changes } (item.revision)}
      {@const shown = open.has(item.revision)}
      <li data-task-revision={item.revision}>
        <button type="button" class="gp-btn w-full" aria-expanded={shown} onclick={() => toggle(item.revision)}>
          {#if shown}<ChevronDown size={12} />{:else}<ChevronRight size={12} />{/if}
          <span class="tabular-nums">Revision {item.revision}</span>
          <span class="flex-1 min-w-0 truncate text-left font-normal text-textMuted">{!older ? (before === null ? "Oldest kept" : "") : changes.length ? changes.map((change) => change.label).join(", ") : "No field changed"}</span>
          <span class="text-meta font-normal text-textMuted" title={formatDate(item.updated_at)}>{formatRelativeTime(item.updated_at)}</span>
        </button>
        {#if shown}
          <div class="changes">
            {#if !older}
              <p class="meta">{before === null ? "This is the oldest revision the store keeps, so there is nothing to compare it with." : "Load older revisions to see what this one changed."}</p>
            {:else if !changes.length}
              <p class="meta">None of the task's fields changed since revision {older.revision}. Moving a card within its column saves a revision too, and so does deleting or restoring a task.</p>
            {:else}
              <p class="meta">Changed since revision {older.revision}</p>
              {#each changes as change (change.field)}
                <h4 class="gp-label">{change.label}</h4>
                <div class="lines" data-history-field={change.field}>
                  {#each change.lines as line, index (index)}
                    <div data-kind={line.kind}><span class="mark" aria-hidden="true">{MARK[line.kind]}</span>{#if line.kind === "add"}<span class="sr-only">Added: </span>{:else if line.kind === "remove"}<span class="sr-only">Removed: </span>{/if}<span class="text">{line.text}</span></div>
                  {/each}
                </div>
              {/each}
            {/if}
          </div>
        {/if}
      </li>
    {/each}
  </ol>
  {#if before !== null}<button class="gp-btn" data-size="sm" type="button" onclick={() => load(true)} disabled={loading}>{loading ? "Loading…" : "Load older"}</button>{/if}
</div>

<style>
  .history{display:flex;flex-direction:column;align-items:flex-start;gap:10px}
  ol{width:100%;margin:0;padding:0;list-style:none;display:flex;flex-direction:column;gap:6px}
  .changes{padding:8px 4px 10px 20px}
  .meta{margin:0;font-size:var(--text-meta);color:rgb(var(--c-text-muted));line-height:1.5}
  h4{margin:10px 0 4px}
  .lines{border:1px solid rgb(var(--c-border)/.35);border-radius:var(--gp-r-md);overflow:hidden;font-size:var(--text-xs);line-height:1.5}
  .lines > div{display:flex;gap:6px;padding:2px 8px}
  .lines > [data-kind="add"]{background:rgb(var(--c-ok)/.14)}
  .lines > [data-kind="remove"]{background:rgb(var(--c-danger)/.14)}
  .lines > [data-kind="same"],.lines > [data-kind="gap"]{color:rgb(var(--c-text-muted))}
  .lines > [data-kind="gap"]{font-style:italic}
  .mark{width:1ch;flex-shrink:0;user-select:none}
  .text{min-width:0;white-space:pre-wrap;overflow-wrap:anywhere}
</style>
