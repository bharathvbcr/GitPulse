/**
 * Shared Svelte 5 reactive input controller for Mavi composers
 * (`MaviComposer.svelte` and `MaviNewThread.svelte`).
 *
 * Centralizes inline trigger detection (`/`, `@`, `&`), keyboard handling
 * (IME composition guard, modifier-aware Enter, Escape dismissal), cached
 * repository file and agent model catalog loading, HTML5 drag-and-drop,
 * clipboard image paste, hidden file input handling, and textarea auto-sizing
 * so both composer surfaces stay behaviorally identical.
 */
import { tick } from "svelte";
import { fromStore } from "svelte/store";
import { queryWorkspaceFiles } from "../files/workspaceTreeClient";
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
  type AgentModelOption,
  type SlashCommandItem,
  type TriggerKind,
} from "./composerTriggers";
import type { MaviDefaultAgent, MaviSendKey } from "./prefs.svelte";
import { maviStore } from "./store.svelte";

const DEFAULT_MAX_HEIGHT_PX = 240;
/** How many `@` file suggestions one workspace query asks the host for. */
const FILE_QUERY_LIMIT = 80;

/**
 * Configuration for a Mavi composer input controller.
 *
 * Dynamic properties (`working`, `disabled`, `sendKey`, `repoPath`,
 * `touchedFiles`, and optional callbacks) should be passed as getters when
 * backed by Svelte `$props()` or `$state` so reactive derivations track updates.
 */
export interface ComposerInputOptions {
  /** Initial textarea text (read once at creation). */
  initialText?: string;
  /** Initial caret position (defaults to `initialText.length`, or `0`). */
  initialCaret?: number;
  /** Whether the composer belongs to an active thread (`MaviComposer`) vs start page (`MaviNewThread`). */
  readonly inThread: boolean;
  /** Whether the active thread is currently running a turn. */
  readonly working?: boolean;
  /** Whether input, triggers, drag-and-drop, and paste are disabled. */
  readonly disabled?: boolean;
  /** Keyboard send shortcut mode (`"enter"` or `"mod_enter"`). */
  readonly sendKey?: MaviSendKey;
  /** Active repository path whose workspace index answers `@` file completions. */
  readonly repoPath?: string | null;
  /** Recently touched repository paths prioritized in `@` file completions. */
  readonly touchedFiles?: readonly string[];
  /** Optional minimum height in pixels applied by `fit()` (e.g. `112` on start hero). */
  readonly minHeightPx?: number;
  /** Maximum auto-grow height in pixels applied by `fit()` (defaults to `240`). */
  readonly maxHeightPx?: number;
  /** Called whenever text changes via typing, trigger replacement, clear, or trigger insertion. */
  readonly onDraft?: (text: string) => void;
  /** Called when the configured Enter chord submits the composer. */
  readonly onSubmit: () => void | Promise<void>;
  /** Called when Escape is pressed on an empty composer with no active trigger menu. */
  readonly onEscapeEmpty?: () => void | Promise<void>;
  /** Called when a surface-specific slash action (other than `clear` and `attach`) is chosen. */
  readonly onSlashAction?: (actionId: string) => void | Promise<void>;
  /**
   * Called when an `&` agent/model item is chosen. When omitted, the controller
   * inserts an inline `&agent` or `&agent:model` mention instead.
   */
  readonly onPickAgentModel?: (agent: MaviDefaultAgent, model: string | null) => void | Promise<void>;
  /** Called when the `/attach` slash command is selected. */
  readonly onAttachTrigger?: () => void | Promise<void>;
  /** Called when file paths are dropped onto the composer. */
  readonly onDropPaths?: (paths: readonly string[]) => void | Promise<void>;
  /** Called when browser files or clipboard images are dropped, pasted, or picked via file input. */
  readonly onDropFiles?: (files: FileList | readonly File[]) => void | Promise<void>;
  /** Called before programmatically inserting a trigger character (e.g. to close toolbar popovers). */
  readonly beforeInsertTrigger?: () => void;
}

export class ComposerInputController {
  text = $state("");
  caret = $state(0);
  dismissedKey = $state<string | null>(null);
  selectedIndex = $state(0);
  textarea = $state<HTMLTextAreaElement | undefined>(undefined);
  localDragOver = $state(false);
  repoFiles = $state<readonly string[]>([]);
  filesLoading = $state(false);

  #options: ComposerInputOptions = { inThread: false, onSubmit: () => {} };
  readonly #catalogs = fromStore(agentModelCatalogs);
  #dragDepth = 0;
  #loadedRepoPath = "";
  #lastFileQueryKey = "";
  #fileQuerySeq = 0;
  #modelsRequested = false;
  #lastTriggerSignature = "";

