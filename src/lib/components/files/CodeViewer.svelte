<script lang="ts">
  import { onDestroy, onMount, untrack } from "svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { densityStore } from "../../stores/densityStore";
  import { CODE_ZOOM_MAX, CODE_ZOOM_MIN, rowHeight, scaledRowHeight } from "../../ui/density";
  import { invoke } from "../../ipc/invoke";
  import {
    detectLanguageFromPath,
    type SupportedLanguage,
    type SyntaxToken,
  } from "../../files/syntaxHighlight";
  import {
    highlightDocument,
    usesTreeSitter,
  } from "../../diff/highlight";
  import type { FilePatch } from "../../diff/patchBuilder";
  import type { DiffPayload } from "../../repos/storeTypes";
  import type {
    CodeMirrorHostHandle,
    GitDiffHunk,
    GitDiffModel,
  } from "../../editor/codemirrorHost";
  import { copyText } from "../../desktop/clipboard";
  import { describeError } from "../../ui/copy/describeFailure";
  import { askConfirm } from "../../stores/modalStore";
  import { createAsyncGuard } from "../../async/guard";
  import {
    WrapText,
    Copy,
    Check,
    Edit3,
    Save,
    RotateCcw,
    Loader2,
    Send,
    ChevronDown,
    ListPlus,
    ListTree,
    X,
  } from "@lucide/svelte";
  import {
    loadFileSymbolIntelligence,
    pickIdentifierOnLine,
    resolveSymbolDefinition,
    type FileSymbolIntelligence,
  } from "../../codeintel/inlineNavigation";
  import { requestReveal, consumeReveal, goToLineTarget, revealRequest } from "../../files/revealRequests";
  import { portal } from "../../dom/portal";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";
  import { LAYERS } from "../../ui/layers";
  import { displayName } from "../../repos/paths";
  import { toastStore } from "../../stores/toastStore";
  import { KEYMAP_ACTION_EVENT, keymapStore } from "../../stores/keymapStore";
  import { chooseRecipient, recipientChoice, recipientDirectory, recipientLabel, recipientOptionLabel, recipientView } from "../../terminal/recipient";
  import { addToTray, MAX_TRAY_ENTRIES } from "../../terminal/contextTray";
  import { composeSelectionContent, formatSelectionRef } from "../../terminal/selectionContent";
  import { clearActiveSelection, setActiveSelection } from "../../terminal/activeSelection";
  import ScrollCue from "../ScrollCue.svelte";
  import FindField from "../FindField.svelte";
  import {
    buildMatchTicks,
    findMatches,
    firstMatchFrom,
    matchLabel,
    stepMatch,
    type LineMatchRange,
  } from "../../text/lineSearch";
  import { extractSelectionSeed } from "../../files/fileSearchTarget";
  import { debounce } from "../../async/debounce";
  import { SEARCH_DEBOUNCE_MS } from "../../files/searchLimits";
  import type { BlameLine, LineEnding } from "../../files/types";

  type CodeMirrorRuntimeModule = typeof import("../../editor/codemirrorHost");

  let {
    filePath,
    content,
    repoPath = null,
    eol = null,
    invalidUtf8Bytes = 0,
    diskBase = null,
    readOnly = false,
    draftContent = null,
    dirty = false,
    onSave,
    onDraftChange,
    onRequestDiscard,
    revealTarget = null,
    onSendSelectionToAgent,
    agentSend,
    showBlame = false,
    showInlineDiff = false,
  }: {
    filePath: string;
    content: string;
    /** Repository root for Git diff/blame gutters; defaults to the active repository. */
    repoPath?: string | null;
    /** The file's line endings as read from disk; null when unknown. */
    eol?: LineEnding | null;
    /** Bytes `content` shows as U+FFFD because the file is not valid UTF-8. */
    invalidUtf8Bytes?: number;
    /** The disk version `content` is (`FileBlob.disk_base`); sent with a standalone save. */
    diskBase?: string | null;
    readOnly?: boolean;
    draftContent?: string | null;
    dirty?: boolean;
    onSave?: (newContent: string) => Promise<void>;
    onDraftChange?: (newContent: string, sourceContent: string) => void;
    onRequestDiscard?: () => Promise<boolean>;
    /** Pane-local line reveal target (used by `TerminalFilePane` so split panes never collide on the global `revealRequest` store). */
    revealTarget?: { line: number | null; column?: number | null; seq: number } | null;
    /**
     * Inserts text (`@path#Lstart-Lend` for `⌘L`, a fenced block for `⌘⇧L`) into an
     * agent terminal, unsubmitted. `checkout` is the checkout of this file, so
     * the host can prefer a session working in it. A host that can fail reports
     * it itself; the return value is not read.
     */
    onSendSelectionToAgent?: (reference: string, checkout?: string) => unknown;
    /**
     * Where this file lives, for the send controls: the repository whose terminal
     * and context tray it uses, and the checkout the file is in. Absent, both are
     * the active repository's.
     */
    agentSend?: { repoPath: string; checkout: string };
    /** Attaches the inline CodeMirror Git blame gutter without unmounting the editor. */
    showBlame?: boolean;
    /** Expands or collapses all inline Git diff hunks inside CodeMirror. */
    showInlineDiff?: boolean;
  } = $props();

  let ROW_HEIGHT = $derived(rowHeight("code", $densityStore));
  let actionBar: HTMLDivElement | undefined = $state();
  let statusBar: HTMLDivElement | undefined = $state();
  const MAX_RENDER_LINES = 80_000;

  let isEditing = $state(false);
  let editDraft = $state("");
  let isSaving = $state(false);
  let saveSuccess = $state(false);
  let copied = $state(false);
  let previousFilePath = "";
  let restoredBefore: string | null = null;
  let editorGeneration = 0;

  let wordWrap = $state(false);
  let showWhitespace = $state(false);
  let zoomPercent = $state(100);
  let rowPx = $derived(scaledRowHeight(ROW_HEIGHT, zoomPercent));

  let selectedLine = $state<number | null>(null);
  let selectedLineEnd = $state<number | null>(null);
  let selectedColumn = $state<number>(1);
  let codeViewerRoot: HTMLDivElement | undefined = $state();
  let cmContainer: HTMLDivElement | undefined = $state();
  let cmReady = $state(false);
  let cmHost: CodeMirrorHostHandle | null = null;
  let cmModule: CodeMirrorRuntimeModule | null = null;
  let destroyed = false;

  const contentRevisions = repoStore.contentRevisions;
  let effectiveRepo = $derived(repoPath ?? $currentRepoPath);

  // Git diff gutter state (unstaged + staged from `cmd_get_file_diff`)
  let unstagedDiffText = $state<string | null>(null);
  let stagedDiffText = $state<string | null>(null);
  let diffRefreshNonce = $state(0);
  let diffGuard: ReturnType<typeof createAsyncGuard> | null = null;

  // Blame gutter state (from `cmd_get_file_blame`)
  let blameLines = $state.raw<BlameLine[]>([]);
  let blameGuard: ReturnType<typeof createAsyncGuard> | null = null;

  // DevMap inline intelligence: symbol outline rail, caller/callee counts, and Go-to-Definition.
  let outlineOpen = $state(false);
  let symbolIntel = $state<FileSymbolIntelligence | null>(null);
  let symbolIntelGuard: ReturnType<typeof createAsyncGuard> | null = null;
  let pendingGdPrefix = false;
  let pendingGdTimer: ReturnType<typeof setTimeout> | null = null;

  $effect(() => {
    // Keep DevMap symbol intelligence active in both read and edit states so
    // the outline rail and caller/callee pills never disappear during edits.
    const repo = effectiveRepo;
    const path = filePath;
    symbolIntelGuard?.cancel();
    if (!repo || !path) {
      symbolIntel = null;
      return;
    }
    const guard = createAsyncGuard();
    symbolIntelGuard = guard;
    void loadFileSymbolIntelligence(repo, path, "HEAD")
      .then((intel) => {
        if (!guard.isLive()) return;
        symbolIntel = intel;
      })
      .catch(() => {
        if (!guard.isLive()) return;
        symbolIntel = null;
      });
  });

  $effect(() => () => {
    symbolIntelGuard?.cancel();
    diffGuard?.cancel();
    blameGuard?.cancel();
    if (pendingGdTimer !== null) clearTimeout(pendingGdTimer);
  });

  async function jumpToSymbolDefinition(symbolName: string) {
    const repo = effectiveRepo ?? $repoStore.currentPath;
    if (!repo || !symbolName) return;
    const resolved = await resolveSymbolDefinition(repo, symbolName, filePath);
    if (!resolved) {
      toastStore.info(`No DevMap definition found for "${symbolName}".`);
      return;
    }
    if (resolved.filePath === filePath) {
      handleGoToLine(resolved.line, 1);
      toastStore.info(`${resolved.symbolName} · line ${resolved.line}`);
      return;
    }
    requestReveal(resolved.filePath, resolved.line, 1);
    repoStore.selectFilePath(resolved.filePath);
    repoStore.setActiveTab("code");
  }

  // Unified inline find & go-to-line state
  let isSearchOpen = $state(false);
  let searchMode = $state<"find" | "line">("find");
  let searchQuery = $state("");
  let isCaseSensitive = $state(false);
  let isRegex = $state(false);
  let currentMatchIdx = $state(0);
  let searchInputEl: HTMLInputElement | undefined = $state();
  let findFieldRef: ReturnType<typeof FindField> | undefined = $state();

  let language = $derived<SupportedLanguage>(detectLanguageFromPath(filePath));
  /**
   * Why this file must not be edited here, or null. The editor cannot hold
   * the bytes a lossy decode replaced, nor keep mixed line endings per line,
   * so saving either would silently rewrite the file. The backend refuses
   * the same writes; this keeps the editor from offering them at all.
   */
  let editBlockedReason = $derived(
    invalidUtf8Bytes > 0
      ? `${invalidUtf8Bytes} byte${invalidUtf8Bytes === 1 ? "" : "s"} in this file ${invalidUtf8Bytes === 1 ? "is" : "are"} not valid UTF-8 and show as \u{FFFD}. Editing is off because saving would replace them permanently.`
      : eol === "mixed"
        ? "This file mixes line endings. Editing is off because saving would rewrite every one of them."
        : null,
  );
  /**
   * Normalized LF baseline: CodeMirror normalizes CRLF to LF in its document
   * buffer, so comparing drafts against `content` directly would mark every
   * CRLF file dirty on the first keystroke; the backend restores CRLF on save.
   */
  let editBaseline = $derived(content.replace(/\r\n/g, "\n"));
  let eolLabel = $derived(eol === "mixed" ? "Mixed EOL" : eol ? eol.toUpperCase() : null);
  let hasUnsavedChanges = $derived(dirty || (isEditing && editDraft !== editBaseline));

  let activeText = $derived(isEditing ? editDraft : editBaseline);

  let splitFile = $derived.by(() => {
    const text = activeText;
    const lines = text.split("\n");
    const truncated = lines.length > MAX_RENDER_LINES;
    return { lines: truncated ? lines.slice(0, MAX_RENDER_LINES) : lines, truncated };
  });
  let rawLines = $derived(splitFile.lines);
  let linesTruncated = $derived(splitFile.truncated);
  let displayText = $derived(linesTruncated ? rawLines.join("\n") : activeText);
  let byteSize = $derived(content.length);

  /**
   * Whole-file tree-sitter tokens when MarkDev has a grammar for this
   * language. `null` means "use the carry-aware regex tokenizer". Raw: a
   * whole-document token table, only ever replaced, never edited in place.
   */
  let treeSitterLines = $state.raw<SyntaxToken[][] | null>(null);
  let treeSitterText = $state<string | null>(null);
  let treeSitterGuard: ReturnType<typeof createAsyncGuard> | null = null;

  $effect(() => {
    const lang = language;
    const text = displayText;
    treeSitterGuard?.cancel();
    treeSitterLines = null;
    treeSitterText = null;
    if (!usesTreeSitter(lang) || linesTruncated) return;
    const guard = createAsyncGuard();
    treeSitterGuard = guard;
    void highlightDocument(lang, text).then((lines) => {
      if (!guard.isLive()) return;
      treeSitterLines = lines;
      treeSitterText = lines ? text : null;
    });
  });

  // Fetch unstaged and staged diffs for the Git diff gutter
  $effect(() => {
    const repo = effectiveRepo;
    const path = filePath;
    const _rev = repo ? ($contentRevisions[repo] ?? 0) : 0;
    const _nonce = diffRefreshNonce;
    diffGuard?.cancel();
    if (!repo || !path) {
      unstagedDiffText = null;
      stagedDiffText = null;
      return;
    }
    const guard = createAsyncGuard();
    diffGuard = guard;
    void Promise.all([
      invoke<DiffPayload>("cmd_get_file_diff", {
        repoPath: repo,
        filePath: path,
        isStaged: false,
        ignoreWhitespace: false,
      }).catch(() => null),
      invoke<DiffPayload>("cmd_get_file_diff", {
        repoPath: repo,
        filePath: path,
        isStaged: true,
        ignoreWhitespace: false,
      }).catch(() => null),
    ]).then(([unstaged, staged]) => {
      if (!guard.isLive()) return;
      unstagedDiffText = unstaged?.text ?? null;
      stagedDiffText = staged?.text ?? null;
    });
  });

  // Fetch Git blame lines when the inline blame gutter is toggled on
  $effect(() => {
    const enabled = showBlame;
    const repo = effectiveRepo;
    const path = filePath;
    const _rev = repo ? ($contentRevisions[repo] ?? 0) : 0;
    blameGuard?.cancel();
    if (!enabled || !repo || !path) {
      if (!enabled) blameLines = [];
      return;
    }
    const guard = createAsyncGuard();
    blameGuard = guard;
    void invoke<BlameLine[]>("cmd_get_file_blame", {
      repoPath: repo,
      filePath: path,
      revision: null,
    })
      .then((lines) => {
        if (!guard.isLive()) return;
        blameLines = lines;
      })
      .catch(() => {
        if (!guard.isLive()) return;
        blameLines = [];
      });
  });

  /**
   * Debounced copy of the query. `searchQuery` is bound to the input, so the
   * scan would otherwise re-run on every keystroke over the whole file.
   */
  let debouncedQuery = $state("");
  const applySearchQuery = debounce((q: string) => (debouncedQuery = q), SEARCH_DEBOUNCE_MS);
  $effect(() => {
    const next = searchQuery;
    if (next === "") {
      applySearchQuery.cancel();
      debouncedQuery = "";
      return;
    }
    applySearchQuery(next);
  });

  let searchResult = $derived(
    findMatches(rawLines, debouncedQuery, { caseSensitive: isCaseSensitive, regex: isRegex }),
  );
  let searchMatches = $derived(searchResult.matches);
  let matchCount = $derived(searchMatches.length);

  function nextMatch() {
    const next = stepMatch(currentMatchIdx, matchCount, 1);
    if (next < 0) return;
    currentMatchIdx = next;
    scrollToMatch(next);
  }

  function prevMatch() {
    const next = stepMatch(currentMatchIdx, matchCount, -1);
    if (next < 0) return;
    currentMatchIdx = next;
    scrollToMatch(next);
  }

  let lastSearchSignature = "";
  $effect(() => {
    const signature = `${filePath}\u0000${debouncedQuery}\u0000${isCaseSensitive}\u0000${isRegex}\u0000${searchMatches.length}`;
    if (signature === lastSearchSignature) return;
    lastSearchSignature = signature;
    if (searchMatches.length === 0) {
      untrack(() => {
        currentMatchIdx = 0;
      });
      return;
    }
    const anchor = firstMatchFrom(
      searchMatches,
      Math.max(0, (untrack(() => selectedLine) ?? 1) - 1),
    );
    const nextIdx = anchor < 0 ? 0 : anchor;
    untrack(() => {
      currentMatchIdx = nextIdx;
      if (debouncedQuery.trim().length > 0) {
        scrollToMatch(nextIdx);
      }
    });
  });

  let matchesByLine = $derived.by(() => {
    const map = new Map<number, LineMatchRange[]>();
    if (!isSearchOpen || !debouncedQuery.trim()) return map;
    for (let i = 0; i < searchMatches.length; i += 1) {
      const m = searchMatches[i];
      const range: LineMatchRange = {
        start: m.colStart,
        end: m.colStart + m.length,
        active: i === currentMatchIdx,
      };
      const bucket = map.get(m.lineIndex);
      if (bucket) bucket.push(range);
      else map.set(m.lineIndex, [range]);
    }
    return map;
  });

  let matchTicks = $derived(
    isSearchOpen && searchMatches.length > 0
      ? buildMatchTicks(searchMatches, rawLines.length, currentMatchIdx)
      : [],
  );

  function clampColumnForLine(lineNum: number, column?: number | null): number {
    if (column === null || column === undefined || !Number.isInteger(column) || column < 1) {
      return 1;
    }
    const lineLen = rawLines[lineNum - 1]?.length ?? 0;
    return Math.min(column, lineLen + 1);
  }

  function scrollToMatch(idx: number) {
    const match = searchMatches[idx];
    if (!match) return;
    selectedLine = match.lineIndex + 1;
    selectedLineEnd = null;
    selectedColumn = match.colStart + 1;
    cmHost?.goToLine(match.lineIndex + 1, match.colStart + 1, match.length, false);
  }

  function handleGoToLine(targetInput: unknown, column?: number | null) {
    const num = goToLineTarget(targetInput, rawLines.length);
    if (num === null) return;
    const col = clampColumnForLine(num, column);
    selectedLine = num;
    selectedLineEnd = null;
    selectedColumn = col;
    cmHost?.goToLine(num, col, 0, true);
  }

  function handleLineClick(lineNum: number, shiftKey: boolean) {
    if (shiftKey && selectedLine !== null) {
      selectedLineEnd = lineNum;
    } else {
      selectedLine = lineNum;
      selectedLineEnd = null;
      selectedColumn = 1;
    }
  }

  function handleFindClose() {
    if (cmHost) {
      cmHost.focus();
    } else if (codeViewerRoot) {
      codeViewerRoot.focus({ preventScroll: true });
    }
  }

  function startEdit() {
    if (readOnly || editBlockedReason) return;
    editDraft = draftContent ?? editBaseline;
    isEditing = true;
    cmHost?.focus();
  }

  async function cancelEdit() {
    const path = filePath;
    const generation = editorGeneration;
    if (hasUnsavedChanges) {
      const confirmed = onRequestDiscard
        ? await onRequestDiscard()
        : await askConfirm({
            title: "Discard Unsaved Edits?",
            message: `Discard the unsaved editor draft for ${path}?`,
            confirmLabel: "Discard Unsaved Edits",
            cancelLabel: "Keep Editing",
          });
      if (!confirmed || filePath !== path || editorGeneration !== generation) return;
    }
    isEditing = false;
    editDraft = editBaseline;
    cmHost?.replaceDocument(editBaseline, false);
  }

  function onEditInput(value: string) {
    editDraft = value;
    onDraftChange?.(value, editBaseline);
  }

  async function saveChanges() {
    if (readOnly || !isEditing || isSaving) return;
    if (editBlockedReason) {
      repoStore.setError(`Not saved: ${editBlockedReason}`);
      return;
    }
    const path = filePath;
    const generation = editorGeneration;
    const contentToSave = editDraft;
    isSaving = true;
    try {
      if (onSave) {
        await onSave(contentToSave);
      } else {
        const repo = effectiveRepo ?? $repoStore.currentPath;
        if (!repo) throw new Error("No active repository");
        await invoke("cmd_write_file_content", {
          repoPath: repo,
          filePath: path,
          content: contentToSave,
          expectedBase: diskBase,
        });
        await repoStore.refresh();
      }
      if (filePath !== path || editorGeneration !== generation) return;
      if (editDraft !== contentToSave) return;
      isEditing = false;
      saveSuccess = true;
      diffRefreshNonce += 1;
      setTimeout(() => (saveSuccess = false), 2000);
    } catch (err: unknown) {
      repoStore.setError(describeError(err, "repo"));
    } finally {
      if (filePath === path && editorGeneration === generation) isSaving = false;
    }
  }

  async function handleStageHunk(_hunk: GitDiffHunk, patch: FilePatch) {
    const res = await repoStore.stageSelectivePatch(patch, true);
    if (!res.ok) {
      toastStore.error(res.error ?? "Failed to stage hunk.");
      return;
    }
    diffRefreshNonce += 1;
    toastStore.info("Staged hunk.");
  }

  async function handleUnstageHunk(_hunk: GitDiffHunk, patch: FilePatch) {
    const res = await repoStore.stageSelectivePatch(patch, false);
    if (!res.ok) {
      toastStore.error(res.error ?? "Failed to unstage hunk.");
      return;
    }
    diffRefreshNonce += 1;
    toastStore.info("Unstaged hunk.");
  }

  async function handleRevertHunk(hunk: GitDiffHunk) {
    if (readOnly || editBlockedReason || !cmModule) return;
    const currentText = isEditing ? editDraft : editBaseline;
    const reverted = cmModule.applyRevertHunkToText(currentText, hunk);
    if (reverted === null || reverted === currentText) {
      toastStore.error("Could not revert this hunk cleanly.");
      return;
    }
    if (isEditing || hasUnsavedChanges) {
      editDraft = reverted;
      cmHost?.replaceDocument(reverted, false);
      onDraftChange?.(reverted, editBaseline);
      toastStore.info("Reverted hunk in draft.");
      return;
    }
    try {
      if (onSave) {
        await onSave(reverted);
      } else {
        const repo = effectiveRepo ?? $repoStore.currentPath;
        if (!repo) throw new Error("No active repository");
        await invoke("cmd_write_file_content", {
          repoPath: repo,
          filePath,
          content: reverted,
          expectedBase: diskBase,
        });
        await repoStore.refresh();
      }
      cmHost?.replaceDocument(reverted, false);
      diffRefreshNonce += 1;
      toastStore.info("Reverted hunk.");
    } catch (err: unknown) {
      repoStore.setError(describeError(err, "repo"));
    }
  }

  async function handleCopy() {
    const textToCopy = isEditing ? editDraft : content;
    if (!(await copyText(textToCopy))) {
      repoStore.setError("Couldn't copy file content to clipboard");
      return;
    }
    copied = true;
    setTimeout(() => (copied = false), 1800);
  }

  /** The selected range as `lo <= hi`, or null with no line selected. */
  let selectionRange = $derived(
    selectedLine === null
      ? null
      : { lo: Math.min(selectedLine, selectedLineEnd ?? selectedLine), hi: Math.max(selectedLine, selectedLineEnd ?? selectedLine) },
  );
  /** The checkout this file is in, and the repository whose terminal and tray it uses. */
  let sendCheckout = $derived(agentSend?.checkout ?? $repoStore.currentPath ?? "");
  let sendRepo = $derived(agentSend?.repoPath ?? $repoStore.currentPath ?? "");
  /** The one rule (`recipient.ts`) the panel sends by, over the sessions it last published. */
  let recipients = $derived(
    recipientView($recipientDirectory[sendRepo] ?? [], { checkout: sendCheckout || null, stickyId: $recipientChoice[sendRepo] }),
  );
  let recipientText = $derived(recipients.chosen ? recipientLabel(recipients.chosen) : null);
  let rangeText = $derived(
    selectionRange
      ? `L${selectionRange.lo}${selectionRange.hi !== selectionRange.lo ? `–${selectionRange.hi}` : ""}`
      : null,
  );
  let pickerOpen = $state(false);
  let pickerAnchor: HTMLElement | undefined = $state();
  const pickerDismissal = $derived<PopoverOptions>({
    anchor: { kind: "element", element: pickerAnchor, gap: 4, place: "below", align: "end" },
    estimate: { width: 220, height: 120 },
    inset: 8,
    dismiss: { inside: "[data-agent-recipient-picker], [data-agent-recipient-trigger]", pointer: "pointerdown", escape: "capture" },
    onDismiss: () => (pickerOpen = false),
  });

  function formatAgentSelectionRef(): string {
    return formatSelectionRef(filePath, selectionRange?.lo ?? null, selectionRange?.hi ?? null);
  }

  function sendSelectionToAgent() {
    if (!onSendSelectionToAgent || !filePath) return;
    onSendSelectionToAgent(formatAgentSelectionRef(), sendCheckout || undefined);
  }

  function sendSelectionContent() {
    if (!onSendSelectionToAgent || !filePath) return;
    if (!selectionRange) {
      toastStore.error("Select lines first: click a line number, shift-click to extend.");
      return;
    }
    const composed = composeSelectionContent({
      path: filePath,
      checkoutName: displayName(sendCheckout || filePath),
      startLine: selectionRange.lo,
      lines: rawLines.slice(selectionRange.lo - 1, selectionRange.hi),
      unsaved: draftContent !== null ? draftContent !== editBaseline : isEditing && editDraft !== editBaseline,
    });
    if (!composed.text) {
      toastStore.error("That selection is past the end of the file.");
      return;
    }
    if (composed.omittedLines > 0) {
      toastStore.warning(`The selection is too long to send whole: ${composed.omittedLines} lines were left out, and the text says so.`);
    }
    onSendSelectionToAgent(composed.text, sendCheckout || undefined);
  }

  function addSelectionToTray() {
    if (!onSendSelectionToAgent || !filePath) return;
    if (!selectionRange) {
      toastStore.error("Select lines first: click a line number, shift-click to extend.");
      return;
    }
    const added = addToTray(sendRepo, {
      checkout: sendCheckout,
      path: filePath,
      startLine: selectionRange.lo,
      endLine: selectionRange.hi,
    });
    if (!added.ok) toastStore.error(added.reason);
    else if (added.added) toastStore.info(`Added ${rangeText} of ${filePath} to the context tray (up to ${MAX_TRAY_ENTRIES}).`);
    else toastStore.info("That range is already in the context tray.");
  }

  const selectionOwner = {};
  $effect(() => {
    const range = selectionRange;
    if (!onSendSelectionToAgent || !range || !filePath) return;
    setActiveSelection(selectionOwner, {
      path: filePath,
      startLine: range.lo,
      endLine: range.hi,
      sendReference: sendSelectionToAgent,
      sendContent: sendSelectionContent,
      addToTray: addSelectionToTray,
    });
    return () => clearActiveSelection(selectionOwner);
  });

  function jumpActiveSymbolDefinition(): void {
    const lineText = rawLines[(selectedLine ?? 1) - 1] ?? "";
    const ident = pickIdentifierOnLine(lineText, selectedColumn);
    if (ident) void jumpToSymbolDefinition(ident);
  }

  $effect(() => {
    if (typeof window === "undefined") return;
    const onKeymapAction = (rawEvent: Event) => {
      if (rawEvent.defaultPrevented || isEditing) return;
      if (!codeViewerRoot || codeViewerRoot.getClientRects().length === 0) return;
      const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
      if (action === "code.goto_definition") {
        rawEvent.preventDefault();
        jumpActiveSymbolDefinition();
      }
    };
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
  });

  function handleKeydown(e: KeyboardEvent) {
    const macos = $hostPlatform.os === "macos";
    const target = e.target as HTMLElement | null;
    const targetTag = target?.tagName;
    const inTextInput =
      targetTag === "INPUT" ||
      targetTag === "TEXTAREA" ||
      (isEditing && Boolean(target?.closest(".cm-content")));
    if (keymapStore.getState().leaderActive) {
      return;
    }
    if (!inTextInput && keymapStore.isLeaderTrigger(e, macos)) {
      return;
    }
    const sendChord = (e.metaKey || e.ctrlKey) && onSendSelectionToAgent;
    if (sendChord && e.altKey && !e.shiftKey && e.code === "KeyL" && !e.getModifierState("AltGraph")) {
      e.preventDefault();
      e.stopPropagation();
      addSelectionToTray();
      return;
    }
    if (sendChord && !e.altKey && e.shiftKey && e.key.toLowerCase() === "l") {
      e.preventDefault();
      e.stopPropagation();
      sendSelectionContent();
      return;
    }
    if (sendChord && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "l") {
      e.preventDefault();
      e.stopPropagation();
      sendSelectionToAgent();
      return;
    }
    if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "f") {
      e.preventDefault();
      e.stopPropagation();
      const cmSel = cmHost?.getSelectedText() ?? "";
      const seed = cmSel.trim() ? cmSel.split("\n")[0] : extractSelectionSeed(undefined, codeViewerRoot);
      void findFieldRef?.openFind(seed);
      return;
    }
    if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "g") {
      e.preventDefault();
      e.stopPropagation();
      void findFieldRef?.openLine();
      return;
    }
    if (e.key === "F3" && !e.metaKey && !e.ctrlKey && !e.altKey && isSearchOpen && matchCount > 0) {
      e.preventDefault();
      e.stopPropagation();
      if (e.shiftKey) prevMatch();
      else nextMatch();
      return;
    }
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
      if (isEditing) {
        e.preventDefault();
        void saveChanges();
      }
      return;
    }
    if (!isEditing && !inTextInput) {
      const codeKeyHit = keymapStore.resolve(e, "view:code", macos);
      if (codeKeyHit?.kind === "unbound") {
        e.preventDefault();
        return;
      }
      if (codeKeyHit?.kind === "action" && codeKeyHit.action === "code.goto_definition") {
        const lineText = rawLines[(selectedLine ?? 1) - 1] ?? "";
        const ident = pickIdentifierOnLine(lineText, selectedColumn);
        if (ident) {
          e.preventDefault();
          e.stopPropagation();
          void jumpToSymbolDefinition(ident);
        }
        return;
      }
    }
    if (e.key === "F12" && !isEditing && !e.metaKey && !e.ctrlKey && !e.altKey) {
      const lineText = rawLines[(selectedLine ?? 1) - 1] ?? "";
      const ident = pickIdentifierOnLine(lineText, selectedColumn);
      if (ident) {
        e.preventDefault();
        e.stopPropagation();
        void jumpToSymbolDefinition(ident);
      }
      return;
    }
    if (!isEditing && !isSearchOpen && !inTextInput && !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey) {
      const lower = e.key.toLowerCase();
      if (pendingGdPrefix) {
        pendingGdPrefix = false;
        if (pendingGdTimer !== null) {
          clearTimeout(pendingGdTimer);
          pendingGdTimer = null;
        }
        const seqHit = keymapStore.resolveSequence("g", e, "view:code");
        if (seqHit?.kind === "unbound") {
          e.preventDefault();
          return;
        }
        if (seqHit?.kind === "action" && seqHit.action === "code.goto_definition") {
          const lineText = rawLines[(selectedLine ?? 1) - 1] ?? "";
          const ident = pickIdentifierOnLine(lineText, selectedColumn);
          if (ident) {
            e.preventDefault();
            e.stopPropagation();
            void jumpToSymbolDefinition(ident);
          }
          return;
        }
      }
      if (lower === "g" && !pendingGdPrefix) {
        pendingGdPrefix = true;
        if (pendingGdTimer !== null) clearTimeout(pendingGdTimer);
        pendingGdTimer = setTimeout(() => {
          pendingGdPrefix = false;
          pendingGdTimer = null;
        }, 600);
        return;
      }
      if (lower === "d" && pendingGdPrefix) {
        pendingGdPrefix = false;
        if (pendingGdTimer !== null) {
          clearTimeout(pendingGdTimer);
          pendingGdTimer = null;
        }
        const lineText = rawLines[(selectedLine ?? 1) - 1] ?? "";
        const ident = pickIdentifierOnLine(lineText, selectedColumn);
        if (ident) {
          e.preventDefault();
          e.stopPropagation();
          void jumpToSymbolDefinition(ident);
        }
        return;
      }
      pendingGdPrefix = false;
    }
    if (e.key === "Escape") {
      if (isSearchOpen) {
        e.preventDefault();
        e.stopPropagation();
        findFieldRef?.close();
        return;
      }
    }
  }

  // Lazy-load and mount CodeMirror 6 on client mount so startup & non-code tabs pay zero cost.
  onMount(() => {
    if (!cmContainer) return;
    void import("../../editor/codemirrorHost").then((mod) => {
      if (destroyed || !cmContainer) return;
      cmModule = mod;
      cmHost = mod.mountCodeMirrorHost({
        parent: cmContainer,
        initialDoc: displayText,
        editable: isEditing && !readOnly && !editBlockedReason && !isSaving,
        wordWrap,
        showBlame,
        getFilePath: () => filePath,
        getReadOnly: () => readOnly || editBlockedReason !== null,
        onDocChange: (nextText) => {
          onEditInput(nextText);
        },
        onSelectionChange: (sel) => {
          selectedLine = sel.line;
          selectedLineEnd = sel.lineEnd;
          selectedColumn = sel.column;
        },
        onLineNumberClick: (lineNum, shiftKey) => {
          handleLineClick(lineNum, shiftKey);
        },
        onJumpToSymbol: (symbolName) => {
          void jumpToSymbolDefinition(symbolName);
        },
        diffCallbacks: {
          onStageHunk: handleStageHunk,
          onUnstageHunk: handleUnstageHunk,
          onRevertHunk: handleRevertHunk,
        },
      });
      cmReady = true;
    });
  });

  onDestroy(() => {
    destroyed = true;
    cmHost?.destroy();
    cmHost = null;
  });

  // File identity & shared draft synchronization
  $effect(() => {
    const path = filePath;
    const restored = draftContent;
    const source = editBaseline;
    if (path !== previousFilePath) {
      previousFilePath = path;
      restoredBefore = restored;
      untrack(() => {
        editorGeneration += 1;
        editDraft = restored ?? source;
        isEditing = restored !== null;
        isSaving = false;
        saveSuccess = false;
        selectedLine = null;
        selectedLineEnd = null;
        selectedColumn = 1;
        cmHost?.replaceDocument(restored ?? source, true);
      });
      return;
    }
    const droppedDraft = restoredBefore !== null && restored === null;
    restoredBefore = restored;
    if (restored !== null && !isEditing) {
      untrack(() => {
        editDraft = restored;
        isEditing = true;
        cmHost?.replaceDocument(restored, false);
      });
    } else if (restored === null && !isEditing) {
      untrack(() => {
        editDraft = source;
        cmHost?.replaceDocument(source, false);
      });
    } else if (restored !== null) {
      untrack(() => {
        if (editDraft !== restored) {
          editDraft = restored;
          cmHost?.replaceDocument(restored, false);
        }
      });
    } else if (droppedDraft) {
      untrack(() => {
        if (editDraft === source) return;
        editDraft = source;
        isEditing = false;
        cmHost?.replaceDocument(source, false);
      });
    }
  });

  // Sync CodeMirror compartments and decorations when reactive inputs change
  $effect(() => {
    if (!cmReady || !cmHost) return;
    cmHost.setEditable(isEditing && !readOnly && !editBlockedReason && !isSaving);
  });

  $effect(() => {
    if (!cmReady || !cmHost) return;
    cmHost.setWordWrap(wordWrap);
  });

  $effect(() => {
    if (!cmReady || !cmHost) return;
    cmHost.setBlameVisible(showBlame);
  });

  $effect(() => {
    if (!cmReady || !cmHost) return;
    cmHost.setBlameLines(blameLines);
  });

  $effect(() => {
    if (!cmReady || !cmHost) return;
    cmHost.setSyntax({
      language,
      treeSitterLines,
      treeSitterText,
      showWhitespace,
      matchesByLine,
    });
  });

  $effect(() => {
    if (!cmReady || !cmHost) return;
    cmHost.setSymbolIntel(symbolIntel);
  });

  $effect(() => {
    if (!cmReady || !cmHost) return;
    cmHost.setSelectedLines(
      selectionRange?.lo ?? null,
      selectionRange?.hi ?? null,
    );
  });

  $effect(() => {
    if (!cmReady || !cmHost || !cmModule) return;
    const liveHunks =
      isEditing && editDraft !== editBaseline
        ? cmModule.computeLiveDraftHunks(editBaseline, editDraft)
        : [];
    const model: GitDiffModel = cmModule.buildGitDiffModel(
      unstagedDiffText,
      stagedDiffText,
      liveHunks,
    );
    cmHost.setDiffModel(model);
  });

  $effect(() => {
    if (!cmReady || !cmHost) return;
    cmHost.setAllHunksExpanded(showInlineDiff);
  });

  // Global reveal requests (e.g., terminal path:line:col clicks, DevMap jumps)
  $effect(() => {
    const path = filePath;
    const lineCount = rawLines.length;
    const pending = $revealRequest;
    if (!path || lineCount === 0 || !pending || pending.path !== path) return;
    const target = consumeReveal(path);
    if (!target) return;
    const line = Math.min(target.line, lineCount);
    const col = clampColumnForLine(line, target.column);
    untrack(() => {
      selectedLine = line;
      selectedLineEnd = null;
      selectedColumn = col;
      cmHost?.goToLine(line, col, 0, false);
    });
  });

  let appliedRevealSeq = 0;
  $effect(() => {
    const target = revealTarget;
    const lineCount = rawLines.length;
    if (!target || lineCount === 0 || target.seq === appliedRevealSeq) return;
    appliedRevealSeq = target.seq;
    if (!target.line || target.line <= 0) return;
    const line = Math.min(target.line, lineCount);
    const col = clampColumnForLine(line, target.column);
    untrack(() => {
      selectedLine = line;
      selectedLineEnd = null;
      selectedColumn = col;
      cmHost?.goToLine(line, col, 0, false);
    });
  });

  // Calculate indentation stats
  let indentInfo = $derived.by(() => {
    let twoSpaces = 0;
    let fourSpaces = 0;
    let tabs = 0;
    for (const l of rawLines.slice(0, 50)) {
      if (l.startsWith("\t")) tabs++;
      else if (l.startsWith("    ")) fourSpaces++;
      else if (l.startsWith("  ")) twoSpaces++;
    }
    if (tabs > twoSpaces && tabs > fourSpaces) return "Tabs";
    if (fourSpaces > twoSpaces) return "Spaces: 4";
    return "Spaces: 2";
  });
