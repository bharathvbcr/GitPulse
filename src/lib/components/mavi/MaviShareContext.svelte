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
  import type { TranscriptRange } from "../../mavi/types";

  const uid = $props.id();

  let { targetKey, disabledReason = null }: { targetKey: string; disabledReason?: string | null } = $props();

  let open = $state(false);
  let busy = $state<string | null>(null);
  let rangeFor = $state<string | null>(null);
  let fromTurnInput = $state("");
  let toTurnInput = $state("");
  let triggerEl: HTMLButtonElement | undefined = $state();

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

  function parseTurn(value: string): number | undefined {
    const trimmed = value.trim();
    if (!trimmed) return undefined;
    const n = Number.parseInt(trimmed, 10);
    return Number.isFinite(n) && n >= 0 ? n : undefined;
  }

  function toggleRange(key: string) {
    if (rangeFor === key) {
      rangeFor = null;
      return;
    }
    rangeFor = key;
    fromTurnInput = "";
    toTurnInput = "";
  }

  async function share(record: ThreadRecord, kind: SharedContextKind, range?: TranscriptRange) {
    if (busy) return;
    busy = record.key;
    try {
      const result = await maviStore.shareContext(record.key, targetKey, kind, range);
      if (!result.ok) {
        toastStore.warning(result.reason);
        return;
      }
      rangeFor = null;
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
        {#if sources.length === 0}
          <p class="text-meta text-textMuted py-2">No other thread to share from. Start or open another thread first.</p>
        {:else}
          <ul class="flex flex-col gap-1 max-h-80 overflow-y-auto">
            {#each sources as { record, inPane } (record.key)}
              <li class="mavi-share-row rounded-lg flex flex-col gap-1.5">
                <div class="flex items-center gap-1.5 min-w-0">
                  <span class="text-xs text-textPrimary truncate min-w-0 flex-1" title={record.title}>{record.title}</span>
                  {#if inPane}<span class="gp-chip shrink-0" data-tone="accent">In a pane</span>{/if}
                  {#if pending.has(record.key)}<span class="gp-chip shrink-0" data-tone="neutral">Added</span>{/if}
                </div>
                <span class="text-micro text-textMuted truncate">{targetLabel(record.target)} · {STATUS_LABEL[maviStore.status(record)]}</span>
                <div class="flex flex-wrap items-center gap-1.5">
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
                    disabled={busy !== null}
                    title="Share the opening prompt and most recent turns"
                    onclick={() => void share(record, "transcript")}
                  >
                    {busy === record.key ? "Reading…" : "Recent turns"}
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    disabled={busy !== null}
                    aria-expanded={rangeFor === record.key}
                    data-testid="mavi-share-range-toggle"
                    onclick={() => toggleRange(record.key)}
                  >
                    Turn range
                  </button>
                </div>
                {#if rangeFor === record.key}
                  <div class="mavi-share-range flex items-center gap-1.5 pt-1" data-testid="mavi-share-range-form">
                    <label class="flex items-center gap-1 text-micro text-textMuted">
                      <span>From</span>
                      <input
                        type="number"
                        min="0"
                        class="mavi-turn-input text-xs text-textPrimary"
                        placeholder="1"
                        aria-label="Start turn"
                        bind:value={fromTurnInput}
                      />
                    </label>
                    <label class="flex items-center gap-1 text-micro text-textMuted">
                      <span>To</span>
                      <input
                        type="number"
                        min="0"
                        class="mavi-turn-input text-xs text-textPrimary"
                        placeholder="last"
                        aria-label="End turn"
                        bind:value={toTurnInput}
                      />
                    </label>
                    <button
                      type="button"
                      class="gp-btn ml-auto"
                      data-variant="secondary"
                      data-size="sm"
                      disabled={busy !== null}
                      onclick={() =>
                        void share(record, "transcript", {
                          fromTurn: parseTurn(fromTurnInput),
                          toTurn: parseTurn(toTurnInput),
                        })}
                    >
                      Share range
                    </button>
                  </div>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .mavi-share-row {
    padding: 8px 10px;
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-turn-input {
    width: 3.5rem;
    padding: 2px 6px;
    border-radius: var(--gp-r-sm);
    border: 1px solid var(--gp-edge);
    background: rgb(var(--c-bg) / 0.85);
  }
</style>
