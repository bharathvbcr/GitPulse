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
  import {
    ArrowDown,
    ArrowUp,
    Check,
    ChevronDown,
    ChevronUp,
    Paperclip,
    Pencil,
    ShieldAlert,
    Square,
    X,
    Zap,
  } from "@lucide/svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { isTauri } from "../../platform";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { describeError } from "../../ui/copy/describeFailure";
  import { queryWorkspaceFiles } from "../../files/workspaceTreeClient";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { extractClipboardImageFiles } from "../../mavi/attachments";
  import type { MaviModeId } from "../../mavi/client";
  import type { MaviDefaultAgent } from "../../mavi/prefs.svelte";
  import { findHarness } from "../../mavi/harnesses";
  import { maviStore } from "../../mavi/store.svelte";
  import type { MaviAttachmentDraft, MaviBackend } from "../../mavi/types";
  import type { EffortLevel } from "../../terminal/agentDefaults";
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
  import { createTriggerComboboxIds, triggerComboboxAttrs } from "../../mavi/triggerCombobox";
  import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
  import MaviEffortPicker from "./MaviEffortPicker.svelte";
  import MaviModePicker from "./MaviModePicker.svelte";
  import MaviModelPicker from "./MaviModelPicker.svelte";
  import MaviTriggerMenu from "./MaviTriggerMenu.svelte";

  let {
    disabled = false,
    working,
    rateLimited = false,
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
    model = null,
    effort = null,
    backend = "claude",
    perTurnEffortActive = null,
    remote = false,
    supportsAttachments = true,
    modeSwitchDisabledReason = null,
    onChangeMode,
    onChangeModel,
    onChangeEffort,
    placeholder = "Ask for a change… / commands · @ files · & agents",
    sendKey = "enter",
    textSize = "md",
    repoPath = null,
    touchedFiles = [],
    pendingHandoff = null,
    onSend,
    onStop,
    onUnqueue,
    onUpdateQueue,
    onMoveQueue,
    onSteerQueue,
    onReviewApproval,
    onSlashAction,
    onPickAgentModel,
    onConfirmHandoff,
    onDismissHandoff,
  }: {
    disabled?: boolean;
    working: boolean;
    rateLimited?: boolean;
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
    model?: string | null;
    effort?: EffortLevel | null;
    backend?: MaviBackend;
    perTurnEffortActive?: boolean | null;
    /** The thread runs over ssh, so the mode pill offers only the remote modes. */
    remote?: boolean;
    /** False when the active backend does not accept file/image attachments. */
    supportsAttachments?: boolean;
    /** Set when the active harness does not support live mode switching. */
    modeSwitchDisabledReason?: string | null;
    onChangeMode?: (mode: MaviModeId, acknowledged: boolean) => Promise<void>;
    onChangeModel?: (model: string | null) => Promise<void>;
    onChangeEffort?: (effort: EffortLevel) => Promise<void>;
    placeholder?: string;
    sendKey?: "enter" | "mod_enter";
    textSize?: "sm" | "md" | "lg";
    repoPath?: string | null;
    touchedFiles?: readonly string[];
    pendingHandoff?: { agent: MaviDefaultAgent; model: string | null } | null;
    onSend: (text: string, attachments?: readonly MaviAttachmentDraft[]) => Promise<void>;
    onStop: () => Promise<void>;
    onUnqueue: (index: number) => void;
    onUpdateQueue?: (index: number, text: string) => void;
    onMoveQueue?: (fromIndex: number, toIndex: number) => void;
    onSteerQueue?: (index: number) => Promise<void>;
    onReviewApproval: () => void;
    onSlashAction?: (actionId: string) => void;
    onPickAgentModel?: (agent: MaviDefaultAgent, model: string | null) => void | Promise<void>;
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
  let queueExpanded = $state(false);
  let editingIndex = $state<number | null>(null);
  let editingText = $state("");
  let steeringIndex = $state<number | null>(null);
  let changingModel = $state(false);
  let changingEffort = $state(false);
  let nonClaudeBackend = $derived(backend !== "claude");
  let effortDisabledReason = $derived.by(() => {
    if (nonClaudeBackend) return "Live reasoning effort switching is available for Claude threads only.";
    if (perTurnEffortActive === false) {
      return "This Claude Code build does not support live reasoning effort switching.";
    }
    return undefined;
  });
  let field: HTMLTextAreaElement | undefined = $state();
  let fileInputEl: HTMLInputElement | undefined = $state();
  let dragDepth = 0;
  let localDragOver = $state(false);

  let repoFiles = $state<readonly string[]>([]);
  let filesLoading = $state(false);
  let loadedRepoPath = "";
  let modelsRequested = false;

  let queueing = $derived(working || rateLimited);
  let effectivePlaceholder = $derived(
    rateLimited && placeholder === "Ask for a change… / commands · @ files · & agents"
      ? "Queue a follow-up message while paused… / commands · @ files · & agents"
      : placeholder,
  );
  let textClass = $derived(textSize === "sm" ? "text-xs" : textSize === "lg" ? "text-base" : "text-sm");
  let modChord = $derived(shortcutTextLabel("⌘↵", $hostPlatform.os));
  let hintText = $derived.by(() => {
    if (rateLimited) {
      return sendKey === "mod_enter"
        ? `${modChord} queues while paused · Enter new line`
        : "Enter queues while paused · Shift+Enter new line";
    }
    if (sendKey === "mod_enter") {
      return working ? `${modChord} queues · Enter new line · Esc stops` : `${modChord} sends · Enter new line`;
    }
    return working ? "Enter queues · Shift+Enter new line · Esc stops" : "Enter sends · Shift+Enter new line";
  });
  let sendTitle = $derived.by(() => {
    const keyLabel = sendKey === "mod_enter" ? modChord : "Enter";
    if (rateLimited) return `Queue for when the session resumes (${keyLabel})`;
    return working ? `Queue for when this turn ends (${keyLabel})` : `Send (${keyLabel})`;
  });

  let rawTrigger = $derived(disabled ? null : detectTrigger(text, caret));
  let activeTrigger = $derived(
    rawTrigger && `${rawTrigger.kind}:${rawTrigger.start}` !== dismissedKey ? rawTrigger : null,
  );

  let claudeCatalogState = $derived($agentModelCatalogs.claude);
  let codexCatalogState = $derived($agentModelCatalogs.codex);
  let agyCatalogState = $derived($agentModelCatalogs.agy);
  let modelsLoading = $derived(
    claudeCatalogState?.status === "loading" ||
      codexCatalogState?.status === "loading" ||
      agyCatalogState?.status === "loading",
  );
  let agentModelOptions = $derived.by(() => {
    const claudeModels =
      claudeCatalogState?.status === "ready"
        ? claudeCatalogState.catalog.models
        : claudeCatalogState?.previous?.models;
    const codexModels =
      codexCatalogState?.status === "ready"
        ? codexCatalogState.catalog.models
        : codexCatalogState?.previous?.models;
    const agyModels =
      agyCatalogState?.status === "ready"
        ? agyCatalogState.catalog.models
        : agyCatalogState?.previous?.models;
    return buildAgentModelOptions({
      claude: claudeModels,
      codex: codexModels,
      agy: agyModels,
      backends: maviStore.backends,
      harnesses: maviStore.harnesses,
    });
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
  const comboboxUid = $props.id();
  const comboboxIds = createTriggerComboboxIds(comboboxUid);
  let comboboxAttrs = $derived(
    triggerComboboxAttrs({
      uid: comboboxUid,
      open: activeTrigger !== null,
      itemCount,
      activeIndex: effectiveSelectedIndex,
    }),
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

  let fileQuerySeq = 0;
  let lastFileQueryKey = "";
  $effect(() => {
    if (editingIndex !== null && editingIndex >= queue.length) {
      editingIndex = null;
      editingText = "";
    }
    if (queue.length === 0) {
      queueExpanded = false;
    }
  });

  $effect(() => {
    const path = repoPath;
    if (path !== loadedRepoPath) {
      loadedRepoPath = path ?? "";
      lastFileQueryKey = "";
      repoFiles = [];
    }
    if (activeTrigger?.kind === "@" && path) {
      const triggerQuery = activeTrigger.query;
      const queryKey = `${path}\0${triggerQuery}`;
      if (queryKey === lastFileQueryKey) return;
      lastFileQueryKey = queryKey;
      const seq = ++fileQuerySeq;
      filesLoading = true;
      void queryWorkspaceFiles(path, triggerQuery, 80)
        .then((res) => {
          if (repoPath === path && seq === fileQuerySeq) repoFiles = res.files;
        })
        .catch(() => {
          /* keep whatever listing is already held */
        })
        .finally(() => {
          if (repoPath === path && seq === fileQuerySeq) filesLoading = false;
        });
    }
  });

  $effect(() => {
    if (activeTrigger?.kind === "&" && !modelsRequested) {
      modelsRequested = true;
      void maviStore.refreshHarnesses();
      void loadAgentModels("claude");
      void loadAgentModels("codex");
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
      error = null;
      void Promise.resolve(onPickAgentModel(opt.agent, opt.model)).catch((e) => {
        error = e instanceof Error ? e.message : String(e);
      });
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
      error = describeError(e, "mavi");
    } finally {
      sending = false;
    }
  }

  async function stop() {
    error = null;
    try {
      await onStop();
    } catch (e) {
      error = describeError(e, "mavi");
    }
  }

  function startEditQueued(index: number) {
    queueExpanded = true;
    editingIndex = index;
    editingText = queue[index] ?? "";
  }

  function saveEditQueued(index: number) {
    if (!onUpdateQueue) return;
    onUpdateQueue(index, editingText);
    editingIndex = null;
    editingText = "";
  }

  function cancelEditQueued() {
    editingIndex = null;
    editingText = "";
  }

  async function steerQueued(index: number) {
    if (!onSteerQueue || steeringIndex !== null) return;
    steeringIndex = index;
    error = null;
    try {
      await onSteerQueue(index);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      steeringIndex = null;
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
      error = describeError(e, "mavi");
    } finally {
      changingMode = false;
    }
  }

  async function handleChangeModel(next: string | null) {
    if (!onChangeModel || changingModel) return;
    changingModel = true;
    error = null;
    try {
      await onChangeModel(next);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      changingModel = false;
    }
  }

  async function handleChangeEffort(next: EffortLevel) {
    if (!onChangeEffort || changingEffort) return;
    changingEffort = true;
    error = null;
    try {
      await onChangeEffort(next);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      changingEffort = false;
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
      <div class="mavi-queue gp-card" data-testid="mavi-queue-drawer" data-expanded={queueExpanded ? "true" : "false"}>
        <div class="flex items-center justify-between gap-2 text-micro text-textMuted mb-1.5">
          <button
            type="button"
            class="flex cursor-pointer items-center gap-1.5 border-0 bg-transparent p-0 font-medium text-textPrimary"
            data-testid="mavi-queue-toggle"
            aria-expanded={queueExpanded}
            onclick={() => (queueExpanded = !queueExpanded)}
          >
            {#if queueExpanded}
              <ChevronDown size={12} aria-hidden="true" />
            {:else}
              <ChevronUp size={12} aria-hidden="true" />
            {/if}
            <span>Queued ({queue.length})</span>
          </button>
          <span>{queueExpanded ? "Edit, reorder, or steer immediately" : rateLimited ? "Sends after the session resumes" : "Sends when this turn ends"}</span>
        </div>
        <ul
          class="mavi-queue-list"
          class:mavi-queue-list-expanded={queueExpanded}
          aria-label="Queued messages"
        >
          {#each queue as item, i (i)}
            {@const qAtts = queuedAttachments[i] ?? []}
            {@const isEditing = editingIndex === i}
            {@const isSteering = steeringIndex === i}
            <li
              class="mavi-queue-item text-meta"
              class:mavi-queue-item-expanded={queueExpanded}
              data-testid="mavi-queue-item"
            >
              {#if isEditing}
                <div class="flex flex-col gap-1.5 w-full">
                  <div class="flex items-center gap-1.5">
                    <span class="gp-chip shrink-0" data-kind="count" data-tone="neutral">#{i + 1}</span>
                    <span class="text-micro text-textMuted">Editing queued prompt</span>
                  </div>
                  <textarea
                    bind:value={editingText}
                    rows="3"
                    class="gp-field-multi w-full text-xs mavi-queue-editor"
                    aria-label="Edit queued message #{i + 1}"
                    onkeydown={(e) => {
                      if (e.key === "Escape") {
                        e.preventDefault();
                        cancelEditQueued();
                      } else if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                        e.preventDefault();
                        saveEditQueued(i);
                      }
                    }}
                  ></textarea>
                  <div class="flex items-center justify-end gap-1.5">
                    <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={cancelEditQueued}>
                      Cancel
                    </button>
                    <button type="button" class="gp-btn" data-variant="primary" data-size="sm" onclick={() => saveEditQueued(i)}>
                      <Check size={11} aria-hidden="true" /> Save
                    </button>
                  </div>
                </div>
              {:else}
                <div class="flex items-start gap-2 w-full">
                  <span class="gp-chip shrink-0 mt-0.5" data-kind="count" data-tone="neutral">#{i + 1}</span>
                  <div class="min-w-0 flex-1">
                    <div
                      class="text-textPrimary"
                      class:truncate={!queueExpanded}
                      class:whitespace-pre-wrap={queueExpanded}
                      class:break-words={queueExpanded}
                    >
                      {item || (qAtts.length ? `${qAtts.length} ${qAtts.length === 1 ? "attachment" : "attachments"}` : "")}
                    </div>
                    {#if queueExpanded && qAtts.length > 0}
                      <div class="flex flex-wrap items-center gap-1 mt-1">
                        {#each qAtts as att (att.id)}
                          <span class="gp-chip" data-tone="accent" title={att.path ?? att.name}>
                            <Paperclip size={10} aria-hidden="true" /> {att.name}
                          </span>
                        {/each}
                      </div>
                    {/if}
                  </div>
                  {#if !queueExpanded && qAtts.length > 0}
                    <span class="gp-chip shrink-0" data-kind="count" data-tone="accent" title={`${qAtts.length} attached`}>
                      <Paperclip size={10} aria-hidden="true" /> {qAtts.length}
                    </span>
                  {/if}
                  <div class="flex items-center gap-0.5 shrink-0">
                    {#if onSteerQueue}
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-variant="ghost"
                        data-size="sm"
                        disabled={disabled || steeringIndex !== null}
                        data-testid="mavi-queue-steer"
                        aria-label="Steer now with queued message #{i + 1}"
                        title="Interrupt the current turn and send this prompt now"
                        onclick={() => void steerQueued(i)}
                      >
                        <Zap size={10} aria-hidden="true" /> {isSteering ? "Steering…" : "Steer now"}
                      </button>
                    {/if}
                    {#if queueExpanded && onUpdateQueue}
                      <button
                        type="button"
                        class="gp-icon-btn shrink-0"
                        data-size="sm"
                        disabled={steeringIndex !== null}
                        aria-label="Edit queued message #{i + 1}"
                        title="Edit prompt"
                        onclick={() => startEditQueued(i)}
                      >
                        <Pencil size={11} aria-hidden="true" />
                      </button>
                    {/if}
                    {#if queueExpanded && onMoveQueue && queue.length > 1}
                      <button
                        type="button"
                        class="gp-icon-btn shrink-0"
                        data-size="sm"
                        disabled={i === 0 || steeringIndex !== null}
                        aria-label="Move queued message #{i + 1} up"
                        title="Move up"
                        onclick={() => onMoveQueue(i, i - 1)}
                      >
                        <ArrowUp size={11} aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        class="gp-icon-btn shrink-0"
                        data-size="sm"
                        disabled={i === queue.length - 1 || steeringIndex !== null}
                        aria-label="Move queued message #{i + 1} down"
                        title="Move down"
                        onclick={() => onMoveQueue(i, i + 1)}
                      >
                        <ArrowDown size={11} aria-hidden="true" />
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="gp-icon-btn shrink-0"
                      data-size="sm"
                      disabled={steeringIndex !== null}
                      aria-label="Remove queued message #{i + 1}"
                      title="Remove from queue"
                      onclick={() => onUnqueue(i)}
                    >
                      <X size={11} aria-hidden="true" />
                    </button>
                  </div>
                </div>
              {/if}
            </li>
          {/each}
        </ul>
      </div>
    {/if}
    {#if pendingHandoff}
      {@const handoffHarness = findHarness(pendingHandoff.agent, maviStore.harnesses)}
      <div class="mavi-handoff gp-notice flex items-center gap-2" data-tone="info">
        <span class="text-xs text-textPrimary min-w-0 flex-1 truncate">
          {#if handoffHarness.id === pendingHandoff.agent}
            {handoffHarness.terminalFallback
              ? `Hand off to ${handoffHarness.label}`
              : `New ${handoffHarness.label} thread`}{pendingHandoff.model ? ` · ${pendingHandoff.model}` : ""}
          {:else}
            {pendingHandoff.agent === "agy"
              ? "Hand off to Antigravity"
              : pendingHandoff.agent === "codex"
                ? "New Codex thread"
                : pendingHandoff.agent.startsWith("acp:")
                  ? `New ${maviStore.backends.find((b) => b.backend === "acp" && b.launcher_id === pendingHandoff.agent.slice(4))?.label ?? pendingHandoff.agent.slice(4)} thread`
                  : "New Claude Code thread"}{pendingHandoff.model ? ` · ${pendingHandoff.model}` : ""}
          {/if}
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
        listboxId={comboboxIds.listboxId}
        optionId={comboboxIds.optionId}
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
          aria-label="Attach files"
          aria-hidden="true"
          tabindex="-1"
          onchange={handleFileInputChange}
        />
        <textarea
          bind:this={field}
          bind:value={text}
          rows="1"
          class="mavi-input {textClass} text-textPrimary"
          placeholder={effectivePlaceholder}
          aria-label="Message to the agent"
          {...comboboxAttrs}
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
              disabledReason={modeSwitchDisabledReason}
              busy={changingMode}
              testId="mavi-composer-mode-pill"
              onSelect={handleChangeMode}
            />
          {/if}
          {#if onChangeModel}
            <MaviModelPicker
              {model}
              place="above"
              disabled={disabled || nonClaudeBackend}
              disabledReason={nonClaudeBackend ? "Live model switching is available for Claude threads only." : undefined}
              busy={changingModel}
              testId="mavi-composer-model-pill"
              onSelect={handleChangeModel}
            />
          {/if}
          {#if onChangeEffort}
            <MaviEffortPicker
              {effort}
              place="above"
              disabled={disabled || nonClaudeBackend || perTurnEffortActive === false}
              disabledReason={effortDisabledReason}
              busy={changingEffort}
              testId="mavi-composer-effort-pill"
              onSelect={handleChangeEffort}
            />
          {/if}
          <div class="flex items-center gap-0.5 shrink-0">
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              disabled={disabled || !supportsAttachments}
              aria-label="Attach files"
              title={supportsAttachments ? "Attach files (/attach)" : "This backend does not support file attachments yet"}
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
            <ArrowUp size={12} aria-hidden="true" /> {queueing ? "Queue" : "Send"}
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
  .mavi-queue-list-expanded {
    max-height: 220px;
    overflow-y: auto;
    gap: 6px;
  }
  .mavi-queue-item {
    padding: 3px 4px;
    border-radius: var(--gp-r-sm);
  }
  .mavi-queue-item-expanded {
    padding: 6px 8px;
    background: rgb(var(--c-surface-elevated, var(--c-surface)) / 0.75);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-queue-editor {
    resize: vertical;
    min-height: 60px;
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
