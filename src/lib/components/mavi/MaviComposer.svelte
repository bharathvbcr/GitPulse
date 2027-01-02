<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Writes the next turn. Supports Enter-to-send (Shift+Enter for new line) or
   * Cmd/Ctrl+Enter-to-send (Enter for new line), plus `/`, `@`, and `&`
   * trigger menus above the composer. While a turn runs, what is sent waits
   * in a visible queue (editable, movable, removable) and goes as one turn when the agent is
   * free; nothing is pasted into a busy agent. Stop interrupts the turn; Esc
   * closes an open trigger menu first, or stops when the composer is empty.
   *
   * The text is the thread's draft, held by the store, so switching threads
   * neither carries it to another thread nor loses it.
   */
  import { onDestroy, tick, untrack } from "svelte";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronUp from "@lucide/svelte/icons/chevron-up";
  import Paperclip from "@lucide/svelte/icons/paperclip";
  import Pencil from "@lucide/svelte/icons/pencil";
  import Square from "@lucide/svelte/icons/square";
  import X from "@lucide/svelte/icons/x";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import { hostPlatform } from "../../stores/platformStore";
  import { isTauri } from "../../platform";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { listRepoFiles, peekRepoListing } from "../../files/repoListing";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { EFFORT_LEVELS, HANDOFF_MODEL_CHOICES, type EffortLevel } from "../../terminal/agentDefaults";
  import { describeError } from "../../ui/copy/describeFailure";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { extractClipboardImageFiles } from "../../mavi/attachments";
  import { acpLaunchers } from "../../mavi/launchers.svelte";
  import { maviClient, type MaviModeId } from "../../mavi/client";
  import type { MaviAttachmentDraft, MaviBackend, MaviProjectCommand } from "../../mavi/types";
  import {
    agentSlashCommands,
    applyTriggerReplacement,
    buildAgentModelOptions,
    createProjectCommandLoader,
    createRepoFileTriggerLoader,
    detectTrigger,
    failedAgentCatalogLaunchers,
    filterAgentModels,
    filterRepoFiles,
    filterSlashCommands,
    formatAgentCatalogError,
    orderSlashCommandsForMenu,
    remoteFileTargetKey,
    triggerOptionId,
    type AgentModelOption,
    type MaviAgentKind,
    type RuntimeSlashCatalog,
    type RemoteFileTarget,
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
    backend = "claude",
    onChangeMode,
    model = null,
    availableModels = [],
    onChangeModel,
    effort = null,
    onChangeEffort,
    placeholder = "Ask for a change… / commands · @ files · & agents",
    sendKey = "enter",
    textSize = "md",
    repoPath = null,
    remoteTarget = null,
    commandRoot = null,
    listedCommands = null,
    touchedFiles = [],
    pendingHandoff = null,
    claude = true,
    attachmentsNote = null,
    canSteer = false,
    steerNote = null,
    onSend,
    onSteer,
    onSteerQueued,
    onStop,
    onUnqueue,
    onEditQueued,
    threadKey = null,
    onLeaveQueueEdit,
    onMoveQueued,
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
    /** The thread's agent, for what the mode pill says. */
    backend?: MaviBackend;
    onChangeMode?: (mode: MaviModeId, acknowledged: boolean) => Promise<void>;
    /** The thread's model; `null` is the agent's own default. */
    model?: string | null;
    /** Models advertised by the running backend (e.g. an ACP agent). */
    availableModels?: readonly string[];
    /** Given only for an agent that can change model while running. */
    onChangeModel?: (model: string | null) => Promise<void>;
    /** The thread's reasoning effort; `null` is the agent's own default. */
    effort?: EffortLevel | null;
    /** Given only for an agent that can change reasoning effort while running. */
    onChangeEffort?: (effort: EffortLevel | null) => Promise<void>;
    placeholder?: string;
    sendKey?: "enter" | "mod_enter";
    textSize?: "sm" | "md" | "lg";
    repoPath?: string | null;
    /** SSH host/dir target when the thread runs remotely, so `@` lists remote files. */
    remoteTarget?: RemoteFileTarget | null;
    /** The checkout whose Claude Code commands and skills `/` offers; null when the agent cannot run them or it is not on this computer. */
    commandRoot?: string | null;
    /** What the running agent said it offers. */
    listedCommands?: RuntimeSlashCatalog | null;
    touchedFiles?: readonly string[];
    /** The agent picked with `&`, by the name its button says. */
    pendingHandoff?: { agent: MaviAgentKind; label: string; model: string | null } | null;
    /** The thread runs Claude Code, which some commands need. */
    claude?: boolean;
    /** Why this thread's agent takes no files, or null when it does. */
    attachmentsNote?: string | null;
    /** Whether the running turn accepts mid-turn steering right now (Codex while working). */
    canSteer?: boolean;
    /** Why mid-turn steering is unavailable for this agent, or null when it is supported. */
    steerNote?: string | null;
    onSend: (text: string, attachments?: readonly MaviAttachmentDraft[]) => Promise<void>;
    onSteer?: (text: string, attachments?: readonly MaviAttachmentDraft[]) => Promise<void>;
    onSteerQueued?: (index: number) => Promise<void>;
    onStop: () => Promise<void>;
    onUnqueue: (index: number) => void;
    onEditQueued?: (index: number, text: string) => void;
    /** The thread this composer writes for, named when it leaves: the page may show another one by then. */
    threadKey?: string | null;
    /** The composer went away while a queued message was being rewritten: the words it held. */
    onLeaveQueueEdit?: (threadKey: string, words: string) => void;
    onMoveQueued?: (from: number, to: number) => void;
    onReviewApproval: () => void;
    onSlashAction?: (actionId: string) => void;
    onPickAgentModel?: (option: AgentModelOption) => void;
    onConfirmHandoff?: () => void;
    onDismissHandoff?: () => void;
  } = $props();

  // Justified: the draft is read once; this composer is keyed by thread, so a
  // new thread mounts a new composer with its own draft.
  // svelte-ignore state_referenced_locally
  let text = $state(draft);
  // Justified: keyed by thread, as above, so this composer's thread never changes.
  // svelte-ignore state_referenced_locally
  const ownKey = threadKey;
  let caret = $state(0);
  let dismissedKey = $state<string | null>(null);
  let selectedIndex = $state(0);
  let error = $state<string | null>(null);
  let sending = $state(false);
  let changingMode = $state(false);
  let changingModel = $state(false);
  let changingEffort = $state(false);
  // Justified: read once, as the draft is, so a model typed at start stays
  // pickable after a switch away from it.
  // svelte-ignore state_referenced_locally
  const startModel = model;
  let modelChoices = $derived([
    ...new Set([
      ...(availableModels.length > 0
        ? availableModels
        : backend === "claude"
          ? (HANDOFF_MODEL_CHOICES.claude?.model ?? [])
          : backend === "codex"
            ? (HANDOFF_MODEL_CHOICES.codex?.model ?? [])
            : []),
      ...[startModel, model].filter((m) => m !== null),
    ]),
  ]);
  let field: HTMLTextAreaElement | undefined = $state();
  let fileInputEl: HTMLInputElement | undefined = $state();
  /** The queued message being rewritten, with the words it held when that began. */
  let editing = $state<{ index: number; original: string; text: string } | null>(null);
  let queueList: HTMLUListElement | undefined = $state();
  let dragDepth = 0;
  let localDragOver = $state(false);

  let repoFiles = $state<readonly string[]>([]);
  let filesLoading = $state(false);
  let filesError = $state<string | null>(null);
  let modelsRequested = false;

  const remoteFileCache = new Map<string, readonly string[]>();
  let fileSourceKey = $derived(remoteTarget ? remoteFileTargetKey(remoteTarget) : repoPath);

  const repoFileLoader = createRepoFileTriggerLoader({
    list: async (key, options) => {
      if (remoteTarget && remoteFileTargetKey(remoteTarget) === key) {
        const res = await maviClient.listRemoteFiles(remoteTarget.host, remoteTarget.dir, remoteTarget.runnerId);
        remoteFileCache.set(key, res.files);
        return res.files;
      }
      return listRepoFiles(key, options);
    },
    peek: (key) =>
      remoteTarget && remoteFileTargetKey(remoteTarget) === key
        ? (remoteFileCache.get(key) ?? null)
        : peekRepoListing(key),
    describeError: (err) => describeError(err, "files"),
    onChange: (state) => {
      repoFiles = state.files;
      filesLoading = state.loading;
      filesError = state.error;
    },
  });

  let projectCommands = $state<readonly MaviProjectCommand[]>([]);
  let projectCommandsError = $state<string | null>(null);
  const syncProjectCommands = createProjectCommandLoader({
    list: maviClient.listCommands,
    describeError: (err) => describeError(err, "mavi-commands"),
    onChange: (state) => {
      projectCommands = state.commands;
      projectCommandsError = state.error;
    },
  });

  let textClass = $derived(textSize === "sm" ? "text-xs" : textSize === "lg" ? "text-base" : "text-sm");
  let modChord = $derived(shortcutTextLabel("⌘↵", $hostPlatform.os));
  let steerChord = $derived(sendKey === "mod_enter" ? shortcutTextLabel("⇧⌘↵", $hostPlatform.os) : modChord);
  let hintText = $derived.by(() => {
    if (working && canSteer && onSteer) {
      if (sendKey === "mod_enter") {
        return `${steerChord} sends now · ${modChord} queues · Esc stops`;
      }
      return `${steerChord} sends now · Enter queues · Shift+Enter new line · Esc stops`;
    }
    if (sendKey === "mod_enter") {
      return working ? `${modChord} queues · Enter new line · Esc stops` : `${modChord} sends · Enter new line`;
    }
    return working ? "Enter queues · Shift+Enter new line · Esc stops" : "Enter sends · Shift+Enter new line";
  });
  let sendTitle = $derived.by(() => {
    const keyLabel = sendKey === "mod_enter" ? modChord : "Enter";
    return working ? `Queue for when this turn ends (${keyLabel})` : `Send (${keyLabel})`;
  });
  let steerTitle = $derived(`Send now into the running turn (${steerChord})`);

  let rawTrigger = $derived(disabled ? null : detectTrigger(text, caret));
  let activeTrigger = $derived(
    rawTrigger && `${rawTrigger.kind}:${rawTrigger.start}` !== dismissedKey ? rawTrigger : null,
  );

  let claudeCatalogState = $derived($agentModelCatalogs.claude);
  let agyCatalogState = $derived($agentModelCatalogs.agy);
  let modelsLoading = $derived(
    claudeCatalogState?.status === "loading" || agyCatalogState?.status === "loading",
  );
  let modelsError = $derived(
    formatAgentCatalogError({ claude: claudeCatalogState, agy: agyCatalogState }),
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
    return buildAgentModelOptions({ claude: claudeModels, agy: agyModels, codex: [], acp: acpLaunchers.profiles });
  });

  let agentCommands = $derived(agentSlashCommands(projectCommands, listedCommands));
  // The agent reads a command only at the start of a message.
  let leadingSlash = $derived(activeTrigger?.kind === "/" && !text.slice(0, activeTrigger.start).trim());
  let slashCommands = $derived(
    activeTrigger?.kind === "/"
      ? orderSlashCommandsForMenu(
          filterSlashCommands(
            activeTrigger.query,
            { inThread: true, working, local: !remote, claude },
            leadingSlash ? agentCommands : [],
          ),
        )
      : [],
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
  // The message box is a combobox only while the menu is open: at any other time it is a
  // plain multi-line text box, and is announced as one.
  const uid = $props.id();
  const triggerListId = `${uid}-trigger`;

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
    repoFileLoader.syncRepo(fileSourceKey);
    if (activeTrigger?.kind === "@") {
      repoFileLoader.ensure(fileSourceKey);
    }
  });

  $effect(() => {
    void syncProjectCommands(commandRoot, leadingSlash);
  });

  $effect(() => {
    if (activeTrigger?.kind === "&" && !modelsRequested) {
      modelsRequested = true;
      void acpLaunchers.load();
      void loadAgentModels("claude");
      void loadAgentModels("agy");
    }
  });

  function handleRetryFiles() {
    repoFileLoader.retry(fileSourceKey);
  }

  function handleRetryModels() {
    const failed = failedAgentCatalogLaunchers({ claude: claudeCatalogState, agy: agyCatalogState });
    const targets = failed.length > 0 ? failed : (["claude", "agy"] as const);
    for (const launcher of targets) {
      void loadAgentModels(launcher, true);
    }
  }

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
      // The action goes last: a dialog it opens must take focus after the box
      // has it back, or the keys typed next still go to this draft.
      void applyReplacement("").then(() => onSlashAction?.(cmd.id));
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
      onPickAgentModel(opt);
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
    if (attachmentsNote) {
      error = attachmentsNote;
      return;
    }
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
    if (attachmentsNote) {
      error = attachmentsNote;
      return;
    }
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

  async function steer() {
    const value = text.trim();
    const sentAttachments = [...attachments];
    if (!onSteer || !canSteer || !working || (!value && sentAttachments.length === 0) || sending || disabled) return;
    sending = true;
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
      sending = false;
    }
  }

  async function steerQueued(index: number) {
    if (!onSteerQueued || !canSteer || !working || sending || disabled) return;
    sending = true;
    error = null;
    try {
      await onSteerQueued(index);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      sending = false;
    }
  }

  // The queue can go out while one of its messages is being rewritten. The
  // agent then got the old words, so the new ones move to the composer.
  $effect(() => {
    const items = queue;
    untrack(() => {
      const open = editing;
      if (!open || items[open.index] === open.original) return;
      editing = null;
      const words = open.text.trim();
      if (!words || words === open.original.trim()) return;
      text = text.trim() ? `${text}\n\n${words}` : words;
      onDraft?.(text);
      void tick().then(fit);
    });
  });

  // Another thread is shown, or the agent ended: the new words join the thread's draft.
  onDestroy(() => {
    const words = editing?.text.trim();
    if (ownKey && words && words !== editing?.original.trim()) onLeaveQueueEdit?.(ownKey, words);
  });

  function startEditQueued(index: number) {
    const original = queue[index] ?? "";
    editing = { index, original, text: original };
    void tick().then(() => queueList?.querySelector("textarea")?.focus());
  }

  function finishEditQueued(save: boolean) {
    const open = editing;
    if (!open) return;
    editing = null;
    if (save) onEditQueued?.(open.index, open.text);
    void tick().then(() => queueList?.querySelector<HTMLElement>(`[data-queue-edit="${open.index}"]`)?.focus());
  }

  /** Focus goes with the message, so a second press moves the same one again. */
  function moveQueued(from: number, to: number) {
    onMoveQueued?.(from, to);
    void tick().then(() => {
      const buttons = queueList?.querySelectorAll<HTMLButtonElement>(`[data-queue-move="${to}"]`) ?? [];
      const [up, down] = buttons;
      const same = to < from ? up : down;
      (same?.disabled ? (same === up ? down : up) : same)?.focus();
    });
  }

  function onQueueEditKeydown(event: KeyboardEvent) {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Escape") {
      event.preventDefault();
      finishEditQueued(false);
    } else if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      finishEditQueued(true);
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

  async function handleChangeModel(select: HTMLSelectElement) {
    if (!onChangeModel || changingModel) return;
    changingModel = true;
    error = null;
    try {
      await onChangeModel(select.value || null);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      // What the agent runs now, which a refusal left as it was.
      select.value = model ?? "";
      changingModel = false;
    }
  }

  async function handleChangeEffort(select: HTMLSelectElement) {
    if (!onChangeEffort || changingEffort) return;
    changingEffort = true;
    error = null;
    try {
      await onChangeEffort((select.value || null) as EffortLevel | null);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      // What the agent runs now, which a refusal left as it was.
      select.value = effort ?? "";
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
      if (working && canSteer && onSteer) {
        const isSteerKey =
          sendKey === "mod_enter"
            ? (event.metaKey || event.ctrlKey) && event.shiftKey && !event.altKey
            : (event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey;
        if (isSteerKey) {
          event.preventDefault();
          void steer();
          return;
        }
      }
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

  /** Empties the box if it still holds exactly what was given to another agent. */
  export function clearIf(given: string) {
    if (!given.trim() || text.trim() !== given.trim()) return;
    text = "";
    caret = 0;
    onDraft?.("");
    queueMicrotask(fit);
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
          <span>{working && canSteer && onSteerQueued ? "Sends when this turn ends · or Send now" : "Sends when this turn ends"}</span>
        </div>
        <ul bind:this={queueList} class="mavi-queue-list" aria-label="Queued messages">
          {#each queue as item, i (i)}
            {@const qAtts = queuedAttachments[i] ?? []}
            {#if editing?.index === i}
              <li class="mavi-queue-item grid gap-1.5 text-meta">
                <textarea
                  bind:value={editing.text}
                  rows="3"
                  class="gp-field-multi w-full text-xs"
                  aria-label="Edit queued message #{i + 1}"
                  onkeydown={onQueueEditKeydown}
                ></textarea>
                <div class="flex items-center justify-end gap-1.5">
                  <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => finishEditQueued(false)}>Cancel</button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={!editing.text.trim() && qAtts.length === 0}
                    title="Save ({modChord})"
                    onclick={() => finishEditQueued(true)}
                  >
                    Save
                  </button>
                </div>
              </li>
            {:else}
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
                {#if working && canSteer && onSteerQueued}
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-variant="secondary"
                    data-size="sm"
                    data-queue-steer={i}
                    disabled={editing !== null || sending || disabled}
                    aria-label="Send queued message #{i + 1} now"
                    title="Send now into the running turn"
                    onclick={() => void steerQueued(i)}
                  >
                    Send now
                  </button>
                {/if}
                {#if onEditQueued}
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    data-size="sm"
                    data-queue-edit={i}
                    disabled={editing !== null}
                    aria-label="Edit queued message #{i + 1}"
                    title="Edit"
                    onclick={() => startEditQueued(i)}
                  >
                    <Pencil size={11} aria-hidden="true" />
                  </button>
                {/if}
                {#if onMoveQueued && queue.length > 1}
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    data-size="sm"
                    data-queue-move={i}
                    disabled={editing !== null || i === 0}
                    aria-label="Move queued message #{i + 1} up"
                    title="Move up"
                    onclick={() => moveQueued(i, i - 1)}
                  >
                    <ChevronUp size={11} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    data-size="sm"
                    data-queue-move={i}
                    disabled={editing !== null || i === queue.length - 1}
                    aria-label="Move queued message #{i + 1} down"
                    title="Move down"
                    onclick={() => moveQueued(i, i + 1)}
                  >
                    <ChevronDown size={11} aria-hidden="true" />
                  </button>
                {/if}
                <button
                  class="gp-icon-btn shrink-0"
                  data-size="sm"
                  disabled={editing !== null}
                  aria-label="Remove queued message #{i + 1}"
                  title="Remove from queue"
                  onclick={() => onUnqueue(i)}
                >
                  <X size={11} aria-hidden="true" />
                </button>
              </li>
            {/if}
          {/each}
        </ul>
      </div>
    {/if}
    {#if pendingHandoff}
      <div class="mavi-handoff gp-notice flex items-center gap-2" data-tone="info">
        <span class="text-xs text-textPrimary min-w-0 flex-1 truncate">
          {pendingHandoff.agent === "agy" ? "Hand off to Antigravity" : `New ${pendingHandoff.label} thread`}{pendingHandoff.model ? ` · ${pendingHandoff.model}` : ""}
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
        listboxId={triggerListId}
        commands={slashCommands}
        commandsError={leadingSlash ? projectCommandsError : null}
        files={matchedFiles}
        {filesLoading}
        {filesError}
        agentModels={matchedModels}
        {modelsLoading}
        {modelsError}
        selectedIndex={effectiveSelectedIndex}
        onSelectCommand={handleSelectCommand}
        onSelectFile={handleSelectFile}
        onSelectAgentModel={handleSelectAgentModel}
        onRetryFiles={handleRetryFiles}
        onRetryModels={handleRetryModels}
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
          role={activeTrigger ? "combobox" : undefined}
          aria-haspopup={activeTrigger ? "listbox" : undefined}
          aria-autocomplete={activeTrigger ? "list" : undefined}
          aria-expanded={activeTrigger ? true : undefined}
          aria-controls={activeTrigger ? triggerListId : undefined}
          aria-activedescendant={activeTrigger && itemCount > 0 ? triggerOptionId(triggerListId, effectiveSelectedIndex) : undefined}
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
        <div class="mavi-composer-bar flex items-center gap-1.5 pt-1">
          {#if onChangeMode}
            <MaviModePicker
              {mode}
              place="above"
              requireBypassAck={true}
              {remote}
              {backend}
              {disabled}
              busy={changingMode}
              testId="mavi-composer-mode-pill"
              onSelect={handleChangeMode}
            />
          {/if}
          {#if onChangeModel}
            <select
              class="gp-select text-meta min-w-0 max-w-36"
              data-size="sm"
              data-testid="mavi-composer-model"
              aria-label="Model"
              title="The model this thread uses from its next request on"
              value={model ?? ""}
              disabled={disabled || changingModel}
              onchange={(event) => void handleChangeModel(event.currentTarget)}
            >
              <option value="">Default model</option>
              {#each modelChoices as choice (choice)}
                <option value={choice}>{choice}</option>
              {/each}
            </select>
          {/if}
          {#if onChangeEffort}
            <select
              class="gp-select text-meta min-w-0 max-w-28"
              data-size="sm"
              data-testid="mavi-composer-effort"
              aria-label="Reasoning effort"
              title="The reasoning effort this thread uses from its next request on"
              value={effort ?? ""}
              disabled={disabled || changingEffort}
              onchange={(event) => void handleChangeEffort(event.currentTarget)}
            >
              <option value="">Default effort</option>
              {#each EFFORT_LEVELS as level (level)}
                <option value={level}>{level}</option>
              {/each}
            </select>
          {/if}
          <div class="flex items-center gap-0.5 shrink-0">
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              disabled={disabled || !!attachmentsNote}
              aria-label="Attach files"
              title={attachmentsNote ?? "Attach files (/attach)"}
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
          <span class="mavi-hint text-micro text-textMuted truncate min-w-0">{hintText}</span>
          <span class="ml-auto"></span>
          {#if working}
            <button class="gp-btn shrink-0" data-variant="secondary" onclick={stop} title="Stop this turn">
              <Square size={11} aria-hidden="true" /> Stop
            </button>
          {/if}
          {#if working && canSteer && onSteer}
            <button
              type="button"
              class="gp-btn shrink-0"
              data-variant="secondary"
              data-testid="mavi-composer-steer"
              disabled={disabled || sending || (!text.trim() && attachments.length === 0)}
              onclick={() => void steer()}
              title={steerTitle}
            >
              <ArrowUp size={12} aria-hidden="true" /> Send now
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
        {#if working && !canSteer && steerNote}
          <p class="text-micro text-textMuted pt-1" data-testid="mavi-composer-steer-note">{steerNote}</p>
        {/if}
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
  /* The pane is the container: beside others it is too narrow for one row. */
  @container (max-width: 460px) {
    .mavi-hint {
      display: none;
    }
    .mavi-composer-bar {
      flex-wrap: wrap;
    }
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