  rawTrigger = $derived(this.#disabled ? null : detectTrigger(this.text, this.caret));
  activeTrigger = $derived(
    this.rawTrigger && `${this.rawTrigger.kind}:${this.rawTrigger.start}` !== this.dismissedKey
      ? this.rawTrigger
      : null,
  );

  claudeCatalogState = $derived<CatalogState | undefined>(this.#catalogs.current.claude);
  codexCatalogState = $derived<CatalogState | undefined>(this.#catalogs.current.codex);
  agyCatalogState = $derived<CatalogState | undefined>(this.#catalogs.current.agy);
  modelsLoading = $derived(
    this.claudeCatalogState?.status === "loading" ||
      this.codexCatalogState?.status === "loading" ||
      this.agyCatalogState?.status === "loading",
  );
  agentModelOptions = $derived.by(() => {
    const claudeModels =
      this.claudeCatalogState?.status === "ready"
        ? this.claudeCatalogState.catalog.models
        : this.claudeCatalogState?.previous?.models;
    const codexModels =
      this.codexCatalogState?.status === "ready"
        ? this.codexCatalogState.catalog.models
        : this.codexCatalogState?.previous?.models;
    const agyModels =
      this.agyCatalogState?.status === "ready"
        ? this.agyCatalogState.catalog.models
        : this.agyCatalogState?.previous?.models;
    return buildAgentModelOptions({
      claude: claudeModels,
      codex: codexModels,
      agy: agyModels,
      backends: maviStore.backends,
      harnesses: maviStore.harnesses,
    });
  });

  slashCommands = $derived(
    this.activeTrigger?.kind === "/"
      ? filterSlashCommands(this.activeTrigger.query, {
          inThread: this.#options.inThread,
          working: this.#working,
        })
      : [],
  );
  matchedFiles = $derived(
    this.activeTrigger?.kind === "@"
      ? filterRepoFiles(this.repoFiles, this.activeTrigger.query, this.#touchedFiles)
      : [],
  );
  matchedModels = $derived(
    this.activeTrigger?.kind === "&"
      ? filterAgentModels(this.agentModelOptions, this.activeTrigger.query)
      : [],
  );
  itemCount = $derived(
    this.activeTrigger?.kind === "/"
      ? this.slashCommands.length
      : this.activeTrigger?.kind === "@"
        ? this.matchedFiles.length
        : this.activeTrigger?.kind === "&"
          ? this.matchedModels.length
          : 0,
  );
  effectiveSelectedIndex = $derived(
    this.itemCount > 0 ? Math.min(this.selectedIndex, this.itemCount - 1) : 0,
  );

  constructor(options: ComposerInputOptions) {
    this.#options = options;
    const initial = options.initialText ?? "";
    this.text = initial;
    this.caret = options.initialCaret ?? initial.length;

    $effect(() => {
      this.syncTriggerState();
    });

    $effect(() => {
      this.syncRepoFiles();
    });

    $effect(() => {
      this.syncAgentCatalogs();
    });
  }

  /**
   * Synchronizes `selectedIndex` and `dismissedKey` with the current trigger.
   * Run automatically by `$effect` in the browser and callable directly in
   * non-DOM unit tests.
   */
  syncTriggerState = (): void => {
    const sig = this.activeTrigger
      ? `${this.activeTrigger.kind}:${this.activeTrigger.start}:${this.activeTrigger.query}`
      : "";
    if (sig !== this.#lastTriggerSignature) {
      this.#lastTriggerSignature = sig;
      this.selectedIndex = 0;
    }
    if (!this.rawTrigger) {
      this.dismissedKey = null;
    }
  };

  /**
   * Asks the host workspace index for files matching the `@` query of the
   * current `repoPath`. A changed `repoPath` clears the held list; a failed
   * query keeps it; a response that a newer query or repository superseded
   * is dropped.
   */
  syncRepoFiles = (): void => {
    const path = this.#repoPath;
    if ((path ?? "") !== this.#loadedRepoPath) {
      this.#loadedRepoPath = path ?? "";
      this.#lastFileQueryKey = "";
      this.filesLoading = false;
      this.repoFiles = [];
    }
    if (this.activeTrigger?.kind === "@" && path) {
      const query = this.activeTrigger.query;
      const queryKey = `${path}\0${query}`;
      if (queryKey === this.#lastFileQueryKey) return;
      this.#lastFileQueryKey = queryKey;
      const seq = ++this.#fileQuerySeq;
      this.filesLoading = true;
      void queryWorkspaceFiles(path, query, FILE_QUERY_LIMIT)
        .then((res) => {
          if (this.#repoPath === path && seq === this.#fileQuerySeq) this.repoFiles = res.files;
        })
        .catch(() => {
          /* keep whatever listing is already held */
        })
        .finally(() => {
          if (this.#repoPath === path && seq === this.#fileQuerySeq) this.filesLoading = false;
        });
    }
  };

  /** Loads agent model catalogs when `&` completion becomes active. */
  syncAgentCatalogs = (): void => {
    if (this.activeTrigger?.kind === "&") {
      this.ensureAgentCatalogs();
    }
  };

  /** Runs all reactive side-effect synchronizers once (useful in Node unit tests). */
  sync = (): void => {
    this.syncTriggerState();
    this.syncRepoFiles();
    this.syncAgentCatalogs();
  };

  get #disabled(): boolean {
    return Boolean(this.#options.disabled);
  }

  get #working(): boolean {
    return Boolean(this.#options.working);
  }

  get #sendKey(): MaviSendKey {
    return this.#options.sendKey ?? "enter";
  }

  get #repoPath(): string | null {
    return this.#options.repoPath ?? null;
  }

  get #touchedFiles(): readonly string[] {
    return this.#options.touchedFiles ?? [];
  }

  get #minHeightPx(): number {
    return this.#options.minHeightPx ?? 0;
  }

  get #maxHeightPx(): number {
    return this.#options.maxHeightPx ?? DEFAULT_MAX_HEIGHT_PX;
  }

  /** Refreshes the harness registry and requests the agent model catalogs once per controller lifetime. */
  ensureAgentCatalogs = (): void => {
    if (this.#modelsRequested) return;
    this.#modelsRequested = true;
    void Promise.resolve(maviStore.refreshHarnesses()).catch(() => {});
    void loadAgentModels("claude").catch(() => {});
    void loadAgentModels("codex").catch(() => {});
    void loadAgentModels("agy").catch(() => {});
  };

  syncCaret = (): void => {
    if (!this.textarea) return;
    this.caret = this.textarea.selectionStart ?? this.text.length;
  };

  /** Auto-grows the textarea up to `maxHeightPx`, respecting `minHeightPx` when set. */
  fit = (): void => {
    if (!this.textarea) return;
    this.textarea.style.height = "auto";
    const clamped = Math.min(this.textarea.scrollHeight, this.#maxHeightPx);
    const height = this.#minHeightPx > 0 ? Math.max(this.#minHeightPx, clamped) : clamped;
    this.textarea.style.height = `${height}px`;
  };

  focus = (): void => {
    this.textarea?.focus();
  };

  handleInput = (): void => {
    this.syncCaret();
    this.fit();
    this.#options.onDraft?.(this.text);
  };

  dismissTrigger = (): void => {
    if (this.activeTrigger) {
      this.dismissedKey = `${this.activeTrigger.kind}:${this.activeTrigger.start}`;
    }
  };

  applyReplacement = async (replacement: string): Promise<void> => {
    if (!this.activeTrigger) return;
    const res = applyTriggerReplacement(this.text, this.activeTrigger, replacement);
    this.text = res.text;
    this.caret = res.caret;
    this.dismissedKey = null;
    this.selectedIndex = 0;
    this.#options.onDraft?.(this.text);
    await tick();
    if (this.textarea) {
      this.textarea.focus();
      this.textarea.setSelectionRange(res.caret, res.caret);
    }
    this.fit();
  };

  handleSelectCommand = (cmd: SlashCommandItem): void => {
    if (cmd.kind === "action") {
      if (cmd.id === "clear") {
        this.text = "";
        this.caret = 0;
        this.dismissedKey = null;
        this.#options.onDraft?.("");
        void tick().then(() => {
          this.textarea?.focus();
          this.fit();
        });
        return;
      }
      if (cmd.id === "attach") {
        void this.applyReplacement("");
        void this.#options.onAttachTrigger?.();
        return;
      }
      void this.applyReplacement("");
      void this.#options.onSlashAction?.(cmd.id);
      return;
    }
    void this.applyReplacement(cmd.insertText ?? "");
  };

  handleSelectFile = (path: string): void => {
    void this.applyReplacement(`@${path} `);
  };

  handleSelectAgentModel = (opt: AgentModelOption): void => {
    if (this.#options.onPickAgentModel) {
      void this.applyReplacement("");
      void this.#options.onPickAgentModel(opt.agent, opt.model);
    } else {
      const mention = `&${opt.agent}${opt.model ? `:${opt.model}` : ""} `;
      void this.applyReplacement(mention);
    }
  };

  selectActiveItem = (): void => {
    if (!this.activeTrigger || this.itemCount === 0) return;
    if (this.activeTrigger.kind === "/") {
      const cmd = this.slashCommands[this.effectiveSelectedIndex];
      if (cmd) this.handleSelectCommand(cmd);
    } else if (this.activeTrigger.kind === "@") {
      const path = this.matchedFiles[this.effectiveSelectedIndex];
      if (path) this.handleSelectFile(path);
    } else {
      const opt = this.matchedModels[this.effectiveSelectedIndex];
      if (opt) this.handleSelectAgentModel(opt);
    }
  };

  insertTrigger = async (ch: TriggerKind): Promise<void> => {
    if (this.#disabled) return;
    this.#options.beforeInsertTrigger?.();
    const start = this.textarea?.selectionStart ?? this.text.length;
    const end = this.textarea?.selectionEnd ?? start;
    const needSpace = start > 0 && !/\s/.test(this.text[start - 1]);
    const inserted = `${needSpace ? " " : ""}${ch}`;
    this.text = `${this.text.slice(0, start)}${inserted}${this.text.slice(end)}`;
    const nextCaret = start + inserted.length;
    this.caret = nextCaret;
    this.dismissedKey = null;
    this.selectedIndex = 0;
    this.#options.onDraft?.(this.text);
    await tick();
    if (this.textarea) {
      this.textarea.focus();
      this.textarea.setSelectionRange(nextCaret, nextCaret);
    }
    this.fit();
  };

  onKeydown = (event: KeyboardEvent): void => {
    // keyCode 229 is the Enter that confirms an IME composition in WebKit.
    if (event.isComposing || event.keyCode === 229) return;

    if (this.activeTrigger) {
      if (event.key === "ArrowDown" && this.itemCount > 0) {
        event.preventDefault();
        this.selectedIndex = (this.effectiveSelectedIndex + 1) % this.itemCount;
        return;
      }
      if (event.key === "ArrowUp" && this.itemCount > 0) {
        event.preventDefault();
        this.selectedIndex = (this.effectiveSelectedIndex - 1 + this.itemCount) % this.itemCount;
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        this.dismissTrigger();
        return;
      }
      if (
        this.itemCount > 0 &&
        (event.key === "Tab" ||
          (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey))
      ) {
        event.preventDefault();
        this.selectActiveItem();
        return;
      }
    }

    if (event.key === "Enter") {
      if (this.#sendKey === "mod_enter") {
        if ((event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey) {
          event.preventDefault();
          void this.#options.onSubmit();
        }
      } else if (!event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
        event.preventDefault();
        void this.#options.onSubmit();
      }
    } else if (event.key === "Escape" && !this.text && this.#options.onEscapeEmpty) {
      event.preventDefault();
      void this.#options.onEscapeEmpty();
    }
  };

  handleFileInputChange = (event: Event): void => {
    const input = event.currentTarget as HTMLInputElement;
    if (input.files && input.files.length > 0) {
      void this.#options.onDropFiles?.(input.files);
    }
    input.value = "";
  };

  hasAcceptedDrag = (event: DragEvent): boolean => {
    if (this.#disabled) return false;
    if (terminalDropZones.currentInAppDrag()) return true;
    const types = event.dataTransfer?.types;
    if (!types) return false;
    return types.includes("application/x-waylode-filepath") || types.includes("Files");
  };

  handleDragEnter = (event: DragEvent): void => {
    if (!this.hasAcceptedDrag(event)) return;
    event.preventDefault();
    this.#dragDepth += 1;
    this.localDragOver = true;
  };

  handleDragOver = (event: DragEvent): void => {
    if (!this.hasAcceptedDrag(event)) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
    this.localDragOver = true;
  };

  resetDrag = (): void => {
    this.#dragDepth = 0;
    this.localDragOver = false;
  };

  handleDragLeave = (): void => {
    if (!this.localDragOver && this.#dragDepth === 0) return;
    this.#dragDepth = Math.max(0, this.#dragDepth - 1);
    if (this.#dragDepth === 0) this.localDragOver = false;
  };

  handleDrop = (event: DragEvent): void => {
    const inApp = terminalDropZones.currentInAppDrag();
    const transferred = event.dataTransfer?.getData("application/x-waylode-filepath")?.trim();
    const files = event.dataTransfer?.files;
    const paths = inApp?.paths ?? (transferred ? [transferred] : []);
    const hasFiles = Boolean(files && files.length > 0);
    if (paths.length === 0 && !hasFiles) {
      this.resetDrag();
      return;
    }
    event.preventDefault();
    this.resetDrag();
    if (this.#disabled) return;
    if (paths.length > 0) {
      terminalDropZones.endInAppDrag();
      void this.#options.onDropPaths?.(paths);
    } else if (files && files.length > 0) {
      void this.#options.onDropFiles?.(files);
    }
  };

  handlePaste = (event: ClipboardEvent): void => {
    if (this.#disabled) return;
    const images = extractClipboardImageFiles(event.clipboardData);
    if (images.length === 0) return;
    event.preventDefault();
    void this.#options.onDropFiles?.(images);
  };
}

export function createComposerInput(options: ComposerInputOptions): ComposerInputController {
  return new ComposerInputController(options);
}
