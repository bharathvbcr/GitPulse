<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Under the thread filter: look for the same words in the messages. Nothing
   * is read until the reader chooses it, and what is found is shown as text.
   * With the index of saved conversations on (Settings), the same search also
   * asks it, for the sessions of this repository that are not threads here.
   */
  import Search from "@lucide/svelte/icons/search";
  import { maviClient } from "../../mavi/client";
  import { searchable, searchMessages, searchSaved, type MessageSearchResult } from "../../mavi/messageSearch";
  import { parseSnippetParts } from "../../mavi/rail";
  import { maviStore } from "../../mavi/store.svelte";
  import type { MaviSessionSearchHit } from "../../mavi/types";
  import { formatAge } from "../../storage/format";
  import { currentRepoPath } from "../../stores/repoStore";

  let { query, onOpenHit }: { query: string; onOpenHit: (key: string, query: string) => void } = $props();

  let words = $derived(query.trim());
  let busy = $state<string | null>(null);
  let shown = $state<{ words: string; result: MessageSearchResult } | null>(null);
  let failed = $state<{ words: string; reason: string } | null>(null);
  let saved = $state<{ words: string; hits: readonly MaviSessionSearchHit[]; reason: string | null } | null>(null);
  // An answer belongs to the words it was asked for, and goes when they change.
  let result = $derived(shown?.words === words ? shown.result : null);
  let savedResult = $derived(maviStore.conversationIndex && saved?.words === words ? saved : null);

  /** The timeline that holds a thread's conversation, not one that says why it could not be read. */
  function loaded(key: string) {
    if (maviStore.replayErrors[key] !== undefined) return null;
    const history = maviStore.historyStatus[key];
    if (history && history.status !== "found") return null;
    return maviStore.timelines[key] ?? null;
  }

  export async function run() {
    if (!searchable(words) || busy === words) return;
    const asked = words;
    busy = asked;
    failed = null;
    const repoPath = $currentRepoPath;
    if (maviStore.conversationIndex && repoPath) void runSaved(asked, repoPath);
    try {
      const found = await searchMessages(asked, maviStore.records, loaded, maviClient.searchMessages);
      if (busy === asked) shown = { words: asked, result: found };
    } catch (error) {
      if (busy === asked) failed = { words: asked, reason: error instanceof Error ? error.message : String(error) };
    } finally {
      if (busy === asked) busy = null;
    }
  }

  async function runSaved(asked: string, repoPath: string) {
    let hits: readonly MaviSessionSearchHit[] = [];
    let reason: string | null = null;
    try {
      hits = await searchSaved(asked, repoPath, maviStore.records, maviClient.searchSessions);
    } catch (error) {
      reason = error instanceof Error ? error.message : String(error);
    }
    if (asked === words) saved = { words: asked, hits, reason };
  }

  function openSaved(hit: MaviSessionSearchHit) {
    const key = maviStore.threadForSaved(hit);
    if (key) onOpenHit(key, words);
  }

  const title = (key: string) => maviStore.record(key)?.title ?? "A removed thread";
</script>

{#if searchable(words)}
  <section class="mavi-messages" aria-label="Messages">
    <button type="button" class="mavi-messages-row rounded-lg flex items-center gap-2 text-xs text-textMuted" disabled={busy === words} onclick={() => void run()}>
      <Search size={11} class="shrink-0" aria-hidden="true" />
      <span class="truncate min-w-0">{busy === words ? "Searching messages…" : `Search messages for “${words}”`}</span>
    </button>
    <div role="status">
      {#if failed?.words === words}
        <p class="mavi-messages-note text-meta text-danger">Couldn't search the messages: {failed.reason}</p>
      {:else if result}
        {#if result.hits.length === 0}
          <p class="mavi-messages-note text-meta text-textMuted">No messages match “{words}”.</p>
        {/if}
        {#if result.partial}
          <p class="mavi-messages-note text-meta text-textMuted">Stopped early; not every message was searched.</p>
        {/if}
        {#if result.skipped > 0}
          <p class="mavi-messages-note text-meta text-textMuted">
            Not searched: {result.skipped === 1 ? "1 thread on an SSH host or" : `${result.skipped} threads on SSH hosts or`} with no readable transcript.
          </p>
        {/if}
      {/if}
    </div>
    {#if result && result.hits.length > 0}
      <ul>
        {#each result.hits as hit, i (i)}
          <li>
            <button type="button" class="mavi-messages-row rounded-lg block" onclick={() => onOpenHit(hit.key, words)}>
              <span class="flex items-center gap-1.5 min-w-0">
                <span class="text-xs text-textPrimary truncate min-w-0">{title(hit.key)}</span>
                <span class="text-micro text-textMuted shrink-0">turn {hit.turn}{hit.at ? ` · ${formatAge(hit.at)}` : ""}</span>
              </span>
              <span class="mavi-messages-text text-meta text-textMuted">{hit.role === "user" ? "You: " : ""}{hit.before}<mark>{hit.matched}</mark>{hit.after}</span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
    {#if savedResult?.reason}
      <p class="mavi-messages-note text-meta text-danger" role="alert">Couldn't search the saved sessions: {savedResult.reason}</p>
    {:else if savedResult && savedResult.hits.length > 0}
      <h3 class="mavi-messages-note gp-label">Other saved sessions</h3>
      <ul data-testid="mavi-search-hits">
        {#each savedResult.hits as hit (hit.sourcePath)}
          <li>
            <button type="button" class="mavi-messages-row rounded-lg block" title="Open this conversation. No agent starts until you resume it." onclick={() => openSaved(hit)}>
              <span class="flex items-center gap-1.5 min-w-0">
                <span class="text-xs text-textPrimary truncate min-w-0">{hit.title}</span>
                <span class="text-micro text-textMuted shrink-0">{formatAge(hit.updatedAtMs)}</span>
              </span>
              <span class="mavi-messages-text text-meta text-textMuted" data-testid="mavi-search-snippet">{#each parseSnippetParts(hit.snippet) as part, i (i)}{#if part.hit}<mark>{part.text}</mark>{:else}{part.text}{/if}{/each}</span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  </section>
{/if}

<style>
  .mavi-messages {
    margin-top: 6px;
    padding: 6px;
    border-top: 1px solid var(--gp-edge-soft);
  }
  .mavi-messages-row {
    width: 100%;
    padding: 6px 8px;
    text-align: left;
  }
  .mavi-messages-row:hover:not(:disabled) {
    background: rgb(var(--c-surface) / 0.7);
  }
  .mavi-messages-note {
    padding: 4px 8px;
  }
  .mavi-messages-text {
    display: -webkit-box;
    overflow: hidden;
    overflow-wrap: anywhere;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 3;
    line-clamp: 3;
  }
  mark {
    background: rgb(var(--c-accent) / 0.25);
    color: rgb(var(--c-text));
  }
</style>
