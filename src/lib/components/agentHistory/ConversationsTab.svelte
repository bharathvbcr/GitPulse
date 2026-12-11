<script lang="ts">
  import { MessagesSquare, RefreshCw, Wrench } from "@lucide/svelte";
  import {
    formatByteSize,
    formatEpochMs,
    listPastTranscripts,
    readPastTranscript,
  } from "../../agentHistory/client";
  import { agentHistoryNav } from "../../agentHistory/navigation";
  import type {
    PastTranscriptList,
    PastTranscriptSummary,
    ReadOnlyTranscript,
  } from "../../agentHistory/types";
  import { currentRepoPath } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let listLoading = $state(false);
  let listError = $state<string | null>(null);
  let listResult = $state<PastTranscriptList | null>(null);

  let selectedSessionId = $state<string | null>(null);
  let selectedSource = $state<string | null>(null);
  let transcriptLoading = $state(false);
  let transcriptError = $state<string | null>(null);
  let transcript = $state<ReadOnlyTranscript | null>(null);

  let lastRepo = $state<string | null>(null);
  let lastNavNonce = $state<number>(-1);

  $effect(() => {
    const repo = $currentRepoPath;
    if (repo !== lastRepo) {
      lastRepo = repo;
      listResult = null;
      transcript = null;
      selectedSessionId = null;
      selectedSource = null;
      if (repo) {
        void refreshList();
      }
    }
  });

  $effect(() => {
    const nav = $agentHistoryNav;
    const repo = $currentRepoPath;
    if (
      repo &&
      nav.category === "conversations" &&
      nav.conversationSessionId &&
      nav.nonce !== lastNavNonce
    ) {
      lastNavNonce = nav.nonce;
      void openSession(nav.conversationSessionId, nav.conversationSource);
    }
  });

  async function refreshList() {
    const repo = $currentRepoPath;
    if (!repo) return;
    listLoading = true;
    listError = null;
    try {
      const next = await listPastTranscripts(repo);
      listResult = next;
      if (!selectedSessionId && next.entries.length > 0) {
        await openSession(next.entries[0].session_id, next.entries[0].source);
      }
    } catch (err) {
      listError = formatError(err);
    } finally {
      listLoading = false;
    }
  }

  async function openSession(sessionId: string, source?: string | null) {
    const repo = $currentRepoPath;
    if (!repo) return;
    selectedSessionId = sessionId;
    selectedSource = source ?? null;
    transcriptLoading = true;
    transcriptError = null;
    try {
      transcript = await readPastTranscript(repo, sessionId, source);
    } catch (err) {
      transcriptError = formatError(err);
      transcript = null;
    } finally {
      transcriptLoading = false;
    }
  }

  function selectSummary(item: PastTranscriptSummary) {
    void openSession(item.session_id, item.source);
  }

  function roleTone(role: string, isError: boolean): "accent" | "ok" | "danger" | "neutral" {
    if (isError) return "danger";
    if (role === "user") return "accent";
    if (role === "assistant") return "ok";
    return "neutral";
  }
</script>

