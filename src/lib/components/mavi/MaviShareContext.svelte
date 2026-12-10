<script lang="ts">
  /**
   * The pane header's "Share context" menu: pick another thread, and its work
   * summary or its conversation waits beside this thread's composer, to go
   * with the next message. Threads shown in other panes are listed first.
   * Nothing is sent from here; the reader still reads and sends the message.
   */
  import { Share2 } from "@lucide/svelte";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";
  import { toastStore } from "../../stores/toastStore";
  import { maviStore } from "../../mavi/store.svelte";
  import { STATUS_LABEL, targetLabel, type ThreadRecord } from "../../mavi/threads";
  import type { SharedContextKind } from "../../mavi/sharedContext";

  const uid = $props.id();

  let { targetKey, disabledReason = null }: { targetKey: string; disabledReason?: string | null } = $props();

  let open = $state(false);
  let busy = $state<string | null>(null);
  let mode = $state<SharedContextKind>("transcript");
  let triggerEl: HTMLButtonElement | undefined = $state();

  function unavailableReason(record: ThreadRecord, kind: SharedContextKind): string | null {
    if (kind === "summary") {
      return record.workSummary?.text.trim() ? null : "No work summary saved for this thread yet.";
    }
    return record.sessionId || record.conversationId ? null : "No saved transcript exists for this thread yet.";
  }

  const dismissal: PopoverOptions = $derived({
    anchor: { kind: "element", element: triggerEl, gap: 6, align: "end" },
    inset: 8,
    dismiss: {
      inside: `[data-mavi-share="${uid}"]`,
      escape: "capture",
      resize: true,
    },
    onDismiss: (reason) => {
      open = false;
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });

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
      restoreFocusTo(triggerEl);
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

  {#if open}
    <div
      use:portal={"body"}
      use:popover={dismissal}
      in:popupEnter
      out:popoverExit
      data-mavi-share={uid}
      data-testid="mavi-share-context-menu"
      class="fixed gp-menu w-80"
      style:z-index={LAYERS.MENU}
      role="dialog"
      aria-label="Share context from another thread"
    >
      <div class="p-2.5 flex flex-col gap-2">
        <div class="flex flex-col gap-0.5">
          <span class="text-xs font-semibold text-textPrimary">Share context</span>
          <span class="text-meta text-textMuted">Goes with this thread's next message, ahead of what you write. You can read or remove it before sending.</span>
        </div>
        <div
          class="mavi-share-mode flex items-center gap-1 p-0.5 rounded-lg"
          role="radiogroup"
          aria-label="Context mode"
          data-testid="mavi-share-mode-toggle"
        >
          <button
            type="button"
            role="radio"
            aria-checked={mode === "transcript"}
            class="mavi-share-mode-btn flex-1 text-micro font-medium rounded-md py-1 px-2"
            data-active={mode === "transcript" ? "true" : "false"}
            data-testid="mavi-share-mode-transcript"
            onclick={() => (mode = "transcript")}
          >
            Recent turns
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={mode === "summary"}
            class="mavi-share-mode-btn flex-1 text-micro font-medium rounded-md py-1 px-2"
            data-active={mode === "summary" ? "true" : "false"}
            data-testid="mavi-share-mode-summary"
            onclick={() => (mode = "summary")}
          >
            Work summary
          </button>
        </div>
        {#if sources.length === 0}
          <p class="text-meta text-textMuted py-2">No other thread to share from. Start or open another thread first.</p>
        {:else}
          <ul class="flex flex-col gap-1 max-h-80 overflow-y-auto">
            {#each sources as { record, inPane } (record.key)}
              {@const disabledTip = unavailableReason(record, mode)}
              <li class="mavi-share-row rounded-lg flex flex-col gap-1.5">
                <div class="flex items-center gap-1.5 min-w-0">
                  <span class="text-xs text-textPrimary truncate min-w-0 flex-1" title={record.title}>{record.title}</span>
                  {#if inPane}<span class="gp-chip shrink-0" data-tone="accent">In a pane</span>{/if}
                  {#if pending.has(record.key)}<span class="gp-chip shrink-0" data-tone="neutral">Added</span>{/if}
                </div>
                <span class="text-micro text-textMuted truncate">{targetLabel(record.target)} · {STATUS_LABEL[maviStore.status(record)]}</span>
                <div class="flex items-center gap-1.5 min-w-0">
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-variant="secondary"
                    data-size="sm"
                    disabled={busy !== null || disabledTip !== null}
                    title={disabledTip ?? (mode === "summary" ? `Share work summary from ${record.title}` : `Share recent turns from ${record.title}`)}
                    data-testid="mavi-share-action-btn"
                    onclick={() => void share(record, mode)}
                  >
                    {#if busy === record.key}
                      Reading…
                    {:else if mode === "summary"}
                      Work summary
                    {:else}
                      Recent turns
                    {/if}
                  </button>
                  {#if disabledTip}
                    <span class="text-micro text-textMuted truncate" title={disabledTip}>{disabledTip}</span>
                  {/if}
                </div>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .mavi-share-mode {
    background: rgb(var(--c-surface) / 0.7);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-share-mode-btn {
    color: rgb(var(--c-text-muted));
    transition: color var(--gp-dur-fast) var(--gp-ease-effect), background-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-share-mode-btn[data-active="true"] {
    color: rgb(var(--c-text));
    background: rgb(var(--c-surface-hover) / 0.9);
  }
  .mavi-share-row {
    padding: 8px 10px;
    border: 1px solid var(--gp-edge-soft);
  }
</style>
