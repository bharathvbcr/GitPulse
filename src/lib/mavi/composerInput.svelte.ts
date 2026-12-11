/**
 * Shared Svelte 5 rune controllers for Mavi's message composers
 * (`MaviComposer` and `MaviNewThread`).
 *
 * Consolidates trigger menu state (`/`, `@`, `&`), repository file listing
 * hydration and stale-response guarding, agent model catalog loading, textarea
 * auto-resize, keydown handling (IME-first and full modifier guards), and
 * drag-and-drop / paste attachment handling.
 */
import { tick } from "svelte";
import { fromStore } from "svelte/store";
import { listRepoFiles, peekRepoListing } from "../files/repoListing";
import { agentModelCatalogs, loadAgentModels, type CatalogState } from "../terminal/agentModelCatalog";
import { terminalDropZones } from "../terminal/dropZoneRegistry";
import { extractClipboardImageFiles } from "./attachments";
import {
  applyTriggerReplacement,
  buildAgentModelOptions,
  detectTrigger,
  filterAgentModels,
  filterRepoFiles,
  filterSlashCommands,
  type ActiveTrigger,
  type AgentModelOption,
  type SlashCommandItem,
  type TriggerKind,
} from "./composerTriggers";

export interface ComposerInputOptions {
  getText: () => string;
  setText: (next: string) => void;
  getField: () => HTMLTextAreaElement | undefined;
  getRepoPath: () => string | null;
  getSendKey: () => "enter" | "mod_enter";
  inThread: boolean;
  getWorking?: () => boolean;
  getDisabled?: () => boolean;
  getTouchedFiles?: () => readonly string[];
  hasAttachments?: () => boolean;
  initialCaret?: number;
  minHeight?: number;
  maxHeight?: number;
  onTextChange?: (next: string) => void;
  onSelectCommand: (cmd: SlashCommandItem) => void | Promise<void>;
  onSelectFile: (path: string) => void | Promise<void>;
  onSelectAgentModel: (opt: AgentModelOption) => void | Promise<void>;
  onSubmit: () => void | Promise<void>;
  onEscapeEmpty?: () => void | Promise<void>;
}

export interface ComposerInputController {
  caret: number;
  dismissedKey: string | null;
  selectedIndex: number;
  readonly repoFiles: readonly string[];
  readonly filesLoading: boolean;
  readonly rawTrigger: ActiveTrigger | null;
  readonly activeTrigger: ActiveTrigger | null;
  readonly claudeCatalogState: CatalogState | undefined;
  readonly agyCatalogState: CatalogState | undefined;
  readonly modelsLoading: boolean;
  readonly agentModelOptions: AgentModelOption[];
  readonly slashCommands: SlashCommandItem[];
  readonly matchedFiles: string[];
  readonly matchedModels: AgentModelOption[];
  readonly itemCount: number;
  readonly effectiveSelectedIndex: number;
  syncCaret: () => void;
  fit: () => void;
  applyReplacement: (replacement: string) => Promise<void>;
  insertTrigger: (ch: TriggerKind) => Promise<void>;
  selectActiveItem: () => void;
  dismissTrigger: () => void;
  resetTriggerState: () => void;
  ensureAgentCatalogs: () => void;
  onKeydown: (event: KeyboardEvent) => void;
  /** Runs the trigger/repo/catalog sync effects (invoked automatically via `$effect` in the browser). */
  syncEffects: () => void;
}

/**
 * Creates the reactive input, trigger menu, repository file listing, agent
 * model catalog, and keyboard controller shared by Mavi composers.
 */
