<script lang="ts">
  /**
   * One permission request, answered in place. What the agent wants to run is
   * shown in full before the answer: the command, the URL, or for an edit
   * the change itself (built from the request's own input). The host echoes
   * that same input back when allowed, so what is shown is what runs.
   *
   * Answers are buttons only, with no single-key shortcut: a reader who lands
   * on the card and starts typing must never allow a command by accident.
   * The card can take focus (the composer's "Review" moves it here) so a
   * screen reader starts at the request, but focus alone answers nothing.
   */
  import { onDestroy, tick } from "svelte";
  import { ShieldQuestion, Check, X, Copy, LoaderCircle, Pencil } from "@lucide/svelte";
  import type { MaviModeId } from "../../mavi/client";
  import type { ToolItem } from "../../mavi/types";
  import { hunksFromInput } from "../../mavi/changes";
  import { describeTool, isEditTool } from "../../mavi/rows";
  import { buildToolPreview, modeHintForApproval } from "../../mavi/toolPreviews";
  import { createCopyFlash } from "../../desktop/clipboard";
  import { hostPlatform } from "../../stores/platformStore";
  import { KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import MaviHunks from "./MaviHunks.svelte";

  let {
    tool,
    root,
    onAnswer,
    compact = false,
    bypass = false,
    mode = null,
    remote = false,
    onSwitchMode,
  }: {
    tool: ToolItem;
    root: string | null;
    onAnswer: (decision: "allow" | "deny", message?: string) => Promise<void>;
    compact?: boolean;
    /** The thread runs in Bypass, so this request came from a check Bypass does not switch off. */
    bypass?: boolean;
    /** Current thread permission mode (e.g. "ask", "edit", or wire "default"). */
    mode?: MaviModeId | string | null;
    /** The thread runs over ssh: target mode hints stay within `MAVI_SSH_MODES`. */
    remote?: boolean;
    /** Switches the thread's permission mode through `maviClient.setMode`. */
    onSwitchMode?: (mode: MaviModeId) => Promise<void>;
  } = $props();

  let busy = $state(false);
  let switchingMode = $state(false);
  let pendingDecision = $state<"allow" | "deny" | null>(null);
  let denying = $state(false);
  let note = $state("");
  let error = $state<string | null>(null);
  let copied = $state(false);
  let copiedField = $state<string | null>(null);
  let denyNoteEl: HTMLTextAreaElement | undefined = $state();
  const commandCopy = createCopyFlash((value) => (copied = value), 1600);
  const fieldCopy = createCopyFlash((value) => {
    if (!value) copiedField = null;
  }, 1600);

  onDestroy(() => {
    commandCopy.dispose();
    fieldCopy.dispose();
  });

  let hunks = $derived(isEditTool(tool.name) ? hunksFromInput(tool) : []);
  let subject = $derived(describeTool(tool, root));
  let command = $derived(tool.name === "Bash" && typeof tool.input.command === "string" ? tool.input.command : null);
  let why = $derived(
    tool.name === "Bash" && typeof tool.input.description === "string" ? tool.input.description : null,
  );
  let preview = $derived(!command && !isEditTool(tool.name) ? buildToolPreview(tool, root) : null);
  let modeHint = $derived(onSwitchMode ? modeHintForApproval(tool, mode, remote) : null);

  async function answer(decision: "allow" | "deny") {
    if (busy) return;
    busy = true;
    pendingDecision = decision;
    error = null;
    try {
      await onAnswer(decision, decision === "deny" ? note : undefined);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
      pendingDecision = null;
    }
  }

  async function switchMode() {
    if (!modeHint || !onSwitchMode || busy || switchingMode) return;
    switchingMode = true;
    error = null;
    try {
      await onSwitchMode(modeHint.id);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      switchingMode = false;
    }
  }

  async function copyCommand() {
    if (!command) return;
    await commandCopy.copy(command);
  }

  async function copyFieldValue(key: string, value: string) {
    const ok = await fieldCopy.copy(value);
    if (ok) copiedField = key;
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || busy) return;
    if (event.key === "Escape" && denying) {
      event.preventDefault();
      event.stopPropagation();
      denying = false;
      return;
    }
    const mod = event.metaKey || event.ctrlKey;
    if (!mod || event.altKey || event.shiftKey) return;
    if (event.key === "Enter") {
      event.preventDefault();
      event.stopPropagation();
      void answer(denying ? "deny" : "allow");
      return;
    }
    if (event.key === "Backspace" || event.key === "Delete") {
      event.preventDefault();
      event.stopPropagation();
      if (!denying) {
        denying = true;
        void tick().then(() => denyNoteEl?.focus());
      } else {
        void answer("deny");
      }
    }
  }

  /** The keymap's `mavi.approve` / `mavi.deny` actions, answered as the buttons would. */
  function onKeymapAction(rawEvent: Event) {
    if (busy || rawEvent.defaultPrevented) return;
    const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
    if (action === "mavi.approve") {
      rawEvent.preventDefault();
      void answer(denying ? "deny" : "allow");
    } else if (action === "mavi.deny") {
      rawEvent.preventDefault();
      if (!denying) {
        denying = true;
        void tick().then(() => denyNoteEl?.focus());
      } else {
        void answer("deny");
      }
    }
  }

  // Only registers the listener: the handler runs on events, outside this
  // effect, so the state it reads and writes is never tracked here.
  $effect(() => {
    if (typeof window === "undefined") return;
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
  });
