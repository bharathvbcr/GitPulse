<script lang="ts">
  /**
   * The prompt box under an agent terminal (see `terminal/agentComposer.ts`).
   *
   * A fixed height, scrolling inside: a box that grew with its text would
   * shrink the terminal above it on every new line, and each refit is a resize
   * signal the agent redraws for.
   */
  import { Send } from "@lucide/svelte";
  import { composerKeyAction, composerLabel, composerProblem, type ComposerOutcome } from "../terminal/agentComposer";

  let {
    agentLabel,
    disabled = false,
    hold = null,
    submit,
    onClaimFocus,
    onLeave,
  }: {
    /** The agent's display name ("Claude"), for the field's label. */
    agentLabel: string;
    /** The session has ended or is not ready for input. */
    disabled?: boolean;
    /**
     * Why Send waits (`composerHold`): the agent is asking a question in the
     * terminal. The text stays editable; only sending is held.
     */
    hold?: string | null;
    submit: (text: string) => Promise<ComposerOutcome>;
    /** Claim focus ownership in the terminal focus arbiter before pane activation bubbles. */
    onClaimFocus?: () => void;
    /** Escape: hand focus back to the terminal. */
    onLeave?: () => void;
  } = $props();

  let text = $state("");
  let sending = $state(false);
  let note = $state<{ tone: "error" | "warn"; text: string } | null>(null);
  let field: HTMLTextAreaElement | undefined = $state();

  const label = $derived(composerLabel(agentLabel));
  const blocked = $derived(composerProblem(text) !== null);

  export function focus() {
    if (!disabled) onClaimFocus?.();
    field?.focus();
  }

  function claimFocus() {
    if (!disabled) onClaimFocus?.();
  }

  async function send() {
    if (sending || disabled) return;
    if (hold) {
      note = { tone: "warn", text: hold };
      return;
    }
    const problem = composerProblem(text);
    if (problem) {
      note = { tone: "error", text: problem };
      return;
    }
    const sent = text;
    sending = true;
    note = null;
    try {
      const outcome = await submit(sent);
      if (outcome.ok || outcome.inserted) {
        // Gone to the session: sending it again would type it twice. An edit
        // made while it was on its way is a new prompt, so it stays.
        if (text === sent) text = "";
      }
      if (!outcome.ok) note = { tone: outcome.inserted ? "warn" : "error", text: outcome.reason };
    } finally {
      sending = false;
    }
  }

  function onKeydown(event: KeyboardEvent) {
    const action = composerKeyAction(event);
    if (action === "send") {
      event.preventDefault();
      void send();
    } else if (action === "leave") {
      event.preventDefault();
      onLeave?.();
    }
  }
</script>

<div class="shrink-0 px-2 pb-2 flex flex-col gap-1" data-testid="agent-composer">
  <div class="flex items-end gap-1.5">
    <textarea
      bind:this={field}
      bind:value={text}
      rows="3"
      class="gp-field-multi flex-1 min-w-0 text-xs font-mono resize-none leading-snug"
      aria-label={label}
      placeholder={`${label}. Return sends, Shift+Return adds a line, Escape goes back to the session.`}
      spellcheck="true"
      {disabled}
      data-testid="agent-composer-input"
      onpointerdown={claimFocus}
      onfocusin={claimFocus}
      oninput={() => { if (note?.tone === "error") note = null; }}
      onkeydown={onKeydown}
    ></textarea>
    <button
      type="button"
      class="gp-btn shrink-0 flex items-center gap-1"
      data-size="sm"
      data-testid="agent-composer-send"
      title="Send to {agentLabel} (Return)"
      disabled={disabled || sending || blocked || !!hold}
      onpointerdown={claimFocus}
      onfocusin={claimFocus}
      onclick={() => void send()}
    >
      <Send size={12} aria-hidden="true" />
      <span>Send</span>
    </button>
  </div>
  {#if hold && !note}
    <p class="text-micro text-warn" role="status" data-testid="agent-composer-hold">{hold}</p>
  {/if}
  {#if note}
    <p
      class="text-micro {note.tone === 'error' ? 'text-danger' : 'text-warn'}"
      role="status"
      data-testid="agent-composer-note"
    >{note.text}</p>
  {/if}
</div>
