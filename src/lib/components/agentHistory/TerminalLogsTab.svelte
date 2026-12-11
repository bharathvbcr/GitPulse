<script lang="ts">
  import { onMount } from "svelte";
  import { RefreshCw, Shield, ShieldOff, Terminal } from "@lucide/svelte";
  import {
    formatByteSize,
    formatEpochMs,
    listSavedTranscripts,
  } from "../../agentHistory/client";
  import type { SavedTranscriptEntry, SavedTranscriptList } from "../../agentHistory/types";
  import {
    readSavedTranscript,
    transcriptNotices,
    transcriptPlainText,
    type SavedTranscript,
  } from "../../terminal/savedTranscript";
  import { formatError } from "../../ui/formatError";

  let listLoading = $state(false);
  let listError = $state<string | null>(null);
  let listResult = $state<SavedTranscriptList | null>(null);

  let selectedKey = $state<string | null>(null);
  let selectedEntry = $state<SavedTranscriptEntry | null>(null);
  let redactSecrets = $state(true);
  let transcriptLoading = $state(false);
  let transcriptResult = $state<SavedTranscript | null>(null);

  function entryKey(entry: SavedTranscriptEntry): string {
    return `${entry.session_id}::${entry.run_id ?? ""}::${entry.archived_run ? "archived" : "current"}`;
  }

  async function refreshList() {
    listLoading = true;
    listError = null;
    try {
      const next = await listSavedTranscripts();
      listResult = next;
      if (selectedEntry) {
        const still = next.entries.find((e) => entryKey(e) === selectedKey);
        if (!still) {
          selectedEntry = null;
          selectedKey = null;
          transcriptResult = null;
        }
      } else if (next.entries.length > 0) {
        await selectEntry(next.entries[0]);
      }
    } catch (err) {
      listError = formatError(err);
    } finally {
      listLoading = false;
    }
  }

  async function selectEntry(entry: SavedTranscriptEntry) {
    selectedEntry = entry;
    selectedKey = entryKey(entry);
    await loadTranscript(entry, redactSecrets);
  }

  async function loadTranscript(entry: SavedTranscriptEntry, redact: boolean) {
    transcriptLoading = true;
    try {
      transcriptResult = await readSavedTranscript(entry.session_id, {
        redact,
        runId: entry.run_id ?? undefined,
      });
    } finally {
      transcriptLoading = false;
    }
  }

  async function toggleRedaction() {
    redactSecrets = !redactSecrets;
    if (selectedEntry) {
      await loadTranscript(selectedEntry, redactSecrets);
    }
  }

  onMount(() => {
    void refreshList();
  });
</script>