export function createComposerInput(options: ComposerInputOptions): ComposerInputController {
  const minHeight = options.minHeight ?? 0;
  const maxHeight = options.maxHeight ?? 240;

  let caret = $state(options.initialCaret ?? 0);
  let dismissedKey = $state<string | null>(null);
  let selectedIndex = $state(0);
  let repoFiles = $state<readonly string[]>([]);
  let filesLoading = $state(false);

  let lastTriggerSignature = "";
  let lastRepoPath: string | null | undefined = undefined;
  let loadedRepoPath = "";
  let repoRequestId = 0;
  let modelsRequested = false;

  const catalogs = fromStore(agentModelCatalogs);

  function isDisabled(): boolean {
    return options.getDisabled?.() ?? false;
  }

  function isWorking(): boolean {
    return options.getWorking?.() ?? false;
  }

  function getRawTrigger(): ActiveTrigger | null {
    return isDisabled() ? null : detectTrigger(options.getText(), caret);
  }

  function getActiveTrigger(): ActiveTrigger | null {
    const raw = getRawTrigger();
    return raw && `${raw.kind}:${raw.start}` !== dismissedKey ? raw : null;
  }

  function getClaudeCatalogState(): CatalogState | undefined {
    return catalogs.current.claude;
  }

  function getAgyCatalogState(): CatalogState | undefined {
    return catalogs.current.agy;
  }

  function getModelsLoading(): boolean {
    return getClaudeCatalogState()?.status === "loading" || getAgyCatalogState()?.status === "loading";
  }

  function getAgentModelOptions(): AgentModelOption[] {
    const claudeState = getClaudeCatalogState();
    const agyState = getAgyCatalogState();
    const claudeModels =
      claudeState?.status === "ready" ? claudeState.catalog.models : claudeState?.previous?.models;
    const agyModels =
      agyState?.status === "ready" ? agyState.catalog.models : agyState?.previous?.models;
    return buildAgentModelOptions({ claude: claudeModels, agy: agyModels });
  }

  function getSlashCommands(): SlashCommandItem[] {
    const active = getActiveTrigger();
    return active?.kind === "/"
      ? filterSlashCommands(active.query, { inThread: options.inThread, working: isWorking() })
      : [];
  }

  function getMatchedFiles(): string[] {
    const active = getActiveTrigger();
    return active?.kind === "@"
      ? filterRepoFiles(repoFiles, active.query, options.getTouchedFiles?.())
      : [];
  }

  function getMatchedModels(): AgentModelOption[] {
    const active = getActiveTrigger();
    return active?.kind === "&" ? filterAgentModels(getAgentModelOptions(), active.query) : [];
  }

  function getItemCount(): number {
    const active = getActiveTrigger();
    if (!active) return 0;
    if (active.kind === "/") return getSlashCommands().length;
    if (active.kind === "@") return getMatchedFiles().length;
    return getMatchedModels().length;
  }

  function getEffectiveSelectedIndex(): number {
    const count = getItemCount();
    return count > 0 ? Math.min(selectedIndex, count - 1) : 0;
  }

  function syncTriggerSelection() {
    const active = getActiveTrigger();
    const sig = active ? `${active.kind}:${active.start}:${active.query}` : "";
    if (sig !== lastTriggerSignature) {
      lastTriggerSignature = sig;
      selectedIndex = 0;
    }
  }

  function syncDismissedTrigger() {
    if (!getRawTrigger()) dismissedKey = null;
  }

  function syncRepoFiles() {
    const path = options.getRepoPath();
    if (path !== lastRepoPath) {
      lastRepoPath = path;
      loadedRepoPath = "";
      repoRequestId += 1;
      repoFiles = path ? (peekRepoListing(path) ?? []) : [];
      filesLoading = false;
    }
    if (getActiveTrigger()?.kind === "@" && path && loadedRepoPath !== path) {
      loadedRepoPath = path;
      const reqId = ++repoRequestId;
      filesLoading = true;
      void listRepoFiles(path)
        .then((files) => {
          if (reqId === repoRequestId && options.getRepoPath() === path) {
            repoFiles = files;
          }
        })
        .catch(() => {
          /* keep whatever listing is already held */
        })
        .finally(() => {
          if (reqId === repoRequestId && options.getRepoPath() === path) {
            filesLoading = false;
          }
        });
    }
  }

  function ensureAgentCatalogs() {
    if (modelsRequested) return;
    modelsRequested = true;
    void loadAgentModels("claude").catch(() => {});
    void loadAgentModels("agy").catch(() => {});
  }

  function syncAgentCatalogs() {
    if (getActiveTrigger()?.kind === "&") ensureAgentCatalogs();
  }

  function syncEffects() {
    syncTriggerSelection();
    syncDismissedTrigger();
    syncRepoFiles();
    syncAgentCatalogs();
  }

  $effect(() => {
    syncTriggerSelection();
  });

  $effect(() => {
    syncDismissedTrigger();
  });

  $effect(() => {
    syncRepoFiles();
  });

  $effect(() => {
    syncAgentCatalogs();
  });

  function syncCaret() {
    const field = options.getField();
    if (!field) return;
    caret = field.selectionStart ?? options.getText().length;
  }

  /** Grows the textarea with its content up to `maxHeight`, respecting `minHeight`. */
  function fit() {
    const field = options.getField();
    if (!field) return;
    field.style.height = "auto";
    const bounded = Math.min(field.scrollHeight, maxHeight);
    const nextHeight = minHeight > 0 ? Math.max(minHeight, bounded) : bounded;
    field.style.height = `${nextHeight}px`;
  }

  async function applyReplacement(replacement: string) {
    const active = getActiveTrigger();
    if (!active) return;
    const res = applyTriggerReplacement(options.getText(), active, replacement);
    options.setText(res.text);
    caret = res.caret;
    dismissedKey = null;
    selectedIndex = 0;
    options.onTextChange?.(res.text);
    await tick();
    const field = options.getField();
    if (field) {
      field.focus();
      field.setSelectionRange(res.caret, res.caret);
    }
    fit();
  }

  async function insertTrigger(ch: TriggerKind) {
    if (isDisabled()) return;
    const field = options.getField();
    const currentText = options.getText();
    const start = field?.selectionStart ?? currentText.length;
    const end = field?.selectionEnd ?? start;
    const needSpace = start > 0 && !/\s/.test(currentText[start - 1]);
    const inserted = `${needSpace ? " " : ""}${ch}`;
    const nextText = `${currentText.slice(0, start)}${inserted}${currentText.slice(end)}`;
    options.setText(nextText);
    const nextCaret = start + inserted.length;
    caret = nextCaret;
    dismissedKey = null;
    selectedIndex = 0;
    options.onTextChange?.(nextText);
    await tick();
    const nextField = options.getField();
    if (nextField) {
      nextField.focus();
      nextField.setSelectionRange(nextCaret, nextCaret);
    }
    fit();
  }

  function selectActiveItem() {
    const active = getActiveTrigger();
    const count = getItemCount();
    if (!active || count === 0) return;
    const idx = getEffectiveSelectedIndex();
    if (active.kind === "/") {
      const cmd = getSlashCommands()[idx];
      if (cmd) void options.onSelectCommand(cmd);
    } else if (active.kind === "@") {
      const path = getMatchedFiles()[idx];
      if (path) void options.onSelectFile(path);
    } else {
      const opt = getMatchedModels()[idx];
      if (opt) void options.onSelectAgentModel(opt);
    }
  }

  function dismissTrigger() {
    const active = getActiveTrigger();
    if (active) dismissedKey = `${active.kind}:${active.start}`;
  }

  function resetTriggerState() {
    caret = 0;
    dismissedKey = null;
    selectedIndex = 0;
  }

  function onKeydown(event: KeyboardEvent) {
    // keyCode 229 is the Enter that confirms an IME composition in WebKit.
    if (event.isComposing || event.keyCode === 229) return;

    const active = getActiveTrigger();
    if (active) {
      const count = getItemCount();
      if (event.key === "ArrowDown" && count > 0) {
        event.preventDefault();
        selectedIndex = (getEffectiveSelectedIndex() + 1) % count;
        return;
      }
      if (event.key === "ArrowUp" && count > 0) {
        event.preventDefault();
        selectedIndex = (getEffectiveSelectedIndex() - 1 + count) % count;
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        dismissedKey = `${active.kind}:${active.start}`;
        return;
      }
      if (
        count > 0 &&
        (event.key === "Tab" ||
          (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey))
      ) {
        event.preventDefault();
        selectActiveItem();
        return;
      }
    }

    if (event.key === "Enter") {
      if (options.getSendKey() === "mod_enter") {
        if ((event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey) {
          event.preventDefault();
          void options.onSubmit();
        }
      } else if (!event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
        event.preventDefault();
        void options.onSubmit();
      }
    } else if (
      event.key === "Escape" &&
      options.onEscapeEmpty &&
      isWorking() &&
      !options.getText() &&
      !(options.hasAttachments?.() ?? false)
    ) {
      event.preventDefault();
      void options.onEscapeEmpty();
    }
  }

  return {
    get caret() {
      return caret;
    },
    set caret(value: number) {
      caret = value;
    },
    get dismissedKey() {
      return dismissedKey;
    },
    set dismissedKey(value: string | null) {
      dismissedKey = value;
    },
    get selectedIndex() {
      return selectedIndex;
    },
    set selectedIndex(value: number) {
      selectedIndex = value;
    },
    get repoFiles() {
      return repoFiles;
    },
    get filesLoading() {
      return filesLoading;
    },
    get rawTrigger() {
      return getRawTrigger();
    },
    get activeTrigger() {
      return getActiveTrigger();
    },
    get claudeCatalogState() {
      return getClaudeCatalogState();
    },
    get agyCatalogState() {
      return getAgyCatalogState();
    },
    get modelsLoading() {
      return getModelsLoading();
    },
    get agentModelOptions() {
      return getAgentModelOptions();
    },
    get slashCommands() {
      return getSlashCommands();
    },
    get matchedFiles() {
      return getMatchedFiles();
    },
    get matchedModels() {
      return getMatchedModels();
    },
    get itemCount() {
      return getItemCount();
    },
    get effectiveSelectedIndex() {
      return getEffectiveSelectedIndex();
    },
    syncCaret,
    fit,
    applyReplacement,
    insertTrigger,
    selectActiveItem,
    dismissTrigger,
    resetTriggerState,
    ensureAgentCatalogs,
    onKeydown,
    syncEffects,
  };
}

export interface ComposerDropzoneOptions {
  getDisabled?: () => boolean;
  onDropPaths?: (paths: readonly string[]) => void | Promise<void>;
  onDropFiles?: (files: FileList | readonly File[]) => void | Promise<void>;
}

export interface ComposerDropzoneController {
  readonly localDragOver: boolean;
  handleDragEnter: (event: DragEvent) => void;
  handleDragOver: (event: DragEvent) => void;
  handleDragLeave: () => void;
  handleDrop: (event: DragEvent) => void;
  resetDrag: () => void;
  handleFileInputChange: (event: Event) => void;
  handlePaste: (event: ClipboardEvent) => void;
}

/**
 * Creates the drag-and-drop, file-input, and clipboard image paste controller
 * shared by Mavi composers.
 */
export function createComposerDropzone(options: ComposerDropzoneOptions): ComposerDropzoneController {
  let dragDepth = 0;
  let localDragOver = $state(false);

  function isDisabled(): boolean {
    return options.getDisabled?.() ?? false;
  }

  function hasAcceptedDrag(event: DragEvent): boolean {
    if (isDisabled()) return false;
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
    if (isDisabled()) return;
    if (paths.length > 0) {
      terminalDropZones.endInAppDrag();
      void options.onDropPaths?.(paths);
    } else if (files && files.length > 0) {
      void options.onDropFiles?.(files);
    }
  }

  function handleFileInputChange(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    if (input.files && input.files.length > 0) {
      void options.onDropFiles?.(input.files);
    }
    input.value = "";
  }

  function handlePaste(event: ClipboardEvent) {
    if (isDisabled()) return;
    const images = extractClipboardImageFiles(event.clipboardData);
    if (images.length === 0) return;
    event.preventDefault();
    void options.onDropFiles?.(images);
  }

  return {
    get localDragOver() {
      return localDragOver;
    },
    handleDragEnter,
    handleDragOver,
    handleDragLeave,
    handleDrop,
    resetDrag,
    handleFileInputChange,
    handlePaste,
  };
}