<div class="flex-1 flex flex-col min-h-0 gap-3" data-testid="agent-history-conversations">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2">
      <span class="gp-label flex items-center gap-1.5">
        <MessagesSquare size={12} />
        <span>Past conversations (read-only)</span>
      </span>
      {#if listResult}
        <span class="gp-chip" data-tone="neutral">{listResult.entries.length} found</span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      onclick={() => void refreshList()}
      disabled={listLoading || !$currentRepoPath}
      data-testid="conversations-refresh"
    >
      <RefreshCw size={11} class={listLoading ? "animate-spin" : ""} />
      <span>Refresh</span>
    </button>
  </div>

  {#if !$currentRepoPath}
    <div class="gp-notice text-meta" data-tone="neutral" role="status">
      Open a repository to browse saved Claude Code and Codex conversations.
    </div>
  {:else if listError}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">{listError}</div>
  {:else}
    {#if listResult?.truncated}
      <div class="gp-notice text-meta" data-tone="warn" role="status">
        Conversation listing reached its scan cap; showing the newest conversations found.
      </div>
    {/if}
    {#if listResult && listResult.warnings.length > 0}
      {#each listResult.warnings as warning, idx (`${idx}`)}
        <div class="gp-notice text-micro" data-tone="warn" role="status">{warning}</div>
      {/each}
    {/if}

    <div class="flex-1 grid grid-cols-1 lg:grid-cols-12 gap-3 min-h-0">
      <section class="lg:col-span-4 gp-card p-2 flex flex-col min-h-0 overflow-hidden" aria-label="Saved conversations">
        {#if listLoading && !listResult}
          <p class="p-3 text-meta text-textMuted">Scanning saved conversation transcripts…</p>
        {:else if !listResult || listResult.entries.length === 0}
          <div class="gp-notice text-meta m-2" data-tone="neutral" role="status">
            No saved Claude Code or Codex conversation transcripts were found for this repository.
          </div>
        {:else}
          <ul class="flex-1 overflow-y-auto flex flex-col gap-1" data-testid="conversations-list">
            {#each listResult.entries as item (`${item.source}:${item.session_id}`)}
              {@const active = item.session_id === selectedSessionId}
              <li>
                <button
                  type="button"
                  class="w-full text-left rounded-lg px-2.5 py-2 flex flex-col gap-1 hover:bg-surfaceHover/60"
                  class:bg-surfaceHover={active}
                  aria-current={active ? "true" : undefined}
                  onclick={() => selectSummary(item)}
                  data-testid="conversation-list-item"
                >
                  <div class="flex items-center justify-between gap-2">
                    <span class="gp-chip" data-tone="accent">{item.source}</span>
                    <span class="font-mono text-micro text-textMuted">{formatByteSize(item.bytes)}</span>
                  </div>
                  <div class="font-mono text-xs text-textPrimary truncate">{item.session_id}</div>
                  {#if item.preview}
                    <p class="text-micro text-textMuted line-clamp-2">{item.preview}</p>
                  {/if}
                  <span class="text-micro text-textMuted">{formatEpochMs(item.modified_ms)}</span>
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </section>

      <section class="lg:col-span-8 gp-card p-3 flex flex-col min-h-0 gap-2 overflow-hidden" aria-label="Conversation transcript">
        {#if !selectedSessionId}
          <p class="text-meta text-textMuted">Select a conversation to read its transcript without starting an agent.</p>
        {:else if transcriptLoading}
          <p class="text-meta text-textMuted">Loading read-only conversation transcript…</p>
        {:else if transcriptError}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{transcriptError}</div>
        {:else if transcript && !transcript.found}
          <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="conversation-missing">
            {transcript.notice ?? "Transcript file not found on disk."}
          </div>
        {:else if transcript}
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="flex items-center gap-2 min-w-0">
              <span class="gp-chip" data-tone="accent">{transcript.source}</span>
              <span class="font-mono text-xs text-textPrimary truncate">{transcript.session_id}</span>
            </div>
            <span class="font-mono text-micro text-textMuted">
              {transcript.entries.length} entries · {formatByteSize(transcript.bytes)}
            </span>
          </div>

          {#if transcript.notice}
            <div class="gp-notice text-micro" data-tone="warn" role="status" data-testid="conversation-notice">
              {transcript.notice}
            </div>
          {/if}

          {#if transcript.entries.length === 0}
            <div class="gp-notice text-meta" data-tone="neutral" role="status">
              This transcript file contained no displayable conversation entries.
            </div>
          {:else}
            <ol class="flex-1 overflow-y-auto flex flex-col gap-2 pr-1" data-testid="conversation-entries">
              {#each transcript.entries as entry, idx (`${idx}`)}
                <li class="rounded-lg bg-background p-2.5 flex flex-col gap-1" data-testid="conversation-entry">
                  <div class="flex items-center justify-between gap-2">
                    <div class="flex items-center gap-1.5">
                      <span class="gp-chip" data-tone={roleTone(entry.role, entry.is_error)}>
                        {entry.role}
                      </span>
                      {#if entry.tool_name}
                        <span class="inline-flex items-center gap-1 font-mono text-micro text-textMuted">
                          <Wrench size={10} />
                          {entry.tool_name}
                        </span>
                      {/if}
                    </div>
                    {#if entry.timestamp}
                      <span class="font-mono text-micro text-textMuted">{entry.timestamp}</span>
                    {/if}
                  </div>
                  <pre class="font-mono text-xs text-textPrimary whitespace-pre-wrap wrap-break-word">{entry.text}</pre>
                </li>
              {/each}
            </ol>
          {/if}
        {/if}
      </section>
    </div>
  {/if}
</div>
