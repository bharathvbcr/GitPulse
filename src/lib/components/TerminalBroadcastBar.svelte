<script lang="ts">
  import { Check, CornerDownLeft, OctagonX, Radio, Send, X } from "@lucide/svelte";
  import { isImeComposition } from "../keyboard/imeGuard";
  import {
    formatBroadcastFeedback,
    type BroadcastDispatchResult,
    type BroadcastFeedback,
    type BroadcastPaneTarget,
    type BroadcastSignal,
    type BroadcastState,
  } from "../terminal/broadcastInput";

  let {
    state: broadcastState,
    onTogglePane,
    onSelectAllVisible,
    onClearAllVisible,
    onDispatchText,
    onDispatchSignal,
    onClose,
    initialFeedback = null,
  }: {
    state: BroadcastState;
    onTogglePane: (paneId: string) => void;
    onSelectAllVisible: () => void;
    onClearAllVisible: () => void;
    onDispatchText: (text: string, sendNewline: boolean) => BroadcastDispatchResult;
    onDispatchSignal: (signal: BroadcastSignal) => BroadcastDispatchResult;
    onClose: () => void;
    /** Optional initial feedback (used by tests/harnesses to verify alert rendering). */
    initialFeedback?: BroadcastFeedback | null;
  } = $props();

  let draft = $state("");
  let sendNewline = $state(true);
  let feedback = $state<BroadcastFeedback | null>(null);
  let inputEl = $state<HTMLTextAreaElement | undefined>(undefined);

  const activeFeedback = $derived(feedback ?? initialFeedback);
  const selectedCount = $derived(broadcastState.dispatchTargetIds.length);
  const visibleCount = $derived(broadcastState.visibleTerminalIds.length);
  const hiddenCount = $derived(broadcastState.hiddenTerminalIds.length);
  const canDispatch = $derived(!broadcastState.pausedForZoom && selectedCount > 0);
  const canSendDraft = $derived(canDispatch && draft.length > 0);
  const allVisibleSelected = $derived(visibleCount > 0 && selectedCount === visibleCount);

  export function focusInput() {
    inputEl?.focus();
  }

  function submitDraft() {
    if (!canSendDraft) return;
    const result = onDispatchText(draft, sendNewline);
    feedback = formatBroadcastFeedback(result);
    if (result.failures.length === 0) {
      draft = "";
    }
  }

  function sendSignal(signal: BroadcastSignal) {
    if (!canDispatch) return;
    const result = onDispatchSignal(signal);
    feedback = formatBroadcastFeedback(result);
  }

  function handleKeydown(event: KeyboardEvent) {
    if (isImeComposition(event)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
      return;
    }
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      event.stopPropagation();
      submitDraft();
    }
  }

  function launcherTag(pane: BroadcastPaneTarget): string | null {
    return pane.launcher === "shell" ? null : pane.launcher;
  }
</script>

<div
  class="bg-surface border border-border rounded-lg px-2.5 py-2 flex flex-col gap-1.5 text-micro"
  role="region"
  aria-label="Broadcast input"