<div class="flex-1 flex flex-col min-h-0 gap-3" data-testid="agent-history-terminal-logs">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2">
      <span class="gp-label flex items-center gap-1.5">
        <Terminal size={12} />
        <span>Saved terminal logs</span>
      </span>
      {#if listResult}
        <span class="gp-chip" data-tone="neutral">{listResult.entries.length} saved</span>
      {/if}
    </div>
    <div class="flex items-center gap-2">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-variant={redactSecrets ? "primary" : "ghost"}
        onclick={() => void toggleRedaction()}
        disabled={transcriptLoading}
        data-testid="terminal-log-redact-toggle"
      >
        {#if redactSecrets}
          <Shield size={11} />
          <span>Redaction on</span>
        {:else}
          <ShieldOff size={11} />
          <span>Redaction off</span>
        {/if}
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => void refreshList()}
        disabled={listLoading}
        data-testid="terminal-logs-refresh"
      >
        <RefreshCw size={11} class={listLoading ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
    </div>
  </div>

  {#if listError}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">{listError}</div>
  {:else if listResult && !listResult.available}
    <div class="gp-notice text-meta" data-tone="warn" role="status">
      {listResult.reason ?? "Saved terminal transcripts are unavailable on this host."}
    </div>
  {:else}
    {#if listResult?.truncated}
      <div class="gp-notice text-meta" data-tone="warn" role="status">
        The transcript directory exceeded its scan limit; only the scanned subset is listed.
      </div>
    {/if}

    <div class="flex-1 grid grid-cols-1 lg:grid-cols-12 gap-3 min-h-0">
      <section class="lg:col-span-4 gp-card p-2 flex flex-col min-h-0 overflow-hidden" aria-label="Saved terminal sessions">
        {#if listLoading && !listResult}
          <p class="p-3 text-meta text-textMuted">Loading saved terminal logs…</p>
        {:else if !listResult || listResult.entries.length === 0}
          <div class="gp-notice text-meta m-2" data-tone="neutral" role="status">
            No saved terminal transcripts were found on disk. Transcripts are kept for up to 14 days within the host size cap.
          </div>
        {:else}
          <ul class="flex-1 overflow-y-auto flex flex-col gap-1" data-testid="terminal-log-list">
            {#each listResult.entries as entry (entryKey(entry))}
              {@const active = entryKey(entry) === selectedKey}
              <li>
                <button
                  type="button"
                  class="w-full text-left rounded-lg px-2.5 py-2 flex flex-col gap-1 hover:bg-surfaceHover/60"
                  class:bg-surfaceHover={active}
                  aria-current={active ? "true" : undefined}
                  onclick={() => void selectEntry(entry)}
                  data-testid="terminal-log-item"
                >
                  <div class="flex items-center justify-between gap-2">
                    <span class="font-mono text-xs text-textPrimary truncate">{entry.session_id}</span>
                    <span class="font-mono text-micro text-textMuted shrink-0">{formatByteSize(entry.bytes)}</span>
                  </div>
                  {#if entry.run_id}
                    <div class="font-mono text-micro text-textMuted truncate">Run: {entry.run_id}</div>
                  {/if}
                  <div class="flex items-center justify-between gap-1 flex-wrap">
                    <span class="text-micro text-textMuted">{formatEpochMs(entry.modified_ms)}</span>
                    <div class="flex items-center gap-1">
                      {#if entry.live}
                        <span class="gp-chip" data-tone="ok">Live</span>
                      {/if}
                      {#if entry.archived_run}
                        <span class="gp-chip" data-tone="accent">Archived run</span>
                      {/if}
                      {#if entry.has_previous}
                        <span class="gp-chip" data-tone="warn">Rotated</span>
                      {/if}
                      {#if entry.has_error}
                        <span class="gp-chip" data-tone="danger">Recording error</span>
                      {/if}
                    </div>
                  </div>
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </section>

      <section class="lg:col-span-8 gp-card p-3 flex flex-col min-h-0 gap-2 overflow-hidden" aria-label="Transcript output">
        {#if !selectedEntry}
          <p class="text-meta text-textMuted">Select a saved terminal session to inspect its output read-only.</p>
        {:else if transcriptLoading}
          <p class="text-meta text-textMuted">Reading saved terminal output…</p>
        {:else if !transcriptResult}
          <p class="text-meta text-textMuted">No output loaded yet.</p>
        {:else if transcriptResult.kind === "missing"}
          <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="terminal-log-missing">
            No saved transcript exists for {selectedEntry.session_id}. It may have been evicted for space or aged past the 14-day retention limit.
          </div>
        {:else if transcriptResult.kind === "reused"}
          <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="terminal-log-reused">
            Terminal ID reused: {transcriptResult.reason}
          </div>
        {:else if transcriptResult.kind === "unreadable" || transcriptResult.kind === "unavailable" || transcriptResult.kind === "failed"}
          <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="terminal-log-error">
            {transcriptResult.reason}
          </div>
        {:else}
          {@const notices = transcriptNotices(transcriptResult)}
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="flex items-center gap-2 min-w-0">
              <span class="font-mono text-xs text-textPrimary truncate">{selectedEntry.session_id}</span>
              {#if transcriptResult.runId}
                <span class="gp-chip font-mono" data-tone="neutral">{transcriptResult.runId}</span>
              {/if}
            </div>
            <span class="font-mono text-micro text-textMuted">
              {formatByteSize(transcriptResult.bytes)} shown · {formatByteSize(transcriptResult.retained)} retained
            </span>
          </div>

          {#if notices.length > 0}
            <ul class="flex flex-col gap-1" data-testid="terminal-log-notices">
              {#each notices as notice, idx (`${idx}`)}
                <li class="gp-notice text-micro" data-tone="warn" role="status">{notice}</li>
              {/each}
            </ul>
          {/if}

          <pre
            class="flex-1 overflow-auto rounded-lg bg-background p-3 font-mono text-xs text-textPrimary whitespace-pre-wrap wrap-break-word"
            data-testid="terminal-log-output"
          >{transcriptPlainText(transcriptResult.text) || "(Transcript contains no printable text.)"}</pre>
        {/if}
      </section>
    </div>
  {/if}
</div>
