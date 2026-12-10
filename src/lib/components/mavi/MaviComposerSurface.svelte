<script lang="ts">
  /**
   * Shared composer surface for Mavi's active-thread composer and new-thread
   * start card. Owns the trigger state machine (`/`, `@`, `&`), keyboard
   * guards (IME composition, full Enter modifier checks, Escape dismissal),
   * repo file and agent model loading, HTML5 drag-and-drop with window reset
   * listeners, clipboard image paste, attachment bar, hidden file input, and
   * auto-resizing textarea.
   *
   * Parent surfaces supply their distinct control bars via the `toolbar`
   * snippet and optional inline card footer via `footer`.
   */
  import { tick, untrack, type Snippet } from "svelte";
  import { isTauri } from "../../platform";
  import { listRepoFiles, peekRepoListing } from "../../files/repoListing";
  import {
    agentModelCatalogs,
    loadAgentModels,
    type CatalogState,
  } from "../../terminal/agentModelCatalog";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { extractClipboardImageFiles } from "../../mavi/attachments";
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
  import {
    classifyComposerKeydown,
    fetchRepoFilesRetainingCache,
    requestAgentModelCatalogs,
    resolveActiveTrigger,
    triggerKey,
  } from "../../mavi/composerSurface";
  import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
  import MaviTriggerMenu from "./MaviTriggerMenu.svelte";

  export interface ComposerSurfaceContext {
    readonly agentModelOptions: readonly AgentModelOption[];
    readonly modelsLoading: boolean;
    readonly claudeCatalogState: CatalogState | undefined;
    readonly agyCatalogState: CatalogState | undefined;
  }

  let {
    value = $bindable(""),
    placement = "above",
    rows = 1,
    minHeightPx = 0,
    textareaClass = "",
    cardClass = "",
    dropClass = "",
    disabledClass = "",
    placeholder = "",
    ariaLabel = "Message",
    inThread = false,
    working = false,
    disabled = false,
    sendKey = "enter",
    repoPath = null,
    touchedFiles = [],
    attachments = [],
    dropActive = false,
    onValueChange,
    onSubmit,
    onEscapeEmpty,
    onSlashAction,
    onPickAgentModel,
    onPickFiles,
    onDropPaths,
    onDropFiles,
    onRemoveAttachment,
    toolbar,
    footer,
  }: {
    value?: string;
    placement?: "above" | "below";
    rows?: number;
    minHeightPx?: number;
    textareaClass?: string;
    cardClass?: string;
    dropClass?: string;
    disabledClass?: string;
    placeholder?: string;
    ariaLabel?: string;
    inThread?: boolean;
    working?: boolean;
    disabled?: boolean;
    sendKey?: "enter" | "mod_enter";
    repoPath?: string | null;
    touchedFiles?: readonly string[];
    attachments?: readonly MaviAttachmentDraft[];
    dropActive?: boolean;
    onValueChange?: (next: string) => void;
    onSubmit?: () => void | Promise<void>;
    onEscapeEmpty?: () => void | Promise<void>;
    onSlashAction?: (actionId: string) => void;
    onPickAgentModel?: (agent: "claude" | "agy", model: string | null) => void;
    onPickFiles?: () => Promise<void>;
    onDropPaths?: (paths: readonly string[]) => Promise<void>;
    onDropFiles?: (files: FileList | readonly File[]) => Promise<void>;
    onRemoveAttachment?: (id: string) => void;
    toolbar: Snippet<[ComposerSurfaceContext]>;
    footer?: Snippet;
  } = $props();

  let caret = $state(untrack(() => value.length));
  let dismissedKey = $state<string | null>(null);
  let selectedIndex = $state(0);
  let field: HTMLTextAreaElement | undefined = $state();
  let fileInputEl: HTMLInputElement | undefined = $state();
  let dragDepth = 0;
  let localDragOver = $state(false);

  let repoFiles = $state<readonly string[]>([]);
  let filesLoading = $state(false);
  let loadedRepoPath = "";
  let modelsRequested = false;

  let rawTrigger = $derived(disabled ? null : detectTrigger(value, caret));
  let activeTrigger = $derived(resolveActiveTrigger(rawTrigger, dismissedKey));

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

  let surfaceContext = $derived<ComposerSurfaceContext>({
    agentModelOptions,
    modelsLoading,
    claudeCatalogState,
    agyCatalogState,
  });

  let slashCommands = $derived(
    activeTrigger?.kind === "/" ? filterSlashCommands(activeTrigger.query, { inThread, working }) : [],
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
    if (caret > value.length) caret = value.length;
  });

  $effect(() => {
    const path = repoPath;
    if (path !== loadedRepoPath) {
      loadedRepoPath = "";
      filesLoading = false;
      repoFiles = path ? (peekRepoListing(path) ?? []) : [];
    }
    if (activeTrigger?.kind === "@" && path && loadedRepoPath !== path) {
      loadedRepoPath = path;
      void fetchRepoFilesRetainingCache(path, {
        peek: peekRepoListing,
        list: listRepoFiles,
        onSeed: (files) => {
          if (repoPath === path) repoFiles = files;
        },
        onResolved: (files) => {
          repoFiles = files;
        },
        onLoadingChange: (loading) => {
          filesLoading = loading;
        },
        isCurrentPath: (candidate) => repoPath === candidate,
      });
    }
  });

  $effect(() => {
    if (activeTrigger?.kind === "&") {
      ensureAgentCatalogs();
    }
  });

  function syncCaret() {
    if (!field) return;
    caret = field.selectionStart ?? value.length;
  }

  /** Grows the textarea with its text, up to a limit, then it scrolls. */
  export function fit() {
    if (!field) return;
    field.style.height = "auto";
    const capped = Math.min(field.scrollHeight, 240);
    field.style.height = `${minHeightPx > 0 ? Math.max(minHeightPx, capped) : capped}px`;
  }

  export function focus() {
    field?.focus();
  }

  export function ensureAgentCatalogs() {
    if (modelsRequested) return;
    modelsRequested = true;
    void requestAgentModelCatalogs(loadAgentModels);
  }

  export function getAgentModelOptions(): readonly AgentModelOption[] {
    return agentModelOptions;
  }

  async function applyReplacement(replacement: string) {
    if (!activeTrigger) return;
    const res = applyTriggerReplacement(value, activeTrigger, replacement);
    value = res.text;
    caret = res.caret;
    dismissedKey = null;
    onValueChange?.(value);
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
        value = "";
        caret = 0;
        dismissedKey = null;
        onValueChange?.("");
        void tick().then(() => {
          field?.focus();
          fit();
        });
        return;
      }
      if (cmd.id === "attach") {
        void applyReplacement("");
        void openFilePicker();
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

  export async function insertTrigger(ch: TriggerKind) {
    if (disabled) return;
    const start = field?.selectionStart ?? value.length;
    const end = field?.selectionEnd ?? start;
    const needSpace = start > 0 && !/\s/.test(value[start - 1]);
    const inserted = `${needSpace ? " " : ""}${ch}`;
    value = `${value.slice(0, start)}${inserted}${value.slice(end)}`;
    const nextCaret = start + inserted.length;
    caret = nextCaret;
    dismissedKey = null;
    onValueChange?.(value);
    await tick();
    if (field) {
      field.focus();
      field.setSelectionRange(nextCaret, nextCaret);
    }
    fit();
  }

  export async function openFilePicker() {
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

  function onKeydown(event: KeyboardEvent) {
    const action = classifyComposerKeydown(event, {
      activeTrigger,
      itemCount,
      sendKey,
      working,
      text: value,
      attachmentCount: attachments.length,
    });

    switch (action.kind) {
      case "ignore":
        return;
      case "nav_down":
        event.preventDefault();
        selectedIndex = (effectiveSelectedIndex + 1) % itemCount;
        return;
      case "nav_up":
        event.preventDefault();
        selectedIndex = (effectiveSelectedIndex - 1 + itemCount) % itemCount;
        return;
      case "dismiss_trigger":
        event.preventDefault();
        dismissedKey = action.dismissedKey;
        return;
      case "select_trigger":
        event.preventDefault();
        selectActiveItem();
        return;
      case "submit":
        event.preventDefault();
        void onSubmit?.();
        return;
      case "escape_empty":
        if (onEscapeEmpty) {
          event.preventDefault();
          void onEscapeEmpty();
        }
        return;
    }
  }
</script>

<svelte:window ondragend={resetDrag} ondrop={resetDrag} onblur={resetDrag} />

<div class="relative w-full">
  <MaviTriggerMenu
    trigger={activeTrigger}
    {placement}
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
      if (activeTrigger) dismissedKey = triggerKey(activeTrigger);
    }}
  />
  <!-- Justified: HTML5 drag-and-drop dropzone on the composer card container; interactive controls sit inside. -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class={[cardClass, (dropActive || localDragOver) && dropClass, disabled && disabledClass]}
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
        <MaviAttachmentBar {attachments} root={repoPath} onRemove={onRemoveAttachment} />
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
      bind:value
      {rows}
      class={textareaClass}
      {placeholder}
      aria-label={ariaLabel}
      {disabled}
      onkeydown={onKeydown}
      onkeyup={syncCaret}
      onclick={syncCaret}
      onfocus={syncCaret}
      onselect={syncCaret}
      onpaste={handlePaste}
      onblur={() => {
        if (activeTrigger) dismissedKey = triggerKey(activeTrigger);
      }}
      oninput={() => {
        syncCaret();
        fit();
        onValueChange?.(value);
      }}
    ></textarea>
    {@render toolbar(surfaceContext)}
    {#if footer}
      {@render footer()}
    {/if}
  </div>
</div>