</script>

<!-- Justified: Cmd/Ctrl+Enter, Cmd/Ctrl+Backspace and Escape on the card are
     shortcuts for its Allow / Deny buttons, which stay the keyboard route; the
     card takes focus only programmatically (tabindex -1, the composer's Review). -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<section
  class="mavi-approval gp-card overflow-hidden"
  aria-label="Permission request: {tool.name}"
  data-request={tool.approval?.requestId}
  tabindex="-1"
  onkeydown={handleKeydown}
>
  <header class="mavi-approval-head flex items-center gap-2 bg-warn/10 text-xs">
    <ShieldQuestion size={14} class="text-warn shrink-0" aria-hidden="true" />
    <span class="font-medium text-textPrimary truncate">
      {tool.name === "Bash" ? "Run a command?" : isEditTool(tool.name) ? `${tool.name === "Write" ? "Write" : "Edit"} ${subject}?` : `Use ${tool.name}?`}
    </span>
    {#if tool.parentId}
      <span class="gp-chip shrink-0" data-tone="warn" title="Asked by a subagent the agent started">Subagent</span>
    {/if}
    {#if tool.approval?.reason && tool.approval.reason !== subject}
      <span class="text-meta text-textMuted truncate ml-auto">{tool.approval.reason}</span>
    {/if}
  </header>

  <div class="mavi-approval-body">
    {#if bypass && tool.name !== "AskUserQuestion"}
      <p class="text-meta text-textMuted mb-2" data-bypass-note>
        This thread is in Bypass, and Claude Code still asked: some of its own safety checks stay on in Bypass. Read it before you allow it.
      </p>
    {/if}
    {#if tool.approval?.hiddenBytes !== undefined}
      <p class="text-meta text-warn">
        This request's input ({tool.approval.hiddenBytes.toLocaleString()} bytes) was too large to show safely. Allowing runs it exactly as the agent sent it; deny it if you can't tell what it does.
      </p>
    {:else if command}
      {#if why}<p class="text-meta text-textMuted mb-2">{why}</p>{/if}
      <div class="relative">
        <pre class="mavi-command mavi-command-bash font-mono text-meta select-text">{command}</pre>
        <span class="mavi-copy-anchor">
          <button
            type="button"
            class="gp-icon-btn bg-surface/90"
            data-size="sm"
            aria-label={copied ? "Copied command" : "Copy command"}
            title={copied ? "Copied" : "Copy command"}
            onclick={copyCommand}
          >
            {#if copied}
              <Check size={12} class="text-ok" aria-hidden="true" />
            {:else}
              <Copy size={12} aria-hidden="true" />
            {/if}
          </button>
        </span>
      </div>
    {:else if hunks.length}
      <div class="mavi-proposed" class:mavi-proposed-compact={compact}>
        <MaviHunks {hunks} numbered={false} maxLines={compact ? 40 : 200} />
      </div>
    {:else if preview}
      <div class="mavi-preview" data-testid="mavi-tool-preview">
        {#if preview.fields.length > 0}
          <dl class="mavi-preview-list">
            {#each preview.fields as field, idx (`${field.label}:${idx}`)}
              {@const fieldKey = `${field.label}:${idx}`}
              {@const isCopied = copiedField === fieldKey}
              {@const noun = field.copyLabel ?? field.label.toLowerCase()}
              <div class="mavi-preview-row">
                <dt class="mavi-preview-label text-micro text-textMuted">{field.label}</dt>
                <dd class="mavi-preview-val-wrap min-w-0 flex items-start gap-1.5">
                  <span
                    class="mavi-preview-value text-meta text-textPrimary select-text min-w-0 flex-1"
                    class:font-mono={field.mono}
                    class:whitespace-pre-wrap={field.multiline}
                  >{field.value}</span>
                  {#if field.copyValue}
                    <button
                      type="button"
                      class="gp-icon-btn shrink-0"
                      data-size="sm"
                      data-testid="mavi-preview-copy"
                      aria-label={isCopied ? `Copied ${noun}` : `Copy ${noun}`}
                      title={isCopied ? "Copied" : `Copy ${noun}`}
                      onclick={() => void copyFieldValue(fieldKey, field.copyValue!)}
                    >
                      {#if isCopied}
                        <Check size={12} class="text-ok" aria-hidden="true" />
                      {:else}
                        <Copy size={12} aria-hidden="true" />
                      {/if}
                    </button>
                  {/if}
                </dd>
              </div>
            {/each}
          </dl>
        {:else}
          <p class="text-meta text-textMuted">No parameters provided.</p>
        {/if}
        <details class="mavi-raw-json mt-2" data-testid="mavi-raw-json">
          <summary class="text-micro text-textMuted cursor-pointer select-none">Raw JSON</summary>
          <pre class="mavi-command font-mono text-meta select-text mt-1.5">{preview.rawJson}</pre>
        </details>
      </div>
    {/if}

    {#if denying}
      <label class="block mt-3">
        <span class="gp-label">Tell the agent why (optional)</span>
        <textarea
          bind:this={denyNoteEl}
          class="gp-field gp-field-multi w-full mt-1.5"
          rows="2"
          bind:value={note}
          placeholder="Not that file; edit the test instead"
        ></textarea>
      </label>
    {/if}

    <footer class="flex flex-wrap items-center gap-2 mt-3.5">
      {#if denying}
        <button class="gp-btn" data-variant="danger" disabled={busy} onclick={() => answer("deny")} title="Confirm deny ({shortcutTextLabel('⌘⌫', $hostPlatform.os)})">
          {#if busy && pendingDecision === "deny"}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
          {:else}
            <X size={12} aria-hidden="true" />
          {/if}
          Deny
          <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘⌫", $hostPlatform.os)}</span>
        </button>
        <button class="gp-btn" data-variant="ghost" disabled={busy} onclick={() => (denying = false)}>Back</button>
      {:else}
        <button class="gp-btn" data-variant="primary" disabled={busy} onclick={() => answer("allow")} title="Allow ({shortcutTextLabel('⌘↵', $hostPlatform.os)})">
          {#if busy && pendingDecision === "allow"}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
          {:else}
            <Check size={12} aria-hidden="true" />
          {/if}
          Allow
          <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘↵", $hostPlatform.os)}</span>
        </button>
        <button class="gp-btn" disabled={busy} onclick={() => { denying = true; void tick().then(() => denyNoteEl?.focus()); }} title="Deny ({shortcutTextLabel('⌘⌫', $hostPlatform.os)})">
          Deny
          <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘⌫", $hostPlatform.os)}</span>
        </button>
        {#if modeHint}
          <button
            type="button"
            class="gp-btn ml-auto"
            data-variant="ghost"
            data-size="sm"
            disabled={busy || switchingMode}
            data-testid="mavi-switch-mode-btn"
            title="Switch thread mode to {modeHint.label} so future edits run without asking"
            onclick={() => void switchMode()}
          >
            {#if switchingMode}
              <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
            {:else}
              <Pencil size={12} aria-hidden="true" />
            {/if}
            Switch to {modeHint.label}
          </button>
        {/if}
      {/if}
      {#if error}<span class="text-meta text-danger" role="alert">{error}</span>{/if}
    </footer>
  </div>
</section>

<style>
  .mavi-approval {
    border-color: rgb(var(--c-warn) / 0.65);
  }
  .mavi-approval:focus {
    outline: 2px solid rgb(var(--c-accent));
    outline-offset: 2px;
  }
  .mavi-approval-head {
    padding: 10px 16px;
    border-bottom: 1px solid rgb(var(--c-warn) / 0.35);
  }
  .mavi-approval-body {
    padding: 14px 16px;
  }
  .mavi-command {
    padding: 8px 10px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
    border: 1px solid var(--gp-edge);
    white-space: pre-wrap;
    word-break: break-all;
    max-height: 14rem;
    overflow: auto;
  }
  .mavi-command-bash {
    padding-right: 36px;
  }
  .mavi-copy-anchor {
    position: absolute;
    top: 4px;
    right: 4px;
  }
  .mavi-proposed {
    max-height: 22rem;
    overflow: auto;
  }
  .mavi-proposed-compact {
    max-height: 9rem;
  }
  .mavi-preview-list {
    margin: 0;
    padding: 8px 10px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
    border: 1px solid var(--gp-edge);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .mavi-preview-row {
    display: grid;
    grid-template-columns: minmax(5.5rem, auto) minmax(0, 1fr);
    gap: 4px 10px;
    align-items: start;
  }
  .mavi-preview-label {
    padding-top: 2px;
    white-space: nowrap;
  }
  .mavi-preview-val-wrap {
    margin: 0;
  }
  .mavi-preview-value {
    word-break: break-word;
    overflow-wrap: anywhere;
  }
  .mavi-raw-json summary {
    list-style-position: inside;
  }
</style>
