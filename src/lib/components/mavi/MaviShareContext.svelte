<script lang="ts">
  /**
   * The pane header's "Share context" menu: pick another thread, and its work
   * summary or its conversation waits beside this thread's composer, to go
   * with the next message. Threads shown in other panes are listed first.
   * Nothing is sent from here; the reader still reads and sends the message.
   */
  import { Share2 } from "@lucide/svelte";
  import { toastStore } from "../../stores/toastStore";
  import { maviStore } from "../../mavi/store.svelte";
  import { STATUS_LABEL, targetLabel, type ThreadRecord } from "../../mavi/threads";
  import type { SharedContextKind } from "../../mavi/sharedContext";
  import MaviPopoverDialog from "./MaviPopoverDialog.svelte";

  const uid = $props.id();

  let { targetKey, disabledReason = null }: { targetKey: string; disabledReason?: string | null } = $props();

  let open = $state(false);
  let busy = $state<string | null>(null);
  let triggerEl: HTMLButtonElement | undefined = $state();

  let sources = $derived.by(() => {
    const shown = new Set(maviStore.panes.map((p) => p.key).filter((k): k is string => !!k));
    return maviStore.records
      .filter((r) => r.key !== targetKey)
      .map((record) => ({ record, inPane: shown.has(record.key) }))
      .sort((a, b) => Number(b.inPane) - Number(a.inPane) || b.record.lastActivityAt - a.record.lastActivityAt);
  });

  let pending = $derived(new Set((maviStore.sharedContext[targetKey] ?? []).map((c) => c.fromKey)));

  async function share(record: ThreadRecord, kind: SharedContextKind) {
    if (busy) return;
    busy = record.key;
    try {
      const result = await maviStore.shareContext(record.key, targetKey, kind);
      if (!result.ok) {
        toastStore.warning(result.reason);
        return;
      }
      open = false;
    } finally {
      busy = null;
    }
  }
</script>

<div class="relative" data-mavi-share={uid}>
  <button
    type="button"
    class="gp-icon-btn"
    bind:this={triggerEl}
    aria-expanded={open}
    aria-haspopup="dialog"
    aria-label="Share context from another thread"
    title={disabledReason ?? "Share context from another thread into this one"}
    disabled={!!disabledReason}
    data-testid="mavi-share-context-btn"
    onclick={() => (open = !open)}
  >
    <Share2 size={14} aria-hidden="true" />
  </button>

  <MaviPopoverDialog
    bind:open
    anchor={triggerEl}
    align="end"
    inside={`[data-mavi-share="${uid}"]`}
    label="Share context from another thread"
    testId="mavi-share-context-menu"
    widthClass="w-80"
  >
    <div class="p-2.5 flex flex-col gap-2">
        <div class="flex flex-col gap-0.5">
          <span class="text-xs font-semibold text-textPrimary">Share context</span>
          <span class="text-meta text-textMuted">Goes with this thread's next message, ahead of what you write. You can read or remove it before sending.</span>
        </div>
        {#if sources.length === 0}
          <p class="text-meta text-textMuted py-2">No other thread to share from. Start or open another thread first.</p>
        {:else}
          <ul class="flex flex-col gap-1 max-h-80 overflow-y-auto">
            {#each sources as { record, inPane } (record.key)}
              {@const canShareConversation = Boolean(
                record.sessionId || record.conversationId || maviStore.timelines[record.key]?.items.length,
              )}
              <li class="mavi-share-row rounded-lg flex flex-col gap-1.5">
                <div class="flex items-center gap-1.5 min-w-0">
                  <span class="text-xs text-textPrimary truncate min-w-0 flex-1" title={record.title}>{record.title}</span>
                  {#if inPane}<span class="gp-chip shrink-0" data-tone="accent">In a pane</span>{/if}
                  {#if pending.has(record.key)}<span class="gp-chip shrink-0" data-tone="neutral">Added</span>{/if}
                </div>
                <span class="text-micro text-textMuted truncate">{targetLabel(record.target)} · {STATUS_LABEL[maviStore.status(record)]}</span>
                <div class="flex items-center gap-1.5">
                  {#if record.workSummary?.text.trim()}
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="secondary"
                      data-size="sm"
                      disabled={busy !== null}
                      onclick={() => void share(record, "summary")}
                    >
                      Work summary
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="secondary"
                    data-size="sm"
                    disabled={busy !== null || !canShareConversation}
                    title={canShareConversation
                      ? "Share this thread's conversation"
                      : "This thread has no live session, saved conversation or loaded history to share."}
                    data-testid="mavi-share-conversation-btn"
                    onclick={() => void share(record, "transcript")}
                  >
                    {busy === record.key ? "Reading…" : "Conversation"}
                  </button>
                </div>
              </li>
            {/each}
          </ul>
        {/if}
    </div>
  </MaviPopoverDialog>
</div>

<style>
  .mavi-share-row {
    padding: 8px 10px;
    border: 1px solid var(--gp-edge-soft);
  }
</style>