</script>

<div
  bind:this={codeViewerRoot}
  class="flex flex-col h-full bg-background font-sans text-xs min-h-0 relative overflow-hidden select-text"
  onkeydown={handleKeydown}
  tabindex="0"
  role="textbox"
  aria-multiline="true"
  aria-readonly={isEditing ? "false" : "true"}
  aria-label="Code viewer"
>
  <div
    class="relative shrink-0 gp-section-edge select-none"
    data-tip-place="above"
  >
    <div bind:this={actionBar} class="gp-header-scroll">
      <div class="flex items-center justify-between gap-2 px-3 py-1.5 min-w-max w-full">
    <div class="flex items-center gap-2 shrink-0">
      <span class="text-meta font-mono text-textMuted">{rawLines.length}{linesTruncated ? "+" : ""} lines</span>
      <span class="text-faint">•</span>
      <span class="text-meta font-mono text-textMuted">{(byteSize / 1024).toFixed(1)} KB</span>
      <span class="text-faint">•</span>
      <span class="text-micro font-mono uppercase px-1.5 py-0.5 rounded bg-accent/15 text-accent font-semibold">{language}</span>
      {#if eolLabel}
        <span class="text-faint">•</span>
        <span
          class="text-meta font-mono {eol === 'mixed' ? 'text-warn font-semibold' : 'text-textMuted'}"
          title={eol === "mixed" ? editBlockedReason : `Line endings: ${eolLabel}, kept on save`}
          data-testid="code-eol"
        >{eolLabel}</span>
      {/if}
      {#if invalidUtf8Bytes > 0}
        <span
          class="text-micro font-semibold px-1.5 py-0.5 rounded bg-warn/15 text-warn"
          role="status"
          title={editBlockedReason}
          data-testid="code-lossy"
        >Not UTF-8 · {invalidUtf8Bytes} byte{invalidUtf8Bytes === 1 ? "" : "s"} shown as {"\u{FFFD}"}</span>
      {/if}
      {#if hasUnsavedChanges}
        <span class="text-micro font-semibold text-warn" role="status">Unsaved</span>
      {/if}

      <div class="ml-2 flex min-w-0 items-center gap-1">
        <FindField
          bind:this={findFieldRef}
          bind:open={isSearchOpen}
          bind:mode={searchMode}
          bind:query={searchQuery}
          bind:caseSensitive={isCaseSensitive}
          bind:regex={isRegex}
          bind:input={searchInputEl}
          registerControl
          label="Find in file"
          placeholder="Find in file…"
          shortcut={shortcutTextLabel("⌘F", $hostPlatform.os)}
          goToShortcut={shortcutTextLabel("⌘G", $hostPlatform.os)}
          lineCount={rawLines.length}
          status={matchLabel(linesTruncated ? { ...searchResult, truncated: true } : searchResult, currentMatchIdx)}
          invalid={searchResult.invalid}
          hasMatches={matchCount > 0}
          onstep={(delta) => (delta === 1 ? nextMatch() : prevMatch())}
          ongotoline={handleGoToLine}
          onclose={handleFindClose}
        />
      </div>

      {#if onSendSelectionToAgent}
        <button
          type="button"
          onclick={sendSelectionToAgent}
          data-testid="code-send-to-agent"
          class="gp-btn py-0.5! px-2! flex items-center gap-1 text-meta border-accent/35 text-accent"
          title={recipientText
            ? `Send ${rangeText ? `${rangeText} of ` : ""}${filePath} as @file#Lstart-Lend to ${recipientText}. ${shortcutTextLabel("⌘⇧L", $hostPlatform.os)} sends the lines themselves.`
            : $recipientDirectory[sendRepo]
              ? "No live agent or shell session to send to: open one first"
              : "No terminal has reported its sessions yet: this opens the terminal, and says so if it has no live agent or shell to send to"}
        >
          <Send size={11} />
          <span>{rangeText ? `Send ${rangeText}` : "Send @file"}{#if recipientText}<span data-testid="code-send-recipient"> → {recipientText}</span>{/if}</span>
          <span class="gp-keycap text-micro!">{shortcutTextLabel("⌘L", $hostPlatform.os)}</span>
        </button>
        {#if recipients.options.length > 1}
          <button
            type="button"
            bind:this={pickerAnchor}
            onclick={() => (pickerOpen = !pickerOpen)}
            data-agent-recipient-trigger
            data-testid="code-send-recipient-picker"
            class="gp-icon-btn text-accent"
            data-size="sm"
            aria-haspopup="menu"
            aria-expanded={pickerOpen}
            aria-label="Choose which session receives sends"
            title="Choose which session receives sends"
          >
            <ChevronDown size={12} />
          </button>
        {/if}
        <button
          type="button"
          onclick={addSelectionToTray}
          data-testid="code-add-to-tray"
          class="gp-btn py-0.5! px-2! flex items-center gap-1 text-meta"
          title="Set this range aside in the context tray, to insert with others ({shortcutTextLabel('⌥⌘L', $hostPlatform.os)})"
        >
          <ListPlus size={11} />
          <span>Tray</span>
        </button>
        {#if pickerOpen && recipients.options.length > 1}
          <div
            use:portal={"body"}
            use:popover={pickerDismissal} out:popoverExit
            data-agent-recipient-picker
            class="fixed gp-menu gp-pop p-1 min-w-48 max-w-[calc(100vw-16px)] flex flex-col font-sans"
            style="z-index: {LAYERS.MENU}"
            role="menu"
            aria-label="Session that receives sends"
            data-testid="code-send-recipient-menu"
          >
            {#each recipients.options as option (option.id)}
              <button
                type="button"
                role="menuitemradio"
                aria-checked={option.id === recipients.chosen?.id}
                class="gp-menu-item text-meta text-left px-2 py-1 rounded flex items-center gap-2 {option.id === recipients.chosen?.id ? 'text-accent' : 'text-textPrimary'}"
                data-testid="code-send-recipient-option"
                onclick={() => {
                  chooseRecipient(sendRepo, option.id);
                  pickerOpen = false;
                  restoreFocusTo(pickerAnchor);
                }}
              >
                <span class="truncate">{recipientOptionLabel(option)}</span>
                {#if option.id === recipients.chosen?.id}<Check size={11} class="shrink-0" />{/if}
              </button>
            {/each}
          </div>
        {/if}
      {/if}
    </div>

    <div class="flex items-center gap-1.5 shrink-0">
      <button
        type="button"
        onclick={() => (outlineOpen = !outlineOpen)}
        aria-pressed={outlineOpen}
        data-testid="code-outline-toggle"
        class="gp-btn py-0.5! px-2! flex items-center gap-1 text-meta {outlineOpen ? 'text-accent bg-accent/15 border-accent/35' : 'text-textMuted hover:text-textPrimary'}"
        title="Toggle DevMap symbol outline rail ({symbolIntel?.entries.length ?? 0} symbols)"
      >
        <ListTree size={12} />
        <span>Outline{#if symbolIntel && symbolIntel.entries.length > 0} ({symbolIntel.entries.length}){/if}</span>
      </button>

      <button
        type="button"
        onclick={() => (wordWrap = !wordWrap)}
        class="gp-icon-btn {wordWrap ? 'text-accent bg-accent/15' : 'text-textMuted hover:text-textPrimary'}"
        title="Toggle word wrap"
      >
        <WrapText size={13} />
      </button>

      <button
        type="button"
        onclick={() => (showWhitespace = !showWhitespace)}
        class="gp-icon-btn {showWhitespace ? 'text-accent bg-accent/15' : 'text-textMuted hover:text-textPrimary'}"
        title="Show whitespace"
      >
        <span class="font-mono text-meta font-semibold">·_</span>
      </button>

      <!-- Zoom Controls -->
      <div class="flex items-center rounded-full border border-edge bg-surface px-1.5 py-0.5 gap-1">
        <button
          type="button"
          onclick={() => (zoomPercent = Math.max(CODE_ZOOM_MIN, zoomPercent - 10))}
          class="text-textMuted hover:text-textPrimary text-micro px-1"
          title="Zoom out"
        >−</button>
        <span class="text-micro font-mono text-textMuted min-w-8 text-center">{zoomPercent}%</span>
        <button
          type="button"
          onclick={() => (zoomPercent = Math.min(CODE_ZOOM_MAX, zoomPercent + 10))}
          class="text-textMuted hover:text-textPrimary text-micro px-1"
          title="Zoom in"
        >+</button>
      </div>

      <div class="h-3.5 w-1 rounded-full bg-border/50 mx-1" aria-hidden="true"></div>

      <!-- Edit & Save Controls -->
      {#if !isEditing && !readOnly}
        <button
          type="button"
          onclick={startEdit}
          disabled={editBlockedReason !== null}
          title={editBlockedReason ?? undefined}
          class="gp-btn px-2.5! flex items-center gap-1 text-meta" data-size="sm"
        >
          <Edit3 size={12} class="text-accent" />
          <span>Edit</span>
        </button>
      {:else if isEditing && !readOnly}
        <button
          type="button"
          onclick={cancelEdit}
          class="gp-btn px-2.5! flex items-center gap-1 text-meta text-textMuted" data-size="sm"
        >
          <RotateCcw size={12} />
          <span>Cancel</span>
        </button>
        <button
          type="button"
          onclick={saveChanges}
          disabled={isSaving || !hasUnsavedChanges}
          class="gp-btn-primary px-3! flex items-center gap-1 text-meta" data-size="sm"
        >
          {#if isSaving}
            <Loader2 size={12} class="animate-spin" />
          {:else}
            <Save size={12} />
          {/if}
          <span>Save ({shortcutTextLabel("⌘S", $hostPlatform.os)})</span>
        </button>
      {/if}

      <button
        type="button"
        onclick={handleCopy}
        class="gp-btn px-2.5! flex items-center gap-1 text-meta" data-size="sm"
        title="Copy whole file content"
      >
        {#if copied}
          <Check size={12} class="text-ok" />
          <span class="text-ok font-semibold">Copied</span>
        {:else}
          <Copy size={12} class="text-textMuted" />
          <span>Copy</span>
        {/if}
      </button>
    </div>
      </div>
    </div>
    <ScrollCue target={actionBar} axis="x" />
  </div>

  <!-- Unified CodeMirror 6 Surface (shared across read, edit, diff, and blame) -->
  <div class="flex-1 min-h-0 relative overflow-hidden bg-background flex flex-col">
    {#if linesTruncated}
      <div class="shrink-0 px-3 py-1.5 text-meta text-warn bg-warn/10">
        Showing the first {MAX_RENDER_LINES.toLocaleString()} lines. Open the file externally to view the rest.
      </div>
    {/if}
    <div class="relative flex-1 w-full min-h-0 flex">
      <div class="relative flex-1 min-w-0 min-h-0">
        <div
          bind:this={cmContainer}
          data-testid="codemirror-surface"
          class="h-full w-full font-mono text-xs overflow-hidden"
          style="font-size: {0.75 * (zoomPercent / 100)}rem; --gp-cm-line-height: {rowPx}px;"
        ></div>
        {#if !cmReady}
          <pre
            class="pointer-events-none absolute inset-0 m-0 p-3 font-mono text-xs text-textPrimary whitespace-pre overflow-hidden bg-background"
            style="font-size: {0.75 * (zoomPercent / 100)}rem; line-height: {rowPx}px;"
          >{displayText.slice(0, 8192)}</pre>
        {/if}
        {#if matchTicks.length > 0}
          <div class="pointer-events-none absolute inset-y-1 right-0.5 w-1.5" aria-hidden="true" data-find-overview>
            {#each matchTicks as tick}
              <span
                class="absolute inset-x-0 h-0.5 rounded-full {tick.active ? 'bg-warn' : 'bg-warn/45'}"
                style:top="{tick.topPercent}%"
              ></span>
            {/each}
          </div>
        {/if}
      </div>
      {#if outlineOpen}
        <aside
          data-testid="code-symbol-outline"
          aria-label="Symbol outline"
          class="w-60 shrink-0 bg-surface/60 flex flex-col min-h-0 overflow-hidden select-none"
        >
          <div class="px-2.5 py-1.5 flex items-center justify-between gap-2 bg-surface/80">
            <span class="gp-label">Symbols ({symbolIntel?.entries.length ?? 0})</span>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Close symbol outline"
              onclick={() => (outlineOpen = false)}
            >
              <X size={12} />
            </button>
          </div>
          <div class="flex-1 overflow-y-auto p-1.5 space-y-0.5">
            {#if !symbolIntel || !symbolIntel.available}
              <p class="px-2 py-2 text-micro text-textMuted">
                {symbolIntel?.reason ?? "No DevMap symbols indexed for this file yet."}
              </p>
            {:else if symbolIntel.entries.length === 0}
              <p class="px-2 py-2 text-micro text-textMuted">No top-level symbols in this file.</p>
            {:else}
              {#each symbolIntel.entries as entry (`${entry.symbol.qualified_name}:${entry.symbol.span_start_line}`)}
                <button
                  type="button"
                  class="w-full text-left px-2 py-1 rounded-lg hover:bg-surfaceHover flex items-center gap-1.5 text-meta {selectedLine === entry.symbol.span_start_line ? 'bg-accent/15 text-accent' : 'text-textPrimary'}"
                  onclick={() => handleGoToLine(entry.symbol.span_start_line, 1)}
                  title={`${entry.symbol.qualified_name} · line ${entry.symbol.span_start_line} (${entry.callerCount} callers, ${entry.calleeCount} callees)`}
                >
                  <span class="font-mono text-micro text-textMuted shrink-0 w-7 truncate">{entry.symbol.kind.slice(0, 3)}</span>
                  <span class="truncate font-mono text-micro flex-1">{entry.symbol.symbol_name}</span>
                  <span class="font-mono text-micro text-textMuted shrink-0">:{entry.symbol.span_start_line}</span>
                  {#if entry.callerCount > 0 || entry.calleeCount > 0}
                    <span class="font-mono text-micro text-accent shrink-0">↓{entry.callerCount}↑{entry.calleeCount}</span>
                  {/if}
                </button>
              {/each}
            {/if}
          </div>
        </aside>
      {/if}
    </div>
  </div>

  <!-- Bottom Status Bar -->
  <div class="relative shrink-0 gp-section-edge text-micro font-mono text-textMuted select-none">
    <div bind:this={statusBar} class="gp-header-scroll">
      <div class="flex items-center justify-between gap-3 px-3 py-1 min-w-max w-full">
    <div class="flex items-center gap-3 shrink-0">
      <button
        type="button"
        onclick={() => void findFieldRef?.openLine()}
        disabled={rawLines.length === 0}
        class="hover:text-textPrimary transition-colors cursor-pointer disabled:cursor-default disabled:hover:text-textMuted"
        title="Go to line ({shortcutTextLabel('⌘G', $hostPlatform.os)})"
        data-status-goto-line
      ><span>Ln {selectedLine ?? 1}, Col {selectedColumn}</span></button>
      <span>•</span>
      <span>{indentInfo}</span>
      <span>•</span>
      <span>UTF-8</span>
      {#if saveSuccess}
        <span class="text-ok font-semibold flex items-center gap-1">✓ Saved</span>
      {/if}
    </div>
    <div class="flex items-center gap-3 shrink-0">
      <span>{rawLines.length} lines</span>
      <span>•</span>
      <span class="text-accent font-semibold">{language.toUpperCase()}</span>
    </div>
      </div>
    </div>
    <ScrollCue target={statusBar} axis="x" />
  </div>
</div>
