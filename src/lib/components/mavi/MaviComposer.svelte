<script lang="ts">
  /**
   * Writes the next turn. Supports Enter-to-send (Shift+Enter for new line) or
   * Cmd/Ctrl+Enter-to-send (Enter for new line), plus `/`, `@`, and `&`
   * trigger menus above the composer. While a turn runs, what is sent waits
   * in a visible queue (removable) and goes as one turn when the agent is
   * free; nothing is pasted into a busy agent. Stop interrupts the turn; Esc
   * closes an open trigger menu first, or stops when the composer is empty.
   *
   * The text is the thread's draft, held by the store, so switching threads
   * neither carries it to another thread nor loses it.
   */
  import { tick } from "svelte";
  import { ArrowUp, Paperclip, Square, X, ShieldAlert } from "@lucide/svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { isTauri } from "../../platform";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import type { MaviModeId } from "../../mavi/client";
  import type { MaviAttachmentDraft } from "../../mavi/types";
  import type { AgentModelOption, SlashCommandItem } from "../../mavi/composerTriggers";
  import { createComposerDropzone, createComposerInput } from "../../mavi/composerInput.svelte";
  import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
  import MaviModePicker from "./MaviModePicker.svelte";
  import MaviTriggerMenu from "./MaviTriggerMenu.svelte";

  let {
    disabled = false,
    working,
    queue,
    queuedAttachments = [],
    pendingApprovals,
    draft = "",
    attachments = [],
    dropActive = false,
    onDraft,
    onAttachmentsChange,
    onPickFiles,
    onDropPaths,
    onDropFiles,
    mode = "ask",
    remote = false,
    onChangeMode,
    placeholder = "Ask for a change… / commands · @ files · & agents",
    sendKey = "enter",
    textSize = "md",
    repoPath = null,
    touchedFiles = [],
    pendingHandoff = null,
    onSend,
    onStop,
    onUnqueue,
    onReviewApproval,
    onSlashAction,
    onPickAgentModel,
    onConfirmHandoff,
    onDismissHandoff,
  }: {
    disabled?: boolean;
    working: boolean;
    queue: readonly string[];
    queuedAttachments?: readonly (readonly MaviAttachmentDraft[])[];
    /** Open requests not on screen now; the bar points at them. */
    pendingApprovals: number;
    draft?: string;
    attachments?: readonly MaviAttachmentDraft[];
    dropActive?: boolean;
    onDraft?: (text: string) => void;
    onAttachmentsChange?: (next: MaviAttachmentDraft[]) => void;
    onPickFiles?: () => Promise<void>;
    onDropPaths?: (paths: readonly string[]) => Promise<void>;
    onDropFiles?: (files: FileList | readonly File[]) => Promise<void>;
    mode?: MaviModeId;
    /** The thread runs over ssh, so the mode pill offers only the remote modes. */
    remote?: boolean;
    onChangeMode?: (mode: MaviModeId, acknowledged: boolean) => Promise<void>;
    placeholder?: string;
    sendKey?: "enter" | "mod_enter";
    textSize?: "sm" | "md" | "lg";
    repoPath?: string | null;
    touchedFiles?: readonly string[];
    pendingHandoff?: { agent: "claude" | "agy"; model: string | null } | null;
    onSend: (text: string, attachments?: readonly MaviAttachmentDraft[]) => Promise<void>;
    onStop: () => Promise<void>;
    onUnqueue: (index: number) => void;
    onReviewApproval: () => void;
    onSlashAction?: (actionId: string) => void;
    onPickAgentModel?: (agent: "claude" | "agy", model: string | null) => void;
    onConfirmHandoff?: () => void;
    onDismissHandoff?: () => void;
  } = $props();

  // Justified: the draft is read once; this composer is keyed by thread, so a
  // new thread mounts a new composer with its own draft.
  // svelte-ignore state_referenced_locally
  let text = $state(draft);
  let error = $state<string | null>(null);
  let sending = $state(false);
  let changingMode = $state(false);
  let field: HTMLTextAreaElement | undefined = $state();
  let fileInputEl: HTMLInputElement | undefined = $state();

  let textClass = $derived(textSize === "sm" ? "text-xs" : textSize === "lg" ? "text-base" : "text-sm");
  let modChord = $derived(shortcutTextLabel("⌘↵", $hostPlatform.os));
  let hintText = $derived.by(() => {
    if (sendKey === "mod_enter") {
      return working ? `${modChord} queues · Enter new line · Esc stops` : `${modChord} sends · Enter new line`;
    }
    return working ? "Enter queues · Shift+Enter new line · Esc stops" : "Enter sends · Shift+Enter new line";
  });
  let sendTitle = $derived.by(() => {
    const keyLabel = sendKey === "mod_enter" ? modChord : "Enter";
    return working ? `Queue for when this turn ends (${keyLabel})` : `Send (${keyLabel})`;
  });

  const input = createComposerInput({
    getText: () => text,
    setText: (next) => {
      text = next;
    },
    getField: () => field,
    getRepoPath: () => repoPath,
    getSendKey: () => sendKey,
    inThread: true,
    getWorking: () => working,
    getDisabled: () => disabled,
    getTouchedFiles: () => touchedFiles,
    hasAttachments: () => attachments.length > 0,
    onTextChange: (next) => onDraft?.(next),
    onSelectCommand: handleSelectCommand,
    onSelectFile: handleSelectFile,
    onSelectAgentModel: handleSelectAgentModel,
    onSubmit: send,
    onEscapeEmpty: stop,
  });

  const dropzone = createComposerDropzone({
    getDisabled: () => disabled,
    onDropPaths: (paths) => onDropPaths?.(paths),
    onDropFiles: (files) => onDropFiles?.(files),
  });

  function handleSelectCommand(cmd: SlashCommandItem) {
    if (cmd.kind === "action") {
      if (cmd.id === "clear") {
        text = "";
        input.resetTriggerState();
        onDraft?.("");
        void tick().then(() => {
          field?.focus();
          input.fit();
        });
        return;
      }
      if (cmd.id === "attach") {
        void input.applyReplacement("");
        void triggerAttach();
        return;
      }
      void input.applyReplacement("");
      onSlashAction?.(cmd.id);
      return;
    }
    void input.applyReplacement(cmd.insertText ?? "");
  }

  function handleSelectFile(path: string) {
    void input.applyReplacement(`@${path} `);
  }

  function handleSelectAgentModel(opt: AgentModelOption) {
    if (onPickAgentModel) {
      void input.applyReplacement("");
      onPickAgentModel(opt.agent, opt.model);
    } else {
      const mention = `&${opt.agent}${opt.model ? `:${opt.model}` : ""} `;
      void input.applyReplacement(mention);
    }
  }

  async function triggerAttach() {
    if (disabled) return;
    if (isTauri() && onPickFiles) {
      await onPickFiles();
    } else {
      fileInputEl?.click();
    }
  }

  function removeAttachment(id: string) {
    onAttachmentsChange?.(attachments.filter((a) => a.id !== id));
  }

  async function send() {
    const value = text.trim();
    const sentAttachments = [...attachments];
    if ((!value && sentAttachments.length === 0) || sending || disabled) return;
    sending = true;
    error = null;
    try {
      await onSend(value, sentAttachments);
      // Only what was sent is cleared: words typed while it went stay.
      if (text.trim() === value) {
        text = "";
        input.caret = 0;
      }
      onDraft?.(text);
      if (sentAttachments.length > 0) {
        const sentIds = new Set(sentAttachments.map((a) => a.id));
        onAttachmentsChange?.(attachments.filter((a) => !sentIds.has(a.id)));
      }
      queueMicrotask(input.fit);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      sending = false;
    }
  }

  async function stop() {
    error = null;
    try {
      await onStop();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  async function handleChangeMode(next: MaviModeId, acknowledged: boolean) {
    if (!onChangeMode || changingMode) return;
    changingMode = true;
    error = null;
    try {
      await onChangeMode(next, acknowledged);
    } catch (e) {
      if (acknowledged) throw e;
      error = e instanceof Error ? e.message : String(e);
    } finally {
      changingMode = false;
    }
  }

  export function focus() {
    field?.focus();
  }
</script>

<svelte:window ondragend={dropzone.resetDrag} ondrop={dropzone.resetDrag} onblur={dropzone.resetDrag} />

<div class="mavi-composer-wrap">
  <div class="mavi-lane">
    {#if pendingApprovals > 0}
      <button class="mavi-dock gp-notice w-full text-left flex items-center gap-2.5" data-tone="warn" onclick={onReviewApproval}>
        <ShieldAlert size={14} class="text-warn shrink-0" aria-hidden="true" />
        <span class="text-xs font-medium text-textPrimary min-w-0 flex-1">
          {pendingApprovals === 1 ? "The agent is waiting for your answer." : `${pendingApprovals} requests are waiting for your answer.`}
        </span>
        <span class="gp-chip shrink-0" data-tone="warn">Review</span>
      </button>
    {/if}
    {#if queue.length}
      <div class="mavi-queue gp-card">
        <div class="flex items-center justify-between text-micro text-textMuted mb-1.5">
          <span class="font-medium">Queued ({queue.length})</span>
          <span>Sends when this turn ends</span>
        </div>
        <ul class="mavi-queue-list" aria-label="Queued messages">
          {#each queue as item, i (i)}
            {@const qAtts = queuedAttachments[i] ?? []}
            <li class="mavi-queue-item flex items-center gap-2 text-meta">
              <span class="gp-chip shrink-0" data-kind="count" data-tone="neutral">#{i + 1}</span>
              <span class="truncate flex-1 text-textPrimary">
                {item || (qAtts.length ? `${qAtts.length} ${qAtts.length === 1 ? "attachment" : "attachments"}` : "")}
              </span>
              {#if qAtts.length > 0}
                <span class="gp-chip shrink-0" data-kind="count" data-tone="accent" title={`${qAtts.length} attached`}>
                  <Paperclip size={10} aria-hidden="true" /> {qAtts.length}
                </span>
              {/if}
              <button
                class="gp-icon-btn shrink-0"
                data-size="sm"
                aria-label="Remove queued message #{i + 1}"
                title="Remove from queue"
                onclick={() => onUnqueue(i)}
              >
                <X size={11} aria-hidden="true" />
              </button>
            </li>
          {/each}
        </ul>
      </div>
    {/if}
    {#if pendingHandoff}
      <div class="mavi-handoff gp-notice flex items-center gap-2" data-tone="info">
        <span class="text-xs text-textPrimary min-w-0 flex-1 truncate">
          {pendingHandoff.agent === "agy" ? "Hand off to Antigravity" : "New Claude Code thread"}{pendingHandoff.model ? ` · ${pendingHandoff.model}` : ""}
        </span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => onConfirmHandoff?.()}>Open</button>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          aria-label="Dismiss handoff"
          title="Dismiss"
          onclick={() => onDismissHandoff?.()}
        >
          <X size={11} aria-hidden="true" />
        </button>
      </div>
    {/if}
    <div class="relative">
      <MaviTriggerMenu
        trigger={input.activeTrigger}
        commands={input.slashCommands}
        files={input.matchedFiles}
        filesLoading={input.filesLoading}
        agentModels={input.matchedModels}
        modelsLoading={input.modelsLoading}
        selectedIndex={input.effectiveSelectedIndex}
        onSelectCommand={handleSelectCommand}
        onSelectFile={handleSelectFile}
        onSelectAgentModel={handleSelectAgentModel}
        onHoverIndex={(index) => (input.selectedIndex = index)}
        onClose={() => input.dismissTrigger()}
      />
      <!-- Justified: HTML5 drag-and-drop dropzone on the composer card container; interactive controls sit inside. -->
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        class="mavi-composer gp-card"
        class:mavi-composer-disabled={disabled}
        class:mavi-composer-drop={dropActive || dropzone.localDragOver}
        ondragenter={dropzone.handleDragEnter}
        ondragover={dropzone.handleDragOver}
        ondragleave={dropzone.handleDragLeave}
        ondrop={dropzone.handleDrop}
      >
        {#if dropzone.localDragOver && !dropActive}
          <div class="mavi-drop-cue text-micro text-accent font-medium mb-1.5" aria-hidden="true">
            Drop files to attach
          </div>
        {/if}
        {#if attachments.length > 0}
          <div class="pb-2">
            <MaviAttachmentBar {attachments} root={repoPath} onRemove={removeAttachment} />
          </div>
        {/if}
        <input
          bind:this={fileInputEl}
          type="file"
          multiple
          class="hidden"
          aria-hidden="true"
          tabindex="-1"
          onchange={dropzone.handleFileInputChange}
        />
        <textarea
          bind:this={field}
          bind:value={text}
          rows="1"
          class="mavi-input {textClass} text-textPrimary"
          {placeholder}
          aria-label="Message to the agent"
          {disabled}
          onkeydown={input.onKeydown}
          onkeyup={input.syncCaret}
          onclick={input.syncCaret}
          onfocus={input.syncCaret}
          onpaste={dropzone.handlePaste}
          onblur={() => input.dismissTrigger()}
          oninput={() => {
            input.syncCaret();
            input.fit();
            onDraft?.(text);
          }}
        ></textarea>
        <div class="flex items-center gap-1.5 pt-1">
          {#if onChangeMode}
            <MaviModePicker
              {mode}
              place="above"
              requireBypassAck={true}
              {remote}
              {disabled}
              busy={changingMode}
              testId="mavi-composer-mode-pill"
              onSelect={handleChangeMode}
            />
          {/if}
          <div class="flex items-center gap-0.5 shrink-0">
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              {disabled}
              aria-label="Attach files"
              title="Attach files (/attach)"
              onmousedown={(e) => e.preventDefault()}
              onclick={() => void triggerAttach()}
            >
              <Paperclip size={12} aria-hidden="true" />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              {disabled}
              aria-label="Insert slash command"
              title="Insert / command"
              onmousedown={(e) => e.preventDefault()}
              onclick={() => void input.insertTrigger("/")}
            >
              <span class="font-mono text-xs font-medium" aria-hidden="true">/</span>
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              {disabled}
              aria-label="Mention a file"
              title="Mention a file (@)"
              onmousedown={(e) => e.preventDefault()}
              onclick={() => void input.insertTrigger("@")}
            >
              <span class="font-mono text-xs font-medium" aria-hidden="true">@</span>
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              {disabled}
              aria-label="Choose agent or model"
              title="Choose agent or model (&amp;)"
              onmousedown={(e) => e.preventDefault()}
              onclick={() => void input.insertTrigger("&")}
            >
              <span class="font-mono text-xs font-medium" aria-hidden="true">&amp;</span>
            </button>
          </div>
          <span class="text-micro text-textMuted truncate">{hintText}</span>
          <span class="ml-auto"></span>
          {#if working}
            <button class="gp-btn shrink-0" data-variant="secondary" onclick={stop} title="Stop this turn">
              <Square size={11} aria-hidden="true" /> Stop
            </button>
          {/if}
          <button
            class="gp-btn shrink-0"
            data-variant="primary"
            disabled={disabled || sending || (!text.trim() && attachments.length === 0)}
            onclick={send}
            title={sendTitle}
          >
            <ArrowUp size={12} aria-hidden="true" /> {working ? "Queue" : "Send"}
          </button>
        </div>
        {#if error}
          <p class="text-meta text-danger pt-1.5" role="alert">{error}</p>
        {/if}
      </div>
    </div>
  </div>
</div>

<style>
  .mavi-composer-wrap {
    padding: 8px 0 14px;
  }
  .mavi-lane {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 0 20px;
  }
  .mavi-composer {
    padding: 10px 14px;
    transition: border-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-composer:focus-within {
    border-color: var(--field-focus-edge, rgb(var(--c-accent) / 0.65));
  }
  .mavi-composer-drop {
    border-color: rgb(var(--c-accent) / 0.65);
    background: rgb(var(--c-accent) / 0.06);
  }
  .mavi-composer-disabled {
    opacity: 0.6;
  }
  .mavi-input {
    display: block;
    width: 100%;
    resize: none;
    background: transparent;
    border: 0;
    outline: none;
    padding: 2px 2px 8px;
    min-height: 2.25em;
    -webkit-text-fill-color: rgb(var(--c-text));
  }
  .mavi-input::placeholder {
    color: rgb(var(--c-text-faint));
    -webkit-text-fill-color: rgb(var(--c-text-faint));
  }
  .mavi-queue {
    padding: 8px 10px;
    margin-bottom: 8px;
    background: rgb(var(--c-surface) / 0.65);
  }
  .mavi-queue-list {
    display: grid;
    gap: 4px;
  }
  .mavi-queue-item {
    padding: 2px 4px;
    border-radius: var(--gp-r-sm);
  }
  .mavi-dock {
    margin: 0 0 8px;
    padding: 8px 12px;
    transition: border-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-dock:hover {
    border-color: rgb(var(--c-warn) / 0.65);
  }
  .mavi-handoff {
    margin: 0 0 8px;
    padding: 6px 10px;
  }
</style>
