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
  import { ArrowUp, ChevronDown, ChevronUp, CornerDownLeft, Paperclip, Square, X, ShieldAlert } from "@lucide/svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { isTauri } from "../../platform";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { listRepoFiles, peekRepoListing } from "../../files/repoListing";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { extractClipboardImageFiles } from "../../mavi/attachments";
  import type { MaviModeId } from "../../mavi/client";
  import type { MaviAttachmentDraft } from "../../mavi/types";
  import {
    applyTriggerReplacement,
    buildAgentModelOptions,
    detectTrigger,
    filterAgentModels,
    filterRepoFiles,
    filterSlashCommands,
    type AgentModelOption,
    type SlashCommandItem,
    type TriggerKind,
  } from "../../mavi/composerTriggers";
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
    onUpdateQueued,
    onMoveQueued,
    onSteerQueued,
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
    onUpdateQueued?: (index: number, text: string) => void;
    onMoveQueued?: (fromIndex: number, toIndex: number) => void;
    onSteerQueued?: (index: number) => Promise<void> | void;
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
  let caret = $state(0);
  let dismissedKey = $state<string | null>(null);
  let selectedIndex = $state(0);
  let error = $state<string | null>(null);
  let sending = $state(false);
  let changingMode = $state(false);
  let field: HTMLTextAreaElement | undefined = $state();
  let fileInputEl: HTMLInputElement | undefined = $state();
  let dragDepth = 0;
  let localDragOver = $state(false);
  let editingQueueIndex = $state<number | null>(null);
  let editingQueueText = $state("");
  let queueEditEl: HTMLTextAreaElement | undefined = $state();
  let steeringIndex = $state<number | null>(null);

  $effect(() => {
    if (editingQueueIndex !== null && editingQueueIndex >= queue.length) {
      editingQueueIndex = null;
      editingQueueText = "";
    }
  });

  async function startQueueEdit(index: number) {
    editingQueueIndex = index;
    editingQueueText = queue[index] ?? "";
    await tick();
    queueEditEl?.focus();
    queueEditEl?.setSelectionRange(editingQueueText.length, editingQueueText.length);
  }

  function cancelQueueEdit() {
    editingQueueIndex = null;
    editingQueueText = "";
  }

  function commitQueueEdit(index: number) {
    if (editingQueueIndex !== index) return;
    onUpdateQueued?.(index, editingQueueText);
    editingQueueIndex = null;
    editingQueueText = "";
  }

  function handleMoveQueued(fromIndex: number, toIndex: number) {
    if (!onMoveQueued) return;
    if (editingQueueIndex !== null) {
      onUpdateQueued?.(editingQueueIndex, editingQueueText);
      if (editingQueueIndex === fromIndex) editingQueueIndex = toIndex;
      else if (editingQueueIndex === toIndex) editingQueueIndex = fromIndex;
    }
    onMoveQueued(fromIndex, toIndex);
  }

  function handleUnqueue(index: number) {
    if (editingQueueIndex === index) cancelQueueEdit();
    else if (editingQueueIndex !== null && editingQueueIndex > index) editingQueueIndex -= 1;
    onUnqueue(index);
  }

  async function handleSteerQueued(index: number) {
    if (!onSteerQueued || steeringIndex !== null) return;
    if (editingQueueIndex === index) {
      onUpdateQueued?.(index, editingQueueText);
      editingQueueIndex = null;
      editingQueueText = "";
    }
    steeringIndex = index;
    error = null;
    try {
      await onSteerQueued(index);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      steeringIndex = null;
    }
  }

  function onQueueEditKeydown(event: KeyboardEvent, index: number) {
    if (event.isComposing) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      cancelQueueEdit();
      return;
    }
    if (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
      event.preventDefault();
      event.stopPropagation();
      commitQueueEdit(index);
    }
  }

  let repoFiles = $state<readonly string[]>([]);
  let filesLoading = $state(false);
  let loadedRepoPath = "";
  let modelsRequested = false;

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

  let rawTrigger = $derived(disabled ? null : detectTrigger(text, caret));
  let activeTrigger = $derived(
    rawTrigger && `${rawTrigger.kind}:${rawTrigger.start}` !== dismissedKey ? rawTrigger : null,
  );

  let claudeCatalogState = $derived($agentModelCatalogs.claude);
  let agyCatalogState = $derived($agentModelCatalogs.agy);
  let modelsLoading = $derived(
    claudeCatalogState?.status === "loading" || agyCatalogState?.status === "loading",
  );
  let agentModelOptions = $derived.by(() => {
    const claudeModels =
      claudeCatalogState?.status === "ready"
        ? claudeCatalogState.catalog.models
        : claudeCatalogState?.previous?.models;
    const agyModels =
      agyCatalogState?.status === "ready"
        ? agyCatalogState.catalog.models
        : agyCatalogState?.previous?.models;
    return buildAgentModelOptions({ claude: claudeModels, agy: agyModels });
  });

  let slashCommands = $derived(
    activeTrigger?.kind === "/" ? filterSlashCommands(activeTrigger.query, { inThread: true, working }) : [],
  );
  let matchedFiles = $derived(
    activeTrigger?.kind === "@" ? filterRepoFiles(repoFiles, activeTrigger.query, touchedFiles) : [],
  );
  let matchedModels = $derived(
    activeTrigger?.kind === "&" ? filterAgentModels(agentModelOptions, activeTrigger.query) : [],
  );
  let itemCount = $derived(
    activeTrigger?.kind === "/"
      ? slashCommands.length
      : activeTrigger?.kind === "@"
        ? matchedFiles.length
        : activeTrigger?.kind === "&"
          ? matchedModels.length
          : 0,
  );
  let effectiveSelectedIndex = $derived(
    itemCount > 0 ? Math.min(selectedIndex, itemCount - 1) : 0,
  );

  let lastTriggerSignature = "";
  $effect(() => {
    const sig = activeTrigger ? `${activeTrigger.kind}:${activeTrigger.start}:${activeTrigger.query}` : "";
    if (sig !== lastTriggerSignature) {
      lastTriggerSignature = sig;
      selectedIndex = 0;
    }
  });

  $effect(() => {
    if (!rawTrigger) dismissedKey = null;
  });

  $effect(() => {
    const path = repoPath;
    if (path !== loadedRepoPath) {
      loadedRepoPath = "";
      repoFiles = path ? (peekRepoListing(path) ?? []) : [];
    }
    if (activeTrigger?.kind === "@" && path && loadedRepoPath !== path) {
      loadedRepoPath = path;
      filesLoading = true;
      void listRepoFiles(path)
        .then((files) => {
          if (repoPath === path) repoFiles = files;
        })
        .catch(() => {
          /* keep whatever listing is already held */
        })
        .finally(() => {
          if (repoPath === path) filesLoading = false;
        });
    }
  });

  $effect(() => {
    if (activeTrigger?.kind === "&" && !modelsRequested) {
      modelsRequested = true;
      void loadAgentModels("claude");
      void loadAgentModels("agy");
    }
  });

  function syncCaret() {
    if (!field) return;
    caret = field.selectionStart ?? text.length;
  }

  /** Grows the box with its text, up to a limit, then it scrolls. */
  function fit() {
    if (!field) return;
    field.style.height = "auto";
    field.style.height = `${Math.min(field.scrollHeight, 240)}px`;
  }

  async function applyReplacement(replacement: string) {
    if (!activeTrigger) return;
    const res = applyTriggerReplacement(text, activeTrigger, replacement);
    text = res.text;
    caret = res.caret;
    dismissedKey = null;
    onDraft?.(text);
    await tick();
    if (field) {
      field.focus();
      field.setSelectionRange(res.caret, res.caret);
    }
    fit();
  }

  function handleSelectCommand(cmd: SlashCommandItem) {
    if (cmd.kind === "action") {
      if (cmd.id === "clear") {
        text = "";
        caret = 0;
        dismissedKey = null;
        onDraft?.("");
        void tick().then(() => {
          field?.focus();
          fit();
        });
        return;
      }
      if (cmd.id === "attach") {
        void applyReplacement("");
        void triggerAttach();
        return;
      }
      void applyReplacement("");
      onSlashAction?.(cmd.id);
      return;
    }
    void applyReplacement(cmd.insertText ?? "");
  }

  function handleSelectFile(path: string) {
    void applyReplacement(`@${path} `);
  }

  function handleSelectAgentModel(opt: AgentModelOption) {
    if (onPickAgentModel) {
      void applyReplacement("");
      onPickAgentModel(opt.agent, opt.model);
    } else {
      const mention = `&${opt.agent}${opt.model ? `:${opt.model}` : ""} `;
      void applyReplacement(mention);
    }
  }

  function selectActiveItem() {
    if (!activeTrigger || itemCount === 0) return;
    if (activeTrigger.kind === "/") {
      const cmd = slashCommands[effectiveSelectedIndex];
      if (cmd) handleSelectCommand(cmd);
    } else if (activeTrigger.kind === "@") {
      const path = matchedFiles[effectiveSelectedIndex];
      if (path) handleSelectFile(path);
    } else {
      const opt = matchedModels[effectiveSelectedIndex];
      if (opt) handleSelectAgentModel(opt);
    }
  }

  async function insertTrigger(ch: TriggerKind) {
    if (disabled) return;
    const start = field?.selectionStart ?? text.length;
    const end = field?.selectionEnd ?? start;
    const needSpace = start > 0 && !/\s/.test(text[start - 1]);
    const inserted = `${needSpace ? " " : ""}${ch}`;
    text = `${text.slice(0, start)}${inserted}${text.slice(end)}`;
    const nextCaret = start + inserted.length;
    caret = nextCaret;
    dismissedKey = null;
    onDraft?.(text);
    await tick();
    if (field) {
      field.focus();
      field.setSelectionRange(nextCaret, nextCaret);
    }
    fit();
  }

  async function triggerAttach() {
    if (disabled) return;
    if (isTauri() && onPickFiles) {
      await onPickFiles();
    } else {
      fileInputEl?.click();
    }
  }

  function handleFileInputChange(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    if (input.files && input.files.length > 0) {
      void onDropFiles?.(input.files);
    }
    input.value = "";
  }

  function removeAttachment(id: string) {
    onAttachmentsChange?.(attachments.filter((a) => a.id !== id));
  }

  function hasAcceptedDrag(event: DragEvent): boolean {
    if (disabled) return false;
    if (terminalDropZones.currentInAppDrag()) return true;
    const types = event.dataTransfer?.types;
    if (!types) return false;
    return types.includes("application/x-waylode-filepath") || types.includes("Files");
  }

  function handleDragEnter(event: DragEvent) {
    if (!hasAcceptedDrag(event)) return;
    event.preventDefault();
    dragDepth += 1;
    localDragOver = true;
  }

  function handleDragOver(event: DragEvent) {
    if (!hasAcceptedDrag(event)) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
    localDragOver = true;
  }

  function resetDrag() {
    dragDepth = 0;
    localDragOver = false;
  }

  function handleDragLeave() {
    if (!localDragOver && dragDepth === 0) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) localDragOver = false;
  }

  function handleDrop(event: DragEvent) {
    const inApp = terminalDropZones.currentInAppDrag();
    const transferred = event.dataTransfer?.getData("application/x-waylode-filepath")?.trim();
    const files = event.dataTransfer?.files;
    const paths = inApp?.paths ?? (transferred ? [transferred] : []);
    const hasFiles = Boolean(files && files.length > 0);
    if (paths.length === 0 && !hasFiles) {
      dragDepth = 0;
      localDragOver = false;
      return;
    }
    event.preventDefault();
    dragDepth = 0;
    localDragOver = false;
    if (disabled) return;
    if (paths.length > 0) {
      terminalDropZones.endInAppDrag();
      void onDropPaths?.(paths);
    } else if (files && files.length > 0) {
      void onDropFiles?.(files);
    }
  }

  function handlePaste(event: ClipboardEvent) {
    if (disabled) return;
    const images = extractClipboardImageFiles(event.clipboardData);
    if (images.length === 0) return;
    event.preventDefault();
    void onDropFiles?.(images);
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
        caret = 0;
      }
      onDraft?.(text);
      if (sentAttachments.length > 0) {
        const sentIds = new Set(sentAttachments.map((a) => a.id));
        onAttachmentsChange?.(attachments.filter((a) => !sentIds.has(a.id)));
      }
      queueMicrotask(fit);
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

  function onKeydown(event: KeyboardEvent) {
    // keyCode 229 is the Enter that confirms an IME composition in WebKit.
    if (event.isComposing || event.keyCode === 229) return;

    if (activeTrigger) {
      if (event.key === "ArrowDown" && itemCount > 0) {
        event.preventDefault();
        selectedIndex = (effectiveSelectedIndex + 1) % itemCount;
        return;
      }
      if (event.key === "ArrowUp" && itemCount > 0) {
        event.preventDefault();
        selectedIndex = (effectiveSelectedIndex - 1 + itemCount) % itemCount;
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        dismissedKey = `${activeTrigger.kind}:${activeTrigger.start}`;
        return;
      }
      if (
        itemCount > 0 &&
        (event.key === "Tab" ||
          (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey))
      ) {
        event.preventDefault();
        selectActiveItem();
        return;
      }
    }

    if (event.key === "Enter") {
      if (sendKey === "mod_enter") {
        if ((event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey) {
          event.preventDefault();
          void send();
        }
      } else if (!event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
        event.preventDefault();
        void send();
      }
    } else if (event.key === "Escape" && working && !text && attachments.length === 0) {
      event.preventDefault();
      void stop();
    }
  }

  export function focus() {
    field?.focus();
  }
</script>

<svelte:window ondragend={resetDrag} ondrop={resetDrag} onblur={resetDrag} />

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
            {@const isEditing = editingQueueIndex === i}
            <li class="mavi-queue-item text-meta" class:mavi-queue-item-editing={isEditing} data-testid="mavi-queue-item">
              {#if isEditing}
                <div class="flex flex-col gap-1.5">
                  <div class="flex items-center gap-2">
                    <span class="gp-chip shrink-0" data-kind="count" data-tone="neutral">#{i + 1}</span>
                    <span class="text-micro text-textMuted">Editing queued prompt</span>
                    {#if qAtts.length > 0}
                      <span class="gp-chip shrink-0" data-kind="count" data-tone="accent" title={`${qAtts.length} attached`}>
                        <Paperclip size={10} aria-hidden="true" /> {qAtts.length}
                      </span>
                    {/if}
                  </div>
                  <textarea
                    bind:this={queueEditEl}
                    bind:value={editingQueueText}
                    rows="3"
                    class="gp-field-multi w-full text-xs"
                    aria-label="Edit queued message #{i + 1}"
                    data-testid="mavi-queue-editor"
                    onkeydown={(e) => onQueueEditKeydown(e, i)}
                  ></textarea>
                  <div class="flex items-center gap-1.5">
                    <span class="text-micro text-textMuted">Enter to save · Shift+Enter newline · Esc cancel</span>
                    <span class="ml-auto"></span>
                    <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={cancelQueueEdit}>
                      Cancel
                    </button>
                    <button type="button" class="gp-btn" data-variant="secondary" data-size="sm" onclick={() => commitQueueEdit(i)}>
                      Save
                    </button>
                    {#if onSteerQueued}
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="primary"
                        data-size="sm"
                        disabled={steeringIndex !== null}
                        onclick={() => void handleSteerQueued(i)}
                      >
                        <CornerDownLeft size={11} aria-hidden="true" /> Steer now
                      </button>
                    {/if}
                  </div>
                </div>
              {:else}
                <div class="flex items-center gap-1.5 min-w-0">
                  <span class="gp-chip shrink-0" data-kind="count" data-tone="neutral">#{i + 1}</span>
                  {#if onUpdateQueued}
                    <button
                      type="button"
                      class="mavi-queue-expand truncate flex-1 text-left text-textPrimary"
                      aria-expanded="false"
                      aria-label="Edit queued message #{i + 1}"
                      title="Click to expand and edit"
                      data-testid="mavi-queue-expand"
                      onclick={() => void startQueueEdit(i)}
                    >
                      {item || (qAtts.length ? `${qAtts.length} ${qAtts.length === 1 ? "attachment" : "attachments"}` : "")}
                    </button>
                  {:else}
                    <span class="truncate flex-1 text-textPrimary">
                      {item || (qAtts.length ? `${qAtts.length} ${qAtts.length === 1 ? "attachment" : "attachments"}` : "")}
                    </span>
                  {/if}
                  {#if qAtts.length > 0}
                    <span class="gp-chip shrink-0" data-kind="count" data-tone="accent" title={`${qAtts.length} attached`}>
                      <Paperclip size={10} aria-hidden="true" /> {qAtts.length}
                    </span>
                  {/if}
                  {#if onMoveQueued && queue.length > 1}
                    <button
                      type="button"
                      class="gp-icon-btn shrink-0"
                      data-size="sm"
                      disabled={i === 0}
                      aria-label="Move queued message #{i + 1} up"
                      title="Move up"
                      data-testid="mavi-queue-move-up"
                      onclick={() => handleMoveQueued(i, i - 1)}
                    >
                      <ChevronUp size={11} aria-hidden="true" />
                    </button>
                    <button
                      type="button"
                      class="gp-icon-btn shrink-0"
                      data-size="sm"
                      disabled={i === queue.length - 1}
                      aria-label="Move queued message #{i + 1} down"
                      title="Move down"
                      data-testid="mavi-queue-move-down"
                      onclick={() => handleMoveQueued(i, i + 1)}
                    >
                      <ChevronDown size={11} aria-hidden="true" />
                    </button>
                  {/if}
                  {#if onSteerQueued}
                    <button
                      type="button"
                      class="gp-btn shrink-0"
                      data-variant="ghost"
                      data-size="sm"
                      disabled={steeringIndex !== null}
                      aria-label="Steer now with queued message #{i + 1}"
                      title="Interrupt the current turn and send this prompt next"
                      data-testid="mavi-queue-steer"
                      onclick={() => void handleSteerQueued(i)}
                    >
                      <CornerDownLeft size={10} aria-hidden="true" /> Steer now
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    data-size="sm"
                    aria-label="Remove queued message #{i + 1}"
                    title="Remove from queue"
                    onclick={() => handleUnqueue(i)}
                  >
                    <X size={11} aria-hidden="true" />
                  </button>
                </div>
              {/if}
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
        trigger={activeTrigger}
        commands={slashCommands}
        files={matchedFiles}
        {filesLoading}
        agentModels={matchedModels}
        {modelsLoading}
        selectedIndex={effectiveSelectedIndex}
        onSelectCommand={handleSelectCommand}
        onSelectFile={handleSelectFile}
        onSelectAgentModel={handleSelectAgentModel}
        onHoverIndex={(index) => (selectedIndex = index)}
        onClose={() => {
          if (activeTrigger) dismissedKey = `${activeTrigger.kind}:${activeTrigger.start}`;
        }}
      />
      <!-- Justified: HTML5 drag-and-drop dropzone on the composer card container; interactive controls sit inside. -->
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        class="mavi-composer gp-card"
        class:mavi-composer-disabled={disabled}
        class:mavi-composer-drop={dropActive || localDragOver}
        ondragenter={handleDragEnter}
        ondragover={handleDragOver}
        ondragleave={handleDragLeave}
        ondrop={handleDrop}
      >
        {#if localDragOver && !dropActive}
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
          onchange={handleFileInputChange}
        />
        <textarea
          bind:this={field}
          bind:value={text}
          rows="1"
          class="mavi-input {textClass} text-textPrimary"
          {placeholder}
          aria-label="Message to the agent"
          {disabled}
          onkeydown={onKeydown}
          onkeyup={syncCaret}
          onclick={syncCaret}
          onfocus={syncCaret}
          onpaste={handlePaste}
          onblur={() => {
            if (activeTrigger) dismissedKey = `${activeTrigger.kind}:${activeTrigger.start}`;
          }}
          oninput={() => {
            syncCaret();
            fit();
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
              onclick={() => void insertTrigger("/")}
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
              onclick={() => void insertTrigger("@")}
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
              onclick={() => void insertTrigger("&")}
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
  .mavi-queue-item-editing {
    padding: 6px;
    background: rgb(var(--c-surface) / 0.85);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-queue-expand {
    background: transparent;
    border: 0;
    padding: 2px 4px;
    border-radius: var(--gp-r-xs);
    cursor: pointer;
  }
  .mavi-queue-expand:hover {
    background: rgb(var(--c-surface-hover) / 0.65);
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
