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
  import { ArrowUp, Check, ChevronDown, ChevronUp, Paperclip, Pencil, Square, X, ShieldAlert, Zap } from "@lucide/svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { isTauri } from "../../platform";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { listRepoFiles, peekRepoListing } from "../../files/repoListing";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { extractClipboardImageFiles } from "../../mavi/attachments";
  import type { MaviModeId } from "../../mavi/client";
  import type { MaviAttachmentDraft, MaviQueueMode, MaviQueuedItemSummary } from "../../mavi/types";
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
    queuedItems = [],
    queueMode = "one_by_one",
    supportsLiveSteer = false,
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
    onSteer,
    onStop,
    onUnqueue,
    onQueueEdit,
    onQueueReorder,
    onQueueRemove,
    onQueuePromote,
    onQueueModeChange,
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
    queuedItems?: readonly MaviQueuedItemSummary[];
    queueMode?: MaviQueueMode;
    supportsLiveSteer?: boolean;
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
    onSteer?: (text: string, attachments?: readonly MaviAttachmentDraft[]) => Promise<void>;
    onStop: () => Promise<void>;
    onUnqueue: (index: number) => void;
    onQueueEdit?: (itemId: string, text: string) => Promise<void>;
    onQueueReorder?: (itemId: string, toIndex: number) => Promise<void>;
    onQueueRemove?: (itemId: string) => Promise<void>;
    onQueuePromote?: (itemId: string) => Promise<void>;
    onQueueModeChange?: (mode: MaviQueueMode) => Promise<void>;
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
  let steering = $state(false);
  let editingQueueId = $state<string | null>(null);
  let editingQueueText = $state("");
  let queueBusyId = $state<string | null>(null);
  let changingMode = $state(false);
  let field: HTMLTextAreaElement | undefined = $state();
  let fileInputEl: HTMLInputElement | undefined = $state();
  let dragDepth = 0;
  let localDragOver = $state(false);

  interface DisplayQueueItem {
    id: string | null;
    text: string;
    attachmentCount: number;
    attachmentNames: readonly string[];
  }

  let displayQueue = $derived.by((): DisplayQueueItem[] => {
    if (queuedItems.length > 0) {
      return queuedItems.map((item) => ({
        id: item.id,
        text: item.text,
        attachmentCount: item.attachment_count,
        attachmentNames: item.attachment_names,
      }));
    }
    return queue.map((text, index) => {
      const qAtts = queuedAttachments[index] ?? [];
      return {
        id: null,
        text,
        attachmentCount: qAtts.length,
        attachmentNames: qAtts.map((a) => a.name),
      };
    });
  });

  let steerLabel = $derived(supportsLiveSteer ? "Steer live" : "Interrupt & send");
  let steerTitle = $derived(
    supportsLiveSteer
      ? "Inject this message into the running turn without stopping it"
      : "Interrupt the current turn and send this message immediately",
  );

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

  async function steerNow() {
    if (!onSteer || steering || sending || disabled) return;
    const value = text.trim();
    const sentAttachments = [...attachments];
    if (!value && sentAttachments.length === 0) return;
    steering = true;
    error = null;
    try {
      await onSteer(value, sentAttachments);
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
      steering = false;
    }
  }

  function startQueueEdit(item: DisplayQueueItem) {
    if (!item.id) return;
    editingQueueId = item.id;
    editingQueueText = item.text;
  }

  function cancelQueueEdit() {
    editingQueueId = null;
    editingQueueText = "";
  }

  async function saveQueueEdit(itemId: string) {
    if (!onQueueEdit) return;
    queueBusyId = itemId;
    error = null;
    try {
      await onQueueEdit(itemId, editingQueueText);
      editingQueueId = null;
      editingQueueText = "";
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      queueBusyId = null;
    }
  }

  async function moveQueueItem(itemId: string, toIndex: number) {
    if (!onQueueReorder) return;
    queueBusyId = itemId;
    error = null;
    try {
      await onQueueReorder(itemId, toIndex);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      queueBusyId = null;
    }
  }

  async function promoteQueueItem(itemId: string) {
    if (!onQueuePromote) return;
    queueBusyId = itemId;
    error = null;
    try {
      await onQueuePromote(itemId);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      queueBusyId = null;
    }
  }

  async function removeQueueItem(item: DisplayQueueItem, index: number) {
    error = null;
    if (item.id && onQueueRemove) {
      queueBusyId = item.id;
      try {
        await onQueueRemove(item.id);
      } catch (e) {
        error = e instanceof Error ? e.message : String(e);
      } finally {
        queueBusyId = null;
      }
      return;
    }
    onUnqueue(index);
  }

  async function switchQueueMode(next: MaviQueueMode) {
    if (!onQueueModeChange || queueMode === next) return;
    error = null;
    try {
      await onQueueModeChange(next);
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
    {#if displayQueue.length}
      <div class="mavi-queue gp-card" data-testid="mavi-queue-card">
        <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted mb-1.5">
          <span class="font-medium text-textPrimary">Queued ({displayQueue.length})</span>
          {#if onQueueModeChange}
            <div class="inline-flex items-center gap-1" role="radiogroup" aria-label="Queue flush mode">
              <button
                type="button"
                role="radio"
                aria-checked={queueMode === "one_by_one"}
                class="gp-btn"
                data-size="sm"
                data-variant={queueMode === "one_by_one" ? "secondary" : "ghost"}
                data-testid="mavi-queue-mode-one-by-one"
                onclick={() => void switchQueueMode("one_by_one")}
              >
                Send one by one
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={queueMode === "merge"}
                class="gp-btn"
                data-size="sm"
                data-variant={queueMode === "merge" ? "secondary" : "ghost"}
                data-testid="mavi-queue-mode-merge"
                onclick={() => void switchQueueMode("merge")}
              >
                Merge into one turn
              </button>
            </div>
          {:else}
            <span>Sends when this turn ends</span>
          {/if}
        </div>
        <ul class="mavi-queue-list" aria-label="Queued messages">
          {#each displayQueue as item, i (item.id ?? i)}
            {@const isEditing = Boolean(item.id && editingQueueId === item.id)}
            {@const busy = Boolean(item.id && queueBusyId === item.id)}
            <li class="mavi-queue-item flex items-center gap-1.5 text-meta" data-testid="mavi-queue-item">
              <span class="gp-chip shrink-0" data-kind="count" data-tone="neutral">#{i + 1}</span>
              {#if isEditing && item.id}
                <form
                  class="flex items-center gap-1 flex-1 min-w-0"
                  onsubmit={(e) => {
                    e.preventDefault();
                    void saveQueueEdit(item.id!);
                  }}
                >
                  <input
                    type="text"
                    class="gp-field flex-1 min-w-0 text-xs"
                    data-size="sm"
                    aria-label={`Edit queued message #${i + 1}`}
                    bind:value={editingQueueText}
                    onkeydown={(e) => {
                      if (e.key === "Escape") {
                        e.preventDefault();
                        cancelQueueEdit();
                      }
                    }}
                  />
                  <button
                    type="submit"
                    class="gp-icon-btn shrink-0"
                    data-size="sm"
                    disabled={busy}
                    aria-label="Save queued message"
                    title="Save"
                  >
                    <Check size={11} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    data-size="sm"
                    aria-label="Cancel edit"
                    title="Cancel"
                    onclick={cancelQueueEdit}
                  >
                    <X size={11} aria-hidden="true" />
                  </button>
                </form>
              {:else}
                <span class="truncate flex-1 text-textPrimary" title={item.text}>
                  {item.text || (item.attachmentCount ? `${item.attachmentCount} ${item.attachmentCount === 1 ? "attachment" : "attachments"}` : "")}
                </span>
                {#if item.attachmentCount > 0}
                  <span
                    class="gp-chip shrink-0"
                    data-kind="count"
                    data-tone="accent"
                    title={item.id && item.attachmentNames.length ? item.attachmentNames.join(", ") : `${item.attachmentCount} attached`}
                  >
                    <Paperclip size={10} aria-hidden="true" /> {item.attachmentCount}
                  </span>
                {/if}
                {#if item.id && onQueuePromote}
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-variant="ghost"
                    data-size="sm"
                    disabled={busy}
                    data-testid="mavi-queue-promote-btn"
                    aria-label={`${supportsLiveSteer ? "Steer live" : "Send now"} queued message #${i + 1}`}
                    title={supportsLiveSteer ? "Steer live now" : "Interrupt & send now"}
                    onclick={() => void promoteQueueItem(item.id!)}
                  >
                    <Zap size={10} aria-hidden="true" /> {supportsLiveSteer ? "Steer live" : "Send now"}
                  </button>
                {/if}
                {#if item.id && onQueueReorder && displayQueue.length > 1}
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    data-size="sm"
                    disabled={busy || i === 0}
                    aria-label={`Move queued message #${i + 1} up`}
                    title="Move up"
                    onclick={() => void moveQueueItem(item.id!, i - 1)}
                  >
                    <ChevronUp size={11} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    data-size="sm"
                    disabled={busy || i === displayQueue.length - 1}
                    aria-label={`Move queued message #${i + 1} down`}
                    title="Move down"
                    onclick={() => void moveQueueItem(item.id!, i + 1)}
                  >
                    <ChevronDown size={11} aria-hidden="true" />
                  </button>
                {/if}
                {#if item.id && onQueueEdit}
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    data-size="sm"
                    disabled={busy}
                    aria-label={`Edit queued message #${i + 1}`}
                    title="Edit"
                    onclick={() => startQueueEdit(item)}
                  >
                    <Pencil size={11} aria-hidden="true" />
                  </button>
                {/if}
                <button
                  type="button"
                  class="gp-icon-btn shrink-0"
                  data-size="sm"
                  disabled={busy}
                  aria-label="Remove queued message #{i + 1}"
                  title="Remove from queue"
                  onclick={() => void removeQueueItem(item, i)}
                >
                  <X size={11} aria-hidden="true" />
                </button>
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
            <button type="button" class="gp-btn shrink-0" data-variant="secondary" onclick={stop} title="Stop this turn">
              <Square size={11} aria-hidden="true" /> Stop
            </button>
            {#if onSteer}
              <button
                type="button"
                class="gp-btn shrink-0"
                data-variant="secondary"
                data-testid="mavi-steer-btn"
                disabled={disabled || sending || steering || (!text.trim() && attachments.length === 0)}
                onclick={steerNow}
                title={steerTitle}
              >
                <Zap size={11} aria-hidden="true" /> {steerLabel}
              </button>
            {/if}
          {/if}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-variant="primary"
            disabled={disabled || sending || steering || (!text.trim() && attachments.length === 0)}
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