>
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-1.5 min-w-0 flex-wrap">
      <span
        class="inline-flex items-center gap-1 font-semibold {broadcastState.pausedForZoom ? 'text-warn' : 'text-accent'}"
        data-testid="terminal-broadcast-status"
      >
        <Radio size={12} class="shrink-0" />
        {#if broadcastState.pausedForZoom}
          <span>Broadcast paused while zoomed</span>
        {:else}
          <span>Broadcast to {selectedCount} of {visibleCount} visible</span>
        {/if}
      </span>

      <div class="flex items-center gap-1 flex-wrap" role="group" aria-label="Broadcast target panes">
        {#each broadcastState.panes as pane (pane.id)}
          {@const tag = launcherTag(pane)}
          {#if pane.visible}
            <button
              type="button"
              class="gp-btn px-1.5! py-0.5! text-micro! inline-flex items-center gap-1 {pane.selected ? 'bg-accent/15 border-accent/65 text-textPrimary font-medium' : 'text-textMuted'}"
              data-size="sm"
              data-testid="terminal-broadcast-target"
              data-pane-id={pane.id}
              aria-pressed={pane.selected}
              disabled={broadcastState.pausedForZoom}
              title={broadcastState.pausedForZoom
                ? `${pane.label} — unzoom to broadcast across multiple panes`
                : pane.selected
                  ? `Exclude ${pane.label} from broadcast`
                  : `Include ${pane.label} in broadcast`}
              onclick={() => {
                feedback = null;
                onTogglePane(pane.id);
              }}
            >
              {#if pane.selected}
                <Check size={10} class="shrink-0 text-accent" />
              {/if}
              {#if pane.slot}
                <span class="tabular-nums text-textMuted">{pane.slot}</span>
              {/if}
              <span class="truncate max-w-28">{pane.label}</span>
              {#if tag}
                <span class="text-textMuted">({tag})</span>
              {/if}
            </button>
          {:else}
            <button
              type="button"
              class="gp-btn px-1.5! py-0.5! text-micro! inline-flex items-center gap-1 text-textMuted opacity-55"
              data-size="sm"
              data-testid="terminal-broadcast-target-hidden"
              data-pane-id={pane.id}
              data-hidden="true"
              disabled
              aria-disabled="true"
              title={`${pane.label} is hidden while zoomed and excluded from broadcast`}
            >
              <span class="truncate max-w-28 line-through">{pane.label}</span>
              <span>hidden</span>
            </button>
          {/if}
        {/each}
      </div>

      {#if !broadcastState.pausedForZoom && visibleCount > 1}
        <button
          type="button"
          class="gp-btn px-1.5! py-0.5! text-micro! text-textMuted"
          data-size="sm"
          data-testid="terminal-broadcast-select-toggle"
          onclick={() => {
            feedback = null;
            if (allVisibleSelected) onClearAllVisible();
            else onSelectAllVisible();
          }}
        >
          {allVisibleSelected ? "None" : "All"}
        </button>
      {/if}
    </div>

    <div class="flex items-center gap-1 shrink-0">
      {#if hiddenCount > 0}
        <span class="text-textMuted tabular-nums" data-testid="terminal-broadcast-hidden-count">
          {hiddenCount} hidden
        </span>
      {/if}
      <button
        type="button"
        class="gp-btn px-1.5! py-0.5! text-micro! text-textMuted inline-flex items-center gap-1"
        data-size="sm"
        data-testid="terminal-broadcast-close"
        onclick={onClose}
      >
        <X size={11} class="shrink-0" />
        <span>Turn off</span>
      </button>
    </div>
  </div>

  <div class="flex items-center gap-1.5">
    <textarea
      bind:this={inputEl}
      bind:value={draft}
      rows={1}
      class="gp-field-multi flex-1 min-w-0 font-mono text-micro py-1 px-2 resize-none leading-snug max-h-20"
      data-testid="terminal-broadcast-input"
      aria-label="Broadcast command input"
      placeholder={broadcastState.pausedForZoom
        ? "Unzoom to broadcast to multiple visible panes"
        : selectedCount === 0
          ? "Select at least one visible pane above"
          : `Type or paste command for ${selectedCount} ${selectedCount === 1 ? "pane" : "panes"} (Enter to send, Shift+Enter for newline)`}
      disabled={!canDispatch}
      onkeydown={handleKeydown}
      oninput={() => {
        if (feedback) feedback = null;
      }}
    ></textarea>

    <button
      type="button"
      class="gp-btn px-1.5! py-1! text-micro! inline-flex items-center gap-1 shrink-0 {sendNewline ? 'bg-accent/15 border-accent/65 text-accent font-medium' : 'text-textMuted'}"
      data-size="sm"
      data-testid="terminal-broadcast-newline-toggle"
      aria-pressed={sendNewline}
      title={sendNewline ? "Append Enter after sending text" : "Send text only without pressing Enter"}
      onclick={() => (sendNewline = !sendNewline)}
    >
      <CornerDownLeft size={11} class="shrink-0" />
      <span>Enter</span>
    </button>

    <button
      type="button"
      class="gp-btn px-2! py-1! text-micro! inline-flex items-center gap-1 shrink-0"
      data-size="sm"
      data-tone="accent"
      data-testid="terminal-broadcast-send"
      disabled={!canSendDraft}
      onclick={submitDraft}
    >
      <Send size={11} class="shrink-0" />
      <span>Send</span>
    </button>

    <button
      type="button"
      class="gp-btn px-1.5! py-1! text-micro! inline-flex items-center gap-1 shrink-0 text-textMuted"
      data-size="sm"
      data-testid="terminal-broadcast-enter"
      disabled={!canDispatch}
      title="Send Enter to selected visible panes"
      onclick={() => sendSignal("enter")}
    >
      <CornerDownLeft size={11} class="shrink-0" />
    </button>

    <button
      type="button"
      class="gp-btn px-1.5! py-1! text-micro! inline-flex items-center gap-1 shrink-0 text-danger border-danger/65"
      data-size="sm"
      data-testid="terminal-broadcast-ctrl-c"
      disabled={!canDispatch}
      title="Send Ctrl+C (interrupt) to selected visible panes"
      onclick={() => sendSignal("ctrl-c")}
    >
      <OctagonX size={11} class="shrink-0" />
      <span>Ctrl+C</span>
    </button>
  </div>

  {#if activeFeedback}
    <div
      class="gp-notice text-micro py-1 px-2"
      data-tone={activeFeedback.tone}
      role="alert"
      data-testid="terminal-broadcast-feedback"
    >
      {activeFeedback.message}
    </div>
  {/if}
</div>
