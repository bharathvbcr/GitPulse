<script lang="ts">
  import { untrack } from "svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { densityStore } from "../../stores/densityStore";
  import { CODE_ZOOM_MAX, CODE_ZOOM_MIN, rowHeight, scaledRowHeight } from "../../ui/density";
  import { invoke } from "../../ipc/invoke";
  import {
    detectLanguageFromPath,
    tokenizeLineWithCarry,
    createCarryIndex,
    tokenClass,
    type SupportedLanguage,
    type SyntaxToken,
  } from "../../files/syntaxHighlight";
  import {
    highlightDocument,
    usesTreeSitter,
  } from "../../diff/highlight";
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
    ChevronUp,
    ListPlus,
    ListTree,
    ArrowUpRight,
    ArrowDownLeft,
    X,
    Plus,
    Minus,
    Undo2,
  } from "@lucide/svelte";
  import {
    extractIdentifierAt,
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
  import VirtualList from "../VirtualList.svelte";
  import ScrollCue from "../ScrollCue.svelte";
  import FindField from "../FindField.svelte";
  import {
    buildMatchTicks,
    findMatches,
    firstMatchFrom,
    matchLabel,
    sliceTokensWithMatches,
    stepMatch,
    type LineMatchRange,
  } from "../../text/lineSearch";
  import { extractSelectionSeed } from "../../files/fileSearchTarget";
  import { debounce } from "../../async/debounce";
  import { SEARCH_DEBOUNCE_MS } from "../../files/searchLimits";
  import type { BlameLine, LineEnding } from "../../files/types";
  import type { DiffPayload } from "../../repos/storeTypes";
  import { parseUnifiedDiff, type AnnotatedDiffLine } from "../../diff/wordDiff";
  import { buildFilePatchFromLines } from "../../diff/patchBuilder";
  import {
    buildInlineDiffModel,
    findAdjacentHunk,
    type InlineDiffHunk,
  } from "../../diff/inlineDiffGutter";
  import { shortHash } from "../../format";
  import { isUncommittedLine } from "../../metrics/blameTimeline";

  let {
    filePath,
    content,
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
    blameLens = false,
    diffLens = false,
    onRefreshFile,
  }: {
    filePath: string;
    content: string;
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
    /** When true, renders a synchronized inline Git blame column beside line numbers without unmounting the editor. */
    blameLens?: boolean;
    /** When true, highlights changed lines inline and shows the inline diff navigation bar. */
    diffLens?: boolean;
    /** Called after reverting a hunk in the working tree so the parent reloads disk contents. */
    onRefreshFile?: () => Promise<void> | void;
  } = $props();

  let ROW_HEIGHT = $derived(rowHeight("code", $densityStore));
  let actionBar: HTMLDivElement | undefined = $state();
  let statusBar: HTMLDivElement | undefined = $state();
  const OVERSCAN = 20;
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
  /** One height for the virtual slot and the row box, so they cannot overlap. */
  let rowPx = $derived(scaledRowHeight(ROW_HEIGHT, zoomPercent));

  let selectedLine = $state<number | null>(null);
  let selectedLineEnd = $state<number | null>(null);
  let selectedColumn = $state<number>(1);
  let codeViewerRoot: HTMLDivElement | undefined = $state();

  // DevMap inline intelligence: symbol outline rail, caller/callee counts, and Go-to-Definition.
  let outlineOpen = $state(false);
  let symbolIntel = $state<FileSymbolIntelligence | null>(null);
  let symbolIntelGuard: ReturnType<typeof createAsyncGuard> | null = null;
  let pendingGdPrefix = false;
  let pendingGdTimer: ReturnType<typeof setTimeout> | null = null;

  $effect(() => {
    // The repository key alone: `$repoStore` would re-run this on every publish.
    const repo = $currentRepoPath;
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

  // Inline diff gutter + hunk peek state
  let unstagedDiffLines = $state.raw<AnnotatedDiffLine[]>([]);
  let stagedDiffLines = $state.raw<AnnotatedDiffLine[]>([]);
  let diffRefreshSeq = $state(0);
  let diffGuard: ReturnType<typeof createAsyncGuard> | null = null;
  let activeHunkId = $state<string | null>(null);
  let hunkAnchorEl = $state<HTMLElement | undefined>(undefined);
  let hunkActionPending = $state(false);

  const activeFileStatus = $derived.by(() => {
    if (readOnly || !filePath) return null;
    return $repoStore.statuses.find((s) => s.path === filePath) ?? null;
  });
  const activeFileDiffKey = $derived(
    activeFileStatus
      ? `${activeFileStatus.status_code}:${Number(activeFileStatus.is_staged)}:${activeFileStatus.additions}:${activeFileStatus.deletions}`
      : "",
  );
  const diffModel = $derived(buildInlineDiffModel(unstagedDiffLines, stagedDiffLines));
  const activeHunk = $derived(activeHunkId ? (diffModel.hunksById.get(activeHunkId) ?? null) : null);
  const activeHunkIndex = $derived(
    activeHunk ? diffModel.hunks.findIndex((h) => h.id === activeHunk.id) : -1,
  );
  const hunkPopoverOptions = $derived<PopoverOptions>({
    anchor: { kind: "element", element: hunkAnchorEl, gap: 6, place: "below", align: "start" },
    estimate: { width: 460, height: 240 },
    inset: 8,
    dismiss: {
      inside: "[data-hunk-peek-popover], [data-diff-marker]",
      pointer: "pointerdown",
      escape: "capture",
    },
    onDismiss: () => {
      activeHunkId = null;
    },
  });

  $effect(() => {
    const repo = agentSend?.repoPath ?? $currentRepoPath;
    const path = filePath;
    const statusKey = activeFileDiffKey;
    const forceFetch = diffLens;
    const _seq = diffRefreshSeq;
    const _contentLen = content.length;
    diffGuard?.cancel();
    if (readOnly || !repo || !path || (!statusKey && !forceFetch)) {
      unstagedDiffLines = [];
      stagedDiffLines = [];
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
    ]).then(([unstagedPayload, stagedPayload]) => {
      if (!guard.isLive()) return;
      unstagedDiffLines = unstagedPayload?.content ? parseUnifiedDiff(unstagedPayload.content) : [];
      stagedDiffLines = stagedPayload?.content ? parseUnifiedDiff(stagedPayload.content) : [];
    });
  });

  // Synchronized inline blame gutter lens
  let blameLines = $state.raw<BlameLine[]>([]);
  let blameLoading = $state(false);
  let blameError = $state<string | null>(null);
  let hoverBlameCommit = $state<string | null>(null);
  let blameGuard: ReturnType<typeof createAsyncGuard> | null = null;
  const blameByLine = $derived.by(() => {
    const map = new Map<number, BlameLine>();
    for (const line of blameLines) map.set(line.line_no, line);
    return map;
  });

  $effect(() => {
    const repo = agentSend?.repoPath ?? $currentRepoPath;
    const path = filePath;
    const enabled = blameLens;
    const _seq = diffRefreshSeq;
    blameGuard?.cancel();
    if (!enabled || readOnly || !repo || !path) {
      blameLoading = false;
      blameError = null;
      return;
    }
    const guard = createAsyncGuard();
    blameGuard = guard;
    blameLoading = true;
    blameError = null;
    void invoke<BlameLine[]>("cmd_get_file_blame", {
      repoPath: repo,
      filePath: path,
      revision: null,
    })
      .then((lines) => {
        if (!guard.isLive()) return;
        blameLines = lines;
        blameLoading = false;
      })
      .catch((err: unknown) => {
        if (!guard.isLive()) return;
        blameLines = [];
        blameLoading = false;
        blameError = describeError(err, "repo");
      });
  });

  function formatBlameDate(timestamp: number): string {
    if (!timestamp) return "";
    const d = new Date(timestamp * 1000);
    return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
  }

  function openHunkPeek(hunkId: string, anchor?: HTMLElement | null) {
    if (activeHunkId === hunkId) {
      activeHunkId = null;
      return;
    }
    if (anchor) hunkAnchorEl = anchor;
    activeHunkId = hunkId;
  }

  function navigateHunk(direction: 1 | -1) {
    const next = findAdjacentHunk(diffModel.hunks, activeHunkId, selectedLine ?? 1, direction);
    if (!next) return;
    selectedLine = next.anchorLine;
    selectedLineEnd = null;
    selectedColumn = 1;
    scrollToLine(next.anchorLine - 1);
    if (activeHunkId !== null) {
      activeHunkId = next.id;
    }
  }

  async function runHunkAction(hunk: InlineDiffHunk, action: "stage" | "unstage" | "revert") {
    if (hunkActionPending) return;
    const sourceLines = hunk.source === "staged" ? stagedDiffLines : unstagedDiffLines;
    const patch = buildFilePatchFromLines(sourceLines, filePath, new Set(hunk.changeIndices));
    if (!patch) {
      toastStore.error("Could not build patch for this hunk.");
      return;
    }
    if (action === "revert") {
      const target = repoStore.captureTarget();
      const unsavedNote = hasUnsavedChanges
        ? " You also have unsaved editor edits in this file."
        : "";
      const confirmed = await askConfirm({
        title: "Revert Hunk?",
        message: `Revert this hunk (+${hunk.addedCount} / -${hunk.deletedCount}) in ${filePath}? This modifies the file on disk and cannot be undone.${unsavedNote}`,
        confirmLabel: "Revert Hunk",
        cancelLabel: "Cancel",
      });
      if (!confirmed) return;
      hunkActionPending = true;
      try {
        const outcome = await repoStore.revertSelectivePatch(patch, target);
        if (!outcome.ok) return;
        activeHunkId = null;
        diffRefreshSeq += 1;
        await onRefreshFile?.();
        toastStore.info("Reverted hunk.");
      } finally {
        hunkActionPending = false;
      }
      return;
    }

    hunkActionPending = true;
    try {
      const outcome = await repoStore.stageSelectivePatch(patch, action === "stage");
      if (!outcome.ok) return;
      activeHunkId = null;
      diffRefreshSeq += 1;
      toastStore.info(action === "stage" ? "Staged hunk." : "Unstaged hunk.");
    } finally {
      hunkActionPending = false;
    }
  }

  $effect(() => () => {
    symbolIntelGuard?.cancel();
    diffGuard?.cancel();
    blameGuard?.cancel();
    if (pendingGdTimer !== null) clearTimeout(pendingGdTimer);
  });

  async function jumpToSymbolDefinition(symbolName: string) {
    const repo = $repoStore.currentPath;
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

  function handleTokenClick(event: MouseEvent, lineText: string, clickedText: string, tokenStartOffset: number) {
    if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
    const direct = extractIdentifierAt(lineText, tokenStartOffset + 1);
    const symbolName = direct?.name ?? pickIdentifierOnLine(clickedText, 1);
    if (!symbolName) return;
    event.preventDefault();
    event.stopPropagation();
    void jumpToSymbolDefinition(symbolName);
  }

  function tokenOffsetInLine(tokens: readonly SyntaxToken[], tokenIndex: number): number {
    let offset = 0;
    for (let i = 0; i < tokenIndex; i += 1) {
      offset += tokens[i]?.text.length ?? 0;
    }
    return offset;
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
  let editorTextareaEl: HTMLTextAreaElement | undefined = $state();

  let scrollTop = $state(0);
  let editScrollLeft = $state(0);
  /** Fixed pixel width of the left gutter (diff bar + optional blame column + line numbers). */
  let gutterWidthPx = $derived(12 + (blameLens ? 176 : 0) + 48);

  function handleEditorScroll(event: Event) {
    const el = event.currentTarget as HTMLTextAreaElement;
    scrollTop = el.scrollTop;
    editScrollLeft = el.scrollLeft;
  }

  $effect(() => {
    const el = editorTextareaEl;
    if (!isEditing || !el) return;
    if (Math.abs(el.scrollTop - scrollTop) > 0.5) {
      el.scrollTop = scrollTop;
    }
  });

  let language = $derived<SupportedLanguage>(detectLanguageFromPath(filePath));
  /**
   * Why this file must not be edited here, or null. The textarea cannot hold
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
   * The text as the textarea will hand it back: its value turns CRLF into LF.
   * Comparing drafts against `content` itself would mark every CRLF file
   * dirty on the first keystroke; the backend restores CRLF on save.
   */
  let editBaseline = $derived(content.replace(/\r\n/g, "\n"));
  let eolLabel = $derived(eol === "mixed" ? "Mixed EOL" : eol ? eol.toUpperCase() : null);
  let hasUnsavedChanges = $derived(dirty || (isEditing && editDraft !== editBaseline));

  // One split, not two. `linesTruncated` used to re-split the whole file just
  // to compare a length and then throw the array away — a second full pass and
  // a second full allocation, on a string that can be 80,000 lines long, every
  // time either input changed.
  let splitFile = $derived.by(() => {
    const text = isEditing ? editDraft : content;
    const lines = text.split("\n");
    const truncated = lines.length > MAX_RENDER_LINES;
    return { lines: truncated ? lines.slice(0, MAX_RENDER_LINES) : lines, truncated };
  });
  let rawLines = $derived(splitFile.lines);
  let linesTruncated = $derived(splitFile.truncated);

  /**
   * Where each line starts: inside a block comment, a template literal, or
   * ordinary code.
   *
   * Rebuilt whenever the text or the language changes, and extended lazily as
   * the window moves — a virtualized row cannot be coloured correctly from its
   * own text alone, because the construct that governs it may have opened
   * thousands of lines earlier.
   */
  let carryAt = $derived.by(() => createCarryIndex(splitFile.lines, language));
  let byteSize = $derived(content.length);

  /**
   * Whole-file tree-sitter tokens when MarkDev has a grammar for this
   * language. `null` means "use the regex tokenizer" — either no grammar, or
   * the IPC call failed / is still in flight. Never treat an empty array as
   * "highlighted": that would paint a tree-sitter language as plain text
   * while the request is outstanding. Raw: a whole-document token table,
   * only ever replaced, never edited in place.
   */
  let treeSitterLines = $state.raw<SyntaxToken[][] | null>(null);
  let treeSitterGuard: ReturnType<typeof createAsyncGuard> | null = null;

  $effect(() => {
    const lang = language;
    const text = isEditing ? editDraft : content;
    treeSitterGuard?.cancel();
    treeSitterLines = null;
    // A file past the render cap is drawn only up to the cap, so a
    // whole-document pass would tokenize lines nobody can scroll to.
    // `highlightDocument` itself refuses anything over the backend's 1 MiB.
    if (!usesTreeSitter(lang) || isEditing || linesTruncated) return;
    const guard = createAsyncGuard();
    treeSitterGuard = guard;
    void highlightDocument(lang, text).then((lines) => {
      if (!guard.isLive()) return;
      treeSitterLines = lines;
    });
  });

  function tokensForLine(line: string, lineIdx: number): SyntaxToken[] {
    const cached = treeSitterLines?.[lineIdx];
    if (cached) return cached;
    return tokenizeLineWithCarry(line ?? "", language, carryAt(lineIdx)).tokens;
  }

  /**
   * Debounced copy of the query. `searchQuery` is bound to the input, so the
   * scan would otherwise re-run on every keystroke over the whole file.
   */
  let debouncedQuery = $state("");
  const applySearchQuery = debounce((q: string) => (debouncedQuery = q), SEARCH_DEBOUNCE_MS);
  $effect(() => {
    const next = searchQuery;
    // An emptied box clears immediately: waiting to REMOVE highlighting reads
    // as lag, and costs nothing to do now.
    if (next === "") {
      applySearchQuery.cancel();
      debouncedQuery = "";
      return;
    }
    applySearchQuery(next);
  });

  // Search matches across lines. The loop this replaced never advanced past a
  // zero-length match, so a pattern like `a*` or `\b` — anything a user can
  // type into a regex box — spun forever. `text/lineSearch` owns it now, and
  // the diff viewer's find bar runs the same code: it also refuses a pattern
  // whose nesting can backtrack catastrophically, bounds the scan with a
  // deadline, and caps the match list while reporting the cap honestly.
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
      Math.max(0, Math.floor(untrack(() => scrollTop) / Math.max(1, untrack(() => rowPx)))),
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
    isSearchOpen && !isEditing && searchMatches.length > 0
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

  function focusEditorAt(lineNum: number, column: number, length = 0, shouldFocus = false) {
    if (!isEditing || !editorTextareaEl) return;
    let offset = Math.max(0, column - 1);
    for (let i = 0; i < lineNum - 1; i += 1) {
      offset += (rawLines[i]?.length ?? 0) + 1;
    }
    if (shouldFocus) editorTextareaEl.focus();
    editorTextareaEl.setSelectionRange(offset, offset + Math.max(0, length));
    editorTextareaEl.scrollTop = Math.max(0, (lineNum - 1) * Math.max(1, rowPx) - 80);
  }

  function scrollToMatch(idx: number) {
    const match = searchMatches[idx];
    if (!match) return;
    selectedLine = match.lineIndex + 1;
    selectedLineEnd = null;
    selectedColumn = match.colStart + 1;
    if (isEditing && editorTextareaEl) {
      focusEditorAt(match.lineIndex + 1, match.colStart + 1, match.length, false);
    } else {
      scrollToLine(match.lineIndex);
    }
  }

  function scrollToLine(lineIdx: number) {
    scrollTop = Math.max(0, lineIdx * rowPx - 80);
  }

  function handleGoToLine(targetInput: unknown, column?: number | null) {
    const num = goToLineTarget(targetInput, rawLines.length);
    if (num === null) return;
    const col = clampColumnForLine(num, column);
    selectedLine = num;
    selectedLineEnd = null;
    selectedColumn = col;
    if (isEditing && editorTextareaEl) {
      focusEditorAt(num, col, 0, true);
    } else {
      scrollToLine(num - 1);
    }
  }

  function handleLineClick(lineNum: number, event: MouseEvent) {
    if (event.shiftKey && selectedLine !== null) {
      selectedLineEnd = lineNum;
    } else {
      selectedLine = lineNum;
      selectedLineEnd = null;
      selectedColumn = 1;
    }
  }

  function handleFindClose() {
    if (isEditing && editorTextareaEl) {
      editorTextareaEl.focus({ preventScroll: true });
    } else if (codeViewerRoot) {
      codeViewerRoot.focus({ preventScroll: true });
    }
  }

  function startEdit() {
    if (readOnly || editBlockedReason) return;
    editDraft = draftContent ?? editBaseline;
    isEditing = true;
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
  }

  function onEditInput(event: Event) {
    const value = (event.currentTarget as HTMLTextAreaElement).value;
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
        const repo = $repoStore.currentPath;
        if (!repo) throw new Error("No active repository");
        // Standalone use has no draft owner to remember the base, so the
        // file is saved against the version this viewer was handed.
        await invoke("cmd_write_file_content", {
          repoPath: repo,
          filePath: path,
          content: contentToSave,
          expectedBase: diskBase,
        });
        await repoStore.refresh();
      }
      if (filePath !== path || editorGeneration !== generation) return;
      // A newer input should remain visibly dirty even if an older write just
      // completed. The parent applies the same saved-content comparison.
      if (editDraft !== contentToSave) return;
      isEditing = false;
      saveSuccess = true;
      setTimeout(() => (saveSuccess = false), 2000);
    } catch (err: unknown) {
      repoStore.setError(describeError(err, "repo"));
    } finally {
      if (filePath === path && editorGeneration === generation) isSaving = false;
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

  /** The reference for what is selected, or for the whole file with no line selected. */
  function formatAgentSelectionRef(): string {
    return formatSelectionRef(filePath, selectionRange?.lo ?? null, selectionRange?.hi ?? null);
  }

  function sendSelectionToAgent() {
    if (!onSendSelectionToAgent || !filePath) return;
    onSendSelectionToAgent(formatAgentSelectionRef(), sendCheckout || undefined);
  }

  /** Sends the selected lines themselves: a fenced block, cut at the bound with the cut stated. */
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
      // The lines are a draft, not the file, only while it differs from what was read. The draft
      // is the shared one when the host supplies it: another view of this file may be the one
      // typing, and this viewer's own buffer only follows it.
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

  // The palette's way to this selection; see `activeSelection.ts`.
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
    const targetTag = (e.target as HTMLElement | null)?.tagName;
    const inTextInput = targetTag === "INPUT" || targetTag === "TEXTAREA";
    if (keymapStore.getState().leaderActive) {
      return;
    }
    if (!inTextInput && keymapStore.isLeaderTrigger(e, macos)) {
      return;
    }
    const sendChord = (e.metaKey || e.ctrlKey) && onSendSelectionToAgent;
    // ⌥ changes `key` on macOS, so the chord with it is matched by the physical key.
    // Ctrl+Alt is AltGr on some Windows layouts, where it types a character instead.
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
      void findFieldRef?.openFind(extractSelectionSeed(editorTextareaEl, codeViewerRoot));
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
        activeHunkId = null;
        editScrollLeft = 0;
      });
      return;
    }
    const droppedDraft = restoredBefore !== null && restored === null;
    restoredBefore = restored;
    if (restored !== null && !isEditing) {
      untrack(() => {
        editDraft = restored;
        isEditing = true;
      });
    } else if (restored === null && !isEditing) {
      untrack(() => {
        editDraft = source;
      });
    } else if (restored !== null) {
      // The draft is shared with another view of this file (the Code page and
      // a terminal split hold one): follow its typing instead of keeping a
      // textarea that could save over it. Our own input already equals it.
      untrack(() => {
        if (editDraft !== restored) editDraft = restored;
      });
    } else if (droppedDraft) {
      // Saved or discarded in the other view. A buffer that now equals the
      // file stays open, as after an Overwrite from the banner; one that does
      // not (a discard) has nothing left to keep and goes back to the file.
      untrack(() => {
        if (editDraft === source) return;
        editDraft = source;
        isEditing = false;
      });
    }
  });

  /**
   * Lands on a line someone else named — today, a `path:line:col` reference
   * clicked in the terminal.
   *
   * Gated on the line count rather than on the path alone: the request is
   * recorded before the file is read, so acting on arrival would scroll a
   * viewer that has no rows yet and land at zero. `rawLines.length` becoming
   * non-zero is the earliest moment the destination exists.
   *
   * `consumeReveal` is keyed on this viewer's own path, so a request meant for
   * another file is left in place rather than eaten here, and it clears on
   * collection — which is what keeps this effect from re-firing every time the
   * draft changes a keystroke at a time.
   */
  $effect(() => {
    const path = filePath;
    const lineCount = rawLines.length;
    // Read through the store so a request made while this file is already
    // open (a hit in the palette or Search for the shown file) re-runs the
    // effect; `consumeReveal` alone reads the slot untracked.
    const pending = $revealRequest;
    if (!path || lineCount === 0 || !pending || pending.path !== path) return;
    const target = consumeReveal(path);
    if (!target) return;
    // A reference can name a line past the end of the file it was written
    // about; clamp rather than refuse, so the file still opens near the mark.
    const line = Math.min(target.line, lineCount);
    const col = clampColumnForLine(line, target.column);
    untrack(() => {
      selectedLine = line;
      selectedLineEnd = null;
      selectedColumn = col;
      if (isEditing && editorTextareaEl) {
        focusEditorAt(line, col, 0, false);
      } else {
        scrollToLine(line - 1);
      }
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
      if (isEditing && editorTextareaEl) {
        focusEditorAt(line, col, 0, false);
      } else {
        scrollToLine(line - 1);
      }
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
  <!--
    Editor chrome. The two clusters used to share one justify-between row and
    painted over each other, and over the first source line, once the editor
    was narrower than their content. The row now scrolls, and tips from it
    open above the bar so they do not cover the file.
  -->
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
        title="Word wrap (edit mode)"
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

  <!-- Main Code Surface -->
  <div class="flex-1 min-h-0 relative overflow-hidden bg-background flex flex-col">
    {#if linesTruncated && !isEditing}
      <div class="shrink-0 px-3 py-1.5 text-meta text-warn bg-warn/10">
        Showing the first {MAX_RENDER_LINES.toLocaleString()} lines. Open the file externally to view the rest.
      </div>
    {/if}
    {#if diffLens && !readOnly}
      <div
        class="shrink-0 px-3 py-1 bg-surface/70 gp-section-edge flex items-center justify-between gap-2 text-micro select-none"
        data-testid="code-diff-lens-bar"
      >
        <div class="flex items-center gap-2 font-mono">
          <span class="font-semibold text-info">Inline Diff</span>
          {#if diffModel.hunks.length > 0}
            <span class="text-textMuted">{diffModel.hunks.length} {diffModel.hunks.length === 1 ? "hunk" : "hunks"}</span>
            <span class="text-ok">+{diffModel.totalAdded}</span>
            <span class="text-danger">-{diffModel.totalDeleted}</span>
          {:else}
            <span class="text-textMuted">No uncommitted changes in this file</span>
          {/if}
        </div>
        {#if diffModel.hunks.length > 0}
          <div class="flex items-center gap-1">
            <button
              type="button"
              onclick={() => navigateHunk(-1)}
              class="gp-icon-btn text-textMuted hover:text-textPrimary"
              data-size="sm"
              aria-label="Previous change"
              title="Previous change"
            >
              <ChevronUp size={12} />
            </button>
            <button
              type="button"
              onclick={() => navigateHunk(1)}
              class="gp-icon-btn text-textMuted hover:text-textPrimary"
              data-size="sm"
              aria-label="Next change"
              title="Next change"
            >
              <ChevronDown size={12} />
            </button>
          </div>
        {/if}
      </div>
    {/if}
    {#if blameLens && blameError}
      <div class="shrink-0 px-3 py-1 bg-danger/10 text-danger text-micro select-none" role="status">
        Blame unavailable: {blameError}
      </div>
    {/if}

    <!-- Unified Syntax-Highlighted Surface (Read-Only + Highlighted Edit Overlay) -->
    <div class="relative flex-1 w-full min-h-0 flex">
      <div class="relative flex-1 min-w-0 min-h-0">
        <div
          class="font-mono text-xs min-w-full h-full"
          style="font-size: {0.75 * (zoomPercent / 100)}rem;"
        >
          <VirtualList
            items={rawLines}
            rowHeight={rowPx}
            overscan={OVERSCAN}
            contentWidth={!isEditing}
            bind:scrollTop
            class="h-full"
          >
            {#snippet row(line, lineIdx)}
              {@const lineNum = lineIdx + 1}
              {@const isHighlighted = selectedLine !== null &&
                (selectedLineEnd === null
                  ? selectedLine === lineNum
                  : lineNum >= Math.min(selectedLine, selectedLineEnd) && lineNum <= Math.max(selectedLine, selectedLineEnd))}
              {@const lineText = line ?? ""}
              {@const tokens = tokensForLine(lineText, lineIdx)}
              {@const lineMatches = matchesByLine.get(lineIdx) ?? []}
              {@const spans = lineMatches.length > 0
                ? sliceTokensWithMatches(lineText, tokens, lineMatches, (text) => ({ text, type: "text" as const }))
                : null}
              {@const symEntry = symbolIntel?.byStartLine.get(lineNum) ?? null}
              {@const marker = diffModel.markersByLine.get(lineNum) ?? null}
              {@const blameEntry = blameLens ? (blameByLine.get(lineNum) ?? null) : null}
              {@const prevBlameEntry = blameLens && lineNum > 1 ? (blameByLine.get(lineNum - 1) ?? null) : null}
              {@const sameBlameAsPrev = Boolean(blameEntry && prevBlameEntry && blameEntry.commit_id === prevBlameEntry.commit_id)}
              {@const blameHovered = Boolean(blameEntry && hoverBlameCommit && blameEntry.commit_id === hoverBlameCommit)}
              {@const diffTint = diffLens && marker
                ? marker.kind === "add"
                  ? "bg-ok/10"
                  : marker.kind === "modify"
                    ? "bg-warn/10"
                    : "bg-danger/10"
                : ""}
              <div
                class="relative flex items-center {isEditing ? 'w-full' : 'w-max min-w-full'} overflow-hidden {isHighlighted
                  ? 'bg-accent/15'
                  : blameHovered
                    ? 'bg-accent/10'
                    : diffTint
                      ? diffTint
                      : 'hover:bg-surface/50'}"
                style:height="{rowPx}px"
                style:line-height="{rowPx}px"
              >
                {#if isHighlighted}
                  <span class="absolute inset-y-0 left-0 w-[2px] bg-accent" aria-hidden="true"></span>
                {/if}

                <!-- Inline Diff Gutter Slot (12px) -->
                <div class="w-3 shrink-0 self-stretch flex items-center justify-center select-none">
                  {#if marker}
                    <button
                      type="button"
                      data-diff-marker
                      data-diff-kind={marker.kind}
                      data-diff-source={marker.source}
                      data-testid="diff-gutter-marker"
                      onclick={(e) => {
                        e.stopPropagation();
                        openHunkPeek(marker.hunkId, e.currentTarget as HTMLElement);
                      }}
                      aria-label="{marker.source === 'staged' ? 'Staged' : 'Unstaged'} {marker.kind} change at line {lineNum}"
                      title="{marker.source === 'staged' ? 'Staged' : 'Unstaged'} {marker.kind === 'delete' ? `${marker.deletedCount} deleted line${marker.deletedCount === 1 ? '' : 's'}` : marker.kind}{marker.hasStaged && marker.hasUnstaged ? ' (staged & unstaged)' : ''} — click to inspect hunk"
                      class="w-full h-full flex items-center justify-center cursor-pointer hover:bg-surfaceHover/80"
                    >
                      {#if marker.kind === "delete"}
                        <span
                          class="w-2 h-1 rounded-xs {marker.source === 'staged' ? 'bg-info' : 'bg-danger'}"
                          aria-hidden="true"
                        ></span>
                      {:else}
                        <span
                          class="w-[3px] h-full {marker.source === 'staged'
                            ? (marker.kind === 'add' ? 'bg-ok/45 ring-1 ring-inset ring-ok' : 'bg-warn/45 ring-1 ring-inset ring-warn')
                            : (marker.kind === 'add' ? 'bg-ok' : 'bg-warn')}"
                          aria-hidden="true"
                        ></span>
                      {/if}
                    </button>
                  {/if}
                </div>

                <!-- Synchronized Inline Blame Gutter Column (176px when enabled) -->
                {#if blameLens}
                  <div
                    role="group"
                    aria-label="Git blame for line {lineNum}"
                    data-blame-line={lineNum}
                    data-blame-target-line={isHighlighted ? "true" : undefined}
                    class="w-44 shrink-0 self-stretch px-1.5 flex items-center gap-1.5 text-micro font-mono select-none overflow-hidden bg-surface/35"
                    data-testid="code-inline-blame-cell"
                    onpointerenter={() => { hoverBlameCommit = blameEntry?.commit_id ?? null; }}
                    onpointerleave={() => { hoverBlameCommit = null; }}
                  >
                    {#if blameLoading && blameLines.length === 0}
                      <span class="text-faint truncate">Loading…</span>
                    {:else if blameEntry && !sameBlameAsPrev}
                      {@const uncommitted = isUncommittedLine(blameEntry)}
                      {#if uncommitted}
                        <span class="text-warn truncate flex-1" title="Uncommitted change">Uncommitted</span>
                      {:else}
                        <button
                          type="button"
                          onclick={(e) => {
                            e.stopPropagation();
                            repoStore.inspectCommitInHistory(blameEntry.commit_id);
                          }}
                          class="text-accent hover:underline shrink-0 cursor-pointer"
                          title="Inspect commit {shortHash(blameEntry.commit_id)} ({blameEntry.author_name})"
                        >{shortHash(blameEntry.commit_id)}</button>
                        <span class="text-textMuted truncate flex-1" title={blameEntry.author_name}>{blameEntry.author_name}</span>
                        <span class="text-faint shrink-0">{formatBlameDate(blameEntry.timestamp)}</span>
                      {/if}
                    {/if}
                  </div>
                {/if}

                <button
                  type="button"
                  onclick={(e) => handleLineClick(lineNum, e)}
                  class="w-12 shrink-0 self-stretch text-right pr-3 pl-1 select-none text-meta font-mono text-faint hover:text-textPrimary transition-colors cursor-pointer"
                >
                  {lineNum}
                </button>

                <div
                  class="pl-2 pr-4 whitespace-pre flex items-center {isEditing ? 'flex-1 overflow-hidden pointer-events-none' : ''}"
                >
                  <div
                    class="flex items-center whitespace-pre"
                    style:transform={isEditing && editScrollLeft ? `translateX(-${editScrollLeft}px)` : undefined}
                  >
                    {#if tokens.length === 0}
                      <span>&nbsp;</span>
                    {:else if spans}
                      {#each spans as span}
                        <span
                          class="{tokenClass(span.type)} {span.match === 'active'
                            ? 'rounded-sm bg-warn text-onWarn'
                            : span.match === 'match'
                              ? 'rounded-sm bg-warn/30'
                              : ''}"
                        >
                          {#if showWhitespace}
                            {span.text.replace(/ /g, '·').replace(/\t/g, '→   ')}
                          {:else}
                            {span.text}
                          {/if}
                        </span>
                      {/each}
                    {:else}
                      {#each tokens as token, tokIdx}
                        <!-- Justified: Cmd/Ctrl+click navigates to symbol definition without altering keyboard tab order on thousands of inline tokens. -->
                        <!-- svelte-ignore a11y_no_static_element_interactions -->
                        <!-- svelte-ignore a11y_click_events_have_key_events -->
                        <span
                          class="{tokenClass(token.type)} {!isEditing && (token.type === 'variable' || token.type === 'property' || token.type === 'type' || token.type === 'function') ? 'hover:underline decoration-accent/50' : ''}"
                          title={!isEditing && (token.type === 'variable' || token.type === 'property' || token.type === 'type' || token.type === 'function') ? `${shortcutTextLabel('⌘', $hostPlatform.os)}-click or F12 / gd for definition` : undefined}
                          onclick={(e) => { if (!isEditing) handleTokenClick(e, lineText, token.text, tokenOffsetInLine(tokens, tokIdx)); }}
                        >
                          {#if showWhitespace}
                            {token.text.replace(/ /g, '·').replace(/\t/g, '→   ')}
                          {:else}
                            {token.text}
                          {/if}
                        </span>
                      {/each}
                    {/if}
                    {#if symEntry && !isEditing}
                      <span
                        class="ml-3 inline-flex items-center gap-1 select-none font-sans text-micro"
                        data-testid="code-symbol-pills"
                      >
                        <span
                          class="gp-chip px-1.5! py-0! text-micro!"
                          data-tone={symEntry.callerCount > 0 ? "accent" : "neutral"}
                          title={symEntry.sampleCallers.length > 0
                            ? `Callers:\n${symEntry.sampleCallers.map((c) => `• ${c.source_symbol} (${c.source_file})`).join("\n")}`
                            : "No known callers"}
                        >
                          <ArrowDownLeft size={9} />{symEntry.callerCount}{symEntry.callersWalkIncomplete ? "+" : ""}
                        </span>
                        <span
                          class="gp-chip px-1.5! py-0! text-micro!"
                          data-tone="neutral"
                          title={symEntry.sampleCallees.length > 0
                            ? `Callees:\n${symEntry.sampleCallees.map((c) => `• ${c.target_symbol} (${c.target_file})`).join("\n")}`
                            : "No known callees"}
                        >
                          <ArrowUpRight size={9} />{symEntry.calleeCount}{symEntry.calleesWalkIncomplete ? "+" : ""}
                        </span>
                      </span>
                    {/if}
                  </div>
                </div>
              </div>
            {/snippet}
          </VirtualList>
        </div>

        {#if isEditing}
          <!-- Synchronized transparent textarea over the syntax-highlighted line layer -->
          <textarea
            bind:this={editorTextareaEl}
            value={editDraft}
            oninput={onEditInput}
            onscroll={handleEditorScroll}
            disabled={isSaving}
            spellcheck="false"
            aria-label="Edit {filePath}"
            data-testid="code-editor-overlay"
            class="absolute top-0 right-0 bottom-0 pl-2 pr-4 py-0 bg-transparent font-mono text-xs text-transparent caret-textPrimary selection:bg-accent/30 focus:outline-hidden resize-none border-none {wordWrap ? 'whitespace-pre-wrap' : 'whitespace-pre overflow-auto'}"
            style="left: {gutterWidthPx}px; font-size: {0.75 * (zoomPercent / 100)}rem; line-height: {rowPx}px;"
          ></textarea>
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

  <!-- Anchored Hunk Peek Popover -->
  {#if activeHunk && hunkAnchorEl}
    <div
      use:portal={"body"}
      use:popover={hunkPopoverOptions}
      out:popoverExit
      data-hunk-peek-popover
      data-testid="hunk-peek-popover"
      class="fixed gp-menu gp-pop w-[min(520px,calc(100vw-16px))] max-h-80 flex flex-col overflow-hidden font-sans"
      style="z-index: {LAYERS.MENU}"
      role="dialog"
      aria-label="Hunk diff peek"
    >
      <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 bg-surface/80 gp-section-edge select-none">
        <div class="flex items-center gap-1.5 min-w-0">
          <span
            class="gp-chip px-1.5! py-0! text-micro!"
            data-tone={activeHunk.source === "staged" ? "ok" : "warn"}
          >{activeHunk.source === "staged" ? "Staged" : "Unstaged"}</span>
          <span class="font-mono text-micro text-textMuted truncate">{activeHunk.header}</span>
        </div>
        <div class="flex items-center gap-1 shrink-0">
          <span class="font-mono text-micro text-textMuted">{activeHunkIndex + 1}/{diffModel.hunks.length}</span>
          <button
            type="button"
            onclick={() => navigateHunk(-1)}
            disabled={diffModel.hunks.length <= 1}
            class="gp-icon-btn text-textMuted hover:text-textPrimary"
            data-size="sm"
            aria-label="Previous change"
            title="Previous change"
          >
            <ChevronUp size={12} />
          </button>
          <button
            type="button"
            onclick={() => navigateHunk(1)}
            disabled={diffModel.hunks.length <= 1}
            class="gp-icon-btn text-textMuted hover:text-textPrimary"
            data-size="sm"
            aria-label="Next change"
            title="Next change"
          >
            <ChevronDown size={12} />
          </button>
          <button
            type="button"
            onclick={() => (activeHunkId = null)}
            class="gp-icon-btn text-textMuted hover:text-textPrimary"
            data-size="sm"
            aria-label="Close hunk peek"
            title="Close"
          >
            <X size={12} />
          </button>
        </div>
      </div>

      <div class="flex-1 overflow-auto gp-scroll font-mono text-micro bg-background py-1">
        {#each activeHunk.lines as hline, idx (idx)}
          <div
            class="flex items-start px-2 whitespace-pre {hline.type === 'add'
              ? 'bg-ok/15 text-textPrimary'
              : hline.type === 'del'
                ? 'bg-danger/15 text-textPrimary'
                : 'text-textMuted'}"
          >
            <span class="w-8 shrink-0 text-right pr-2 text-faint select-none">{hline.oldNo ?? ""}</span>
            <span class="w-8 shrink-0 text-right pr-2 text-faint select-none">{hline.newNo ?? ""}</span>
            <span class="flex-1">{hline.content}</span>
          </div>
        {/each}
      </div>

      <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 bg-surface/80 gp-section-edge select-none">
        <div class="flex items-center gap-2 font-mono text-micro">
          <span class="text-ok">+{activeHunk.addedCount}</span>
          <span class="text-danger">-{activeHunk.deletedCount}</span>
        </div>
        <div class="flex items-center gap-1.5">
          {#if activeHunk.source === "unstaged"}
            <button
              type="button"
              disabled={hunkActionPending}
              onclick={() => void runHunkAction(activeHunk, "stage")}
              data-testid="hunk-peek-stage"
              class="gp-btn px-2! py-0.5! text-micro flex items-center gap-1 text-ok border-ok/35"
            >
              <Plus size={11} />
              <span>Stage hunk</span>
            </button>
            <button
              type="button"
              disabled={hunkActionPending}
              onclick={() => void runHunkAction(activeHunk, "revert")}
              data-testid="hunk-peek-revert"
              class="gp-btn px-2! py-0.5! text-micro flex items-center gap-1 text-danger border-danger/35"
            >
              <Undo2 size={11} />
              <span>Revert hunk</span>
            </button>
          {:else}
            <button
              type="button"
              disabled={hunkActionPending}
              onclick={() => void runHunkAction(activeHunk, "unstage")}
              data-testid="hunk-peek-unstage"
              class="gp-btn px-2! py-0.5! text-micro flex items-center gap-1 text-warn border-warn/35"
            >
              <Minus size={11} />
              <span>Unstage hunk</span>
            </button>
          {/if}
        </div>
      </div>
    </div>
  {/if}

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
