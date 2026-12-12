<script lang="ts">
  import { untrack } from "svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { platformChord, shortcutTextLabel } from "../../ui/platformCopy";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { CODE_ZOOM_MAX, CODE_ZOOM_MIN, resolveRowHeight } from "../../ui/density";
  import { effectiveCssScale } from "../../ui/uiScale";
  import { invoke } from "../../ipc/invoke";
  import {
    detectBackendLanguageFromPath,
    detectLanguageFromPath,
    tokenizeLineWithCarry,
    createCarryIndex,
    tokenClass,
    type SupportedLanguage,
    type SyntaxToken,
  } from "../../files/syntaxHighlight";
  import {
    highlightDocument,
    usesBackendHighlight,
  } from "../../diff/highlight";
  import { copyText } from "../../desktop/clipboard";
  import { describeError } from "../../ui/copy/describeFailure";
  import { askConfirm } from "../../stores/modalStore";
  import { createAsyncGuard } from "../../async/guard";
  import {
    TextWrap,
    Copy,
    Check,
    PenLine,
    Save,
    RotateCcw,
    LoaderCircle,
    Send,
    ChevronDown,
    ListPlus,
    ListTree,
    ArrowUpRight,
    ArrowDownLeft,
    X,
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
    escapeRegExp,
    findMatches,
    firstMatchFrom,
    matchLabel,
    replaceAllInText,
    replaceMatchInText,
    sliceTokensWithMatches,
    stepMatch,
    type LineMatchRange,
    type SearchResult,
  } from "../../text/lineSearch";
  import { extractSelectionSeed } from "../../files/fileSearchTarget";
  import { debounce } from "../../async/debounce";
  import { SEARCH_DEBOUNCE_MS } from "../../files/searchLimits";
  import {
    closeDocumentBuffer,
    getDocumentLines,
    openDocumentBuffer,
    searchDocumentBuffer,
    type ViewportDocumentInfo,
  } from "../../files/documentBufferClient";
  import { MAX_VIRTUAL_SCROLL_HEIGHT, rowIndexToScrollTop, type VirtualWindow } from "../../dom/virtualWindow";
  import type { LineEnding } from "../../files/types";

  let {
    filePath,
    content,
    repoPath = null,
    folderMode = false,
    viewportDocument = null,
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
  }: {
    filePath: string;
    content: string;
    /** Repository or folder root for opening oversized files via DocumentBufferService. */
    repoPath?: string | null;
    folderMode?: boolean;
    /** Rust DocumentBufferService handle when an oversized file (>8 MiB) bypassed full-blob transfer. */
    viewportDocument?: ViewportDocumentInfo | null;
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
  } = $props();

  let actionBar: HTMLDivElement | undefined = $state();
  let statusBar: HTMLDivElement | undefined = $state();
  const OVERSCAN = 20;
  const MAX_RENDER_LINES = 80_000;
  const MAX_INLINE_EDIT_BYTES = 8 * 1024 * 1024;
  const DOC_WINDOW_PREFETCH = 120;

  let ownedDocHandle = $state<ViewportDocumentInfo | null>(null);
  let activeViewportDoc = $derived(viewportDocument ?? ownedDocHandle);
  let viewportActive = $derived(activeViewportDoc !== null);
  let docWindowStart = $state(0);
  let docWindowLines = $state.raw<readonly string[]>([]);
  let docViewportHeight = 0;
  let docWindowSeq = 0;
  let backendSearchResult = $state.raw<SearchResult>({
    matches: [],
    truncated: false,
    invalid: false,
  });
  let backendSearchSeq = 0;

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
  let rowPx = $derived(
    resolveRowHeight("code", $interfaceStore.density, $effectiveCssScale, zoomPercent),
  );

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
    if (!repo || !path || isEditing) {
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

  // Unified inline find, replace & go-to-line state
  let isSearchOpen = $state(false);
  let searchMode = $state<"find" | "line">("find");
  let searchQuery = $state("");
  let isCaseSensitive = $state(false);
  let isRegex = $state(false);
  let isWholeWord = $state(false);
  let isReplaceOpen = $state(false);
  let replaceQuery = $state("");
  let currentMatchIdx = $state(0);
  let searchInputEl: HTMLInputElement | undefined = $state();
  let findFieldRef: ReturnType<typeof FindField> | undefined = $state();
  let editorTextareaEl: HTMLTextAreaElement | undefined = $state();

  let scrollTop = $state(0);

  let language = $derived<SupportedLanguage>(detectLanguageFromPath(filePath));
  let backendLanguage = $derived(detectBackendLanguageFromPath(filePath));
  // One split, not two. Decoupled from `editDraft`: typing in edit mode never
  // re-splits the whole file string or recomputes read-only line derivations.
  let splitFile = $derived.by(() => {
    if (viewportDocument) {
      return { lines: [] as string[], truncated: false };
    }
    const text = content;
    const lines = text.split("\n");
    const truncated = lines.length > MAX_RENDER_LINES;
    return { lines: truncated ? lines.slice(0, MAX_RENDER_LINES) : lines, truncated };
  });
  let rawLines = $derived(splitFile.lines);
  let linesTruncated = $derived(splitFile.truncated);
  let totalLineCount = $derived(activeViewportDoc ? activeViewportDoc.line_count : rawLines.length);
  let byteSize = $derived(activeViewportDoc ? activeViewportDoc.byte_size : content.length);
  let displayTruncated = $derived(linesTruncated && !viewportActive);

  function lineTextAt(lineIdx: number): string {
    if (viewportActive) {
      if (lineIdx < docWindowStart || lineIdx >= docWindowStart + docWindowLines.length) return "";
      return docWindowLines[lineIdx - docWindowStart] ?? "";
    }
    return rawLines[lineIdx] ?? "";
  }

  /**
   * Why this file must not be edited here, or null. The textarea cannot hold
   * the bytes a lossy decode replaced, nor keep mixed line endings per line,
   * so saving either would silently rewrite the file. The backend refuses
   * the same writes; this keeps the editor from offering them at all.
   */
  let editBlockedReason = $derived(
    activeViewportDoc?.edit_blocked_reason
      ? activeViewportDoc.edit_blocked_reason
      : byteSize > MAX_INLINE_EDIT_BYTES
        ? "This file exceeds the 8 MiB inline editing limit. Open it in an external editor to modify it."
        : invalidUtf8Bytes > 0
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

  // When an inline blob exceeded MAX_RENDER_LINES (80,000 lines) and a repo root
  // is available, promote the viewer to a Rust DocumentBufferService handle so
  // all lines remain viewable and searchable without truncation.
  $effect(() => {
    const repo = repoPath ?? $currentRepoPath;
    const path = filePath;
    const shouldPromote = !viewportDocument && linesTruncated && Boolean(repo) && Boolean(path);
    if (!shouldPromote || !repo) {
      untrack(() => {
        if (ownedDocHandle) {
          const toClose = ownedDocHandle.handle_id;
          ownedDocHandle = null;
          void closeDocumentBuffer(toClose).catch(() => {});
        }
      });
      return;
    }
    const guard = createAsyncGuard();
    void openDocumentBuffer(repo, path, folderMode)
      .then((opened) => {
        if (!guard.isLive() || opened.is_binary) {
          void closeDocumentBuffer(opened.handle_id).catch(() => {});
          return;
        }
        ownedDocHandle = {
          handle_id: opened.handle_id,
          line_count: opened.line_count,
          byte_size: opened.byte_size,
          editable: opened.editable,
          edit_blocked_reason: opened.edit_blocked_reason,
        };
      })
      .catch(() => {});
    return () => {
      guard.cancel();
      untrack(() => {
        if (ownedDocHandle) {
          const toClose = ownedDocHandle.handle_id;
          ownedDocHandle = null;
          void closeDocumentBuffer(toClose).catch(() => {});
        }
      });
    };
  });

  async function fetchDocumentWindow(handleId: number, startLine: number, count: number) {
    const seq = ++docWindowSeq;
    try {
      const res = await getDocumentLines(handleId, Math.max(0, startLine), Math.max(80, count));
      if (seq !== docWindowSeq || activeViewportDoc?.handle_id !== handleId) return;
      docWindowStart = res.start_line;
      docWindowLines = res.lines;
    } catch {
      /* keep existing window lines */
    }
  }

  $effect(() => {
    const handleId = activeViewportDoc?.handle_id ?? null;
    if (handleId === null) {
      untrack(() => {
        docWindowStart = 0;
        docWindowLines = [];
      });
      return;
    }
    untrack(() => {
      docWindowStart = 0;
      docWindowLines = [];
      void fetchDocumentWindow(handleId, 0, 240);
    });
  });

  function handleDocWindowChange(win: VirtualWindow, vh: number) {
    docViewportHeight = vh;
    const handleId = activeViewportDoc?.handle_id ?? null;
    if (handleId === null || totalLineCount === 0) return;
    if (win.start < docWindowStart || win.end > docWindowStart + docWindowLines.length) {
      const nextStart = Math.max(0, win.start - DOC_WINDOW_PREFETCH);
      const nextCount = Math.max(240, win.end - win.start + DOC_WINDOW_PREFETCH * 2);
      void fetchDocumentWindow(handleId, nextStart, nextCount);
    }
  }

  /**
   * Where each line starts: inside a block comment, a template literal, or
   * ordinary code.
   *
   * Rebuilt whenever the text or the language changes, and extended lazily as
   * the window moves — a virtualized row cannot be coloured correctly from its
   * own text alone, because the construct that governs it may have opened
   * thousands of lines earlier.
   */
  let carryAt = $derived.by(() =>
    viewportActive ? (() => undefined) : createCarryIndex(splitFile.lines, language),
  );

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
    const lang = backendLanguage;
    const text = content;
    treeSitterGuard?.cancel();
    treeSitterLines = null;
    // A file past the render cap is drawn only up to the cap, so a
    // whole-document pass would tokenize lines nobody can scroll to.
    // `highlightDocument` itself refuses anything over the backend's 1 MiB.
    if (!usesBackendHighlight(lang) || isEditing || linesTruncated) return;
    if (viewportActive) return;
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

  // Backend full-file search when DocumentBufferService viewport mode is active.
  $effect(() => {
    const handleId = activeViewportDoc?.handle_id ?? null;
    const q = debouncedQuery;
    const cs = isCaseSensitive;
    const rx = isRegex;
    const ww = isWholeWord;
    if (handleId === null || !q.trim()) {
      untrack(() => {
        backendSearchResult = { matches: [], truncated: false, invalid: false };
      });
      return;
    }
    const seq = ++backendSearchSeq;
    // The backend matcher has no whole-word flag, so a whole-word search is
    // sent as a regex bounded by `\b` (Rust's Unicode word boundary, close to
    // the in-memory ASCII lookaround in `text/lineSearch`).
    const backendQuery = ww ? `\\b(?:${rx ? q : escapeRegExp(q)})\\b` : q;
    void searchDocumentBuffer(handleId, backendQuery, {
      caseSensitive: cs,
      regex: rx || ww,
      cancelToken: `code-viewer-search:${handleId}`,
    })
      .then((res) => {
        if (seq !== backendSearchSeq) return;
        backendSearchResult = {
          matches: res.matches.map((m) => ({
            lineIndex: m.line_index,
            colStart: m.col_start,
            length: m.length,
          })),
          truncated: res.truncated,
          invalid: res.invalid,
          reason: res.reason ?? undefined,
        };
      })
      .catch(() => {
        if (seq !== backendSearchSeq) return;
        backendSearchResult = { matches: [], truncated: false, invalid: false };
      });
  });

  // Search matches across lines. The loop this replaced never advanced past a
  // zero-length match, so a pattern like `a*` or `\b` — anything a user can
  // type into a regex box — spun forever. `text/lineSearch` owns it now, and
  // the diff viewer's find bar runs the same code: it also refuses a pattern
  // whose nesting can backtrack catastrophically, bounds the scan with a
  // deadline, and caps the match list while reporting the cap honestly.
  let searchResult = $derived(
    viewportActive
      ? backendSearchResult
      : findMatches(rawLines, debouncedQuery, {
          caseSensitive: isCaseSensitive,
          regex: isRegex,
          wholeWord: isWholeWord,
        }),
  );
  let searchMatches = $derived(searchResult.matches);

  let matchCount = $derived(searchMatches.length);
  let replaceDisabledReason = $derived(
    readOnly ? "This preview is read-only." : editBlockedReason,
  );

  function applyDraftReplacement(nextDraft: string) {
    editDraft = nextDraft;
    onDraftChange?.(nextDraft, editBaseline);
  }

  function handleReplaceOne() {
    if (readOnly || editBlockedReason) return;
    const activeQuery = searchQuery;
    if (!activeQuery.trim()) return;
    if (!isEditing) startEdit();
    const baseText = editDraft;
    const live = findMatches(baseText.split("\n"), activeQuery, {
      caseSensitive: isCaseSensitive,
      regex: isRegex,
      wholeWord: isWholeWord,
    });
    if (live.invalid || live.matches.length === 0) return;
    const targetIdx = Math.max(0, Math.min(currentMatchIdx, live.matches.length - 1));
    const nextDraft = replaceMatchInText(baseText, live.matches[targetIdx], replaceQuery, {
      query: activeQuery,
      regex: isRegex,
      caseSensitive: isCaseSensitive,
      wholeWord: isWholeWord,
    });
    if (nextDraft === baseText) return;
    applyDraftReplacement(nextDraft);
  }

  function handleReplaceAll() {
    if (readOnly || editBlockedReason) return;
    const activeQuery = searchQuery;
    if (!activeQuery.trim()) return;
    if (!isEditing) startEdit();
    const baseText = editDraft;
    const replaced = replaceAllInText(baseText, activeQuery, replaceQuery, {
      caseSensitive: isCaseSensitive,
      regex: isRegex,
      wholeWord: isWholeWord,
    });
    if (replaced.invalid || replaced.count === 0) return;
    applyDraftReplacement(replaced.text);
  }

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
    const signature = `${filePath}\u0000${debouncedQuery}\u0000${isCaseSensitive}\u0000${isRegex}\u0000${isWholeWord}\u0000${searchMatches.length}`;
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
      ? buildMatchTicks(searchMatches, totalLineCount, currentMatchIdx)
      : [],
  );

  function clampColumnForLine(lineNum: number, column?: number | null): number {
    if (column === null || column === undefined || !Number.isInteger(column) || column < 1) {
      return 1;
    }
    const lineLen = lineTextAt(lineNum - 1).length;
    return viewportActive && lineLen === 0 ? column : Math.min(column, lineLen + 1);
  }

  function focusEditorAt(lineNum: number, column: number, length = 0, shouldFocus = false) {
    if (!isEditing || !editorTextareaEl) return;
    let lineStart = 0;
    let currentLine = 1;
    while (currentLine < lineNum && lineStart < editDraft.length) {
      const nl = editDraft.indexOf("\n", lineStart);
      if (nl < 0) {
        lineStart = editDraft.length;
        break;
      }
      lineStart = nl + 1;
      currentLine += 1;
    }
    const offset = Math.min(editDraft.length, lineStart + Math.max(0, column - 1));
    if (shouldFocus) editorTextareaEl.focus();
    editorTextareaEl.setSelectionRange(offset, Math.min(editDraft.length, offset + Math.max(0, length)));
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
    const isScaled = totalLineCount * rowPx > MAX_VIRTUAL_SCROLL_HEIGHT;
    scrollTop = rowIndexToScrollTop(lineIdx, totalLineCount, rowPx, docViewportHeight, isScaled ? 0 : 80);
  }

  function handleGoToLine(targetInput: unknown, column?: number | null) {
    const num = viewportActive
      ? goToLineTarget(targetInput, totalLineCount)
      : goToLineTarget(targetInput, rawLines.length);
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
    const isReplaceChord =
      (macos && e.metaKey && e.altKey && !e.ctrlKey && !e.shiftKey && e.code === "KeyF") ||
      (!macos && e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "h");
    if (isReplaceChord) {
      e.preventDefault();
      e.stopPropagation();
      void findFieldRef?.openReplace(extractSelectionSeed(editorTextareaEl, codeViewerRoot));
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
    // Read through the store so a request made while this file is already
    // open (a hit in the palette or Search for the shown file) re-runs the
    // effect; `consumeReveal` alone reads the slot untracked.
    const lineCount = rawLines.length || (viewportActive ? totalLineCount : 0);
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
    const lineCount = totalLineCount;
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
    const sampleLines = viewportActive ? docWindowLines.slice(0, 50) : rawLines.slice(0, 50);
    for (const l of sampleLines) {
      if (l.startsWith("\t")) tabs++;
      else if (l.startsWith("    ")) fourSpaces++;
      else if (l.startsWith("  ")) twoSpaces++;
    }
    if (tabs > twoSpaces && tabs > fourSpaces) return "Tabs";
    if (fourSpaces > twoSpaces) return "Spaces: 4";
    return "Spaces: 2";
  });
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<!-- Justified: role="textbox" and tabindex={0} are paired dynamically when !isEditing. -->
<div
  bind:this={codeViewerRoot}
  class="flex flex-col h-full bg-background font-sans text-xs min-h-0 relative overflow-hidden select-text"
  onkeydown={handleKeydown}
  tabindex={isEditing ? undefined : 0}
  role={isEditing ? undefined : "textbox"}
  aria-multiline={isEditing ? undefined : "true"}
  aria-readonly={isEditing ? undefined : "true"}
  aria-label={isEditing ? undefined : "Code viewer"}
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
      <span class="text-meta font-mono text-textMuted">{totalLineCount}{displayTruncated ? "+" : ""} lines</span>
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
          bind:wholeWord={isWholeWord}
          bind:replaceOpen={isReplaceOpen}
          bind:replaceQuery={replaceQuery}
          bind:input={searchInputEl}
          showWholeWord
          registerControl
          label="Find in file"
          placeholder="Find in file…"
          shortcut={shortcutTextLabel("⌘F", $hostPlatform.os)}
          goToShortcut={shortcutTextLabel("⌘G", $hostPlatform.os)}
          replaceShortcut={platformChord("⌥⌘F", "Ctrl+H", $hostPlatform.os)}
          replaceDisabledReason={replaceDisabledReason}
          lineCount={totalLineCount}
          status={matchLabel(displayTruncated ? { ...searchResult, truncated: true } : searchResult, currentMatchIdx)}
          invalid={searchResult.invalid}
          hasMatches={matchCount > 0}
          onstep={(delta) => (delta === 1 ? nextMatch() : prevMatch())}
          ongotoline={handleGoToLine}
          onreplace={handleReplaceOne}
          onreplaceall={handleReplaceAll}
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
        <TextWrap size={13} />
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
          <PenLine size={12} class="text-accent" />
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
          class="gp-btn gap-1 text-meta" data-variant="primary" data-size="sm"
        >
          {#if isSaving}
            <LoaderCircle size={12} class="animate-spin" />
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
    {#if displayTruncated && !isEditing}
      <div class="shrink-0 px-3 py-1.5 text-meta text-warn bg-warn/10">
        Showing the first {MAX_RENDER_LINES.toLocaleString()} lines. Open the file externally to view the rest.
      </div>
    {/if}
    {#if isEditing}
      <!-- Inline Code Editor Mode -->
      <textarea
        bind:this={editorTextareaEl}
        value={editDraft}
        oninput={onEditInput}
        disabled={isSaving}
        spellcheck="false"
        aria-label={filePath ? `Edit ${filePath}` : "File editor"}
        class="flex-1 w-full h-full p-4 bg-background font-mono text-xs text-textPrimary leading-relaxed focus-visible:outline-none focus-visible:[box-shadow:inset_var(--ring-focus)] forced-colors:focus-visible:[outline:2px_solid_Highlight] forced-colors:focus-visible:[outline-offset:-2px] resize-none border-none {wordWrap ? 'whitespace-pre-wrap' : 'whitespace-pre overflow-x-auto'}"
        style="font-size: {0.75 * (zoomPercent / 100)}rem;"
      ></textarea>
    {:else}
      <!-- Read-Only Syntax Highlighted View -->
      <div class="relative flex-1 w-full min-h-0 flex">
        <div class="relative flex-1 min-w-0 min-h-0">
        <div
          class="font-mono text-xs min-w-full h-full"
          style="font-size: {0.75 * (zoomPercent / 100)}rem;"
        >
          <VirtualList
            items={viewportActive ? undefined : rawLines}
            itemCount={totalLineCount}
            rowHeight={rowPx}
            overscan={OVERSCAN}
            contentWidth
            bind:scrollTop
            onWindowChange={handleDocWindowChange}
            class="h-full"
          >
            {#snippet row(line, lineIdx)}
              {@const lineNum = lineIdx + 1}
              {@const isHighlighted = selectedLine !== null &&
                (selectedLineEnd === null
                  ? selectedLine === lineNum
                  : lineNum >= Math.min(selectedLine, selectedLineEnd) && lineNum <= Math.max(selectedLine, selectedLineEnd))}
              {@const lineText = viewportActive ? lineTextAt(lineIdx) : (line ?? "")}
              {@const tokens = tokensForLine(lineText, lineIdx)}
              {@const lineMatches = matchesByLine.get(lineIdx) ?? []}
              {@const spans = lineMatches.length > 0
                ? sliceTokensWithMatches(lineText, tokens, lineMatches, (text) => ({ text, type: "text" as const }))
                : null}
              {@const symEntry = symbolIntel?.byStartLine.get(lineNum) ?? null}
              <div
                class="relative flex items-center w-max min-w-full overflow-hidden {isHighlighted
                  ? 'bg-accent/15'
                  : 'hover:bg-surface/50'}"
                style:height="{rowPx}px"
                style:line-height="{rowPx}px"
              >
                {#if isHighlighted}
                  <span class="absolute inset-y-0 left-0 w-[2px] bg-accent" aria-hidden="true"></span>
                {/if}
                <button
                  type="button"
                  onclick={(e) => handleLineClick(lineNum, e)}
                  class="w-12 shrink-0 self-stretch text-right pr-3 pl-1 select-none text-meta font-mono text-faint hover:text-textPrimary transition-colors cursor-pointer"
                >
                  {lineNum}
                </button>

                <div class="pr-4 whitespace-pre flex items-center">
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
                        class="{tokenClass(token.type)} {token.type === 'variable' || token.type === 'property' || token.type === 'type' || token.type === 'function' ? 'hover:underline decoration-accent/50' : ''}"
                        title={token.type === 'variable' || token.type === 'property' || token.type === 'type' || token.type === 'function' ? `${shortcutTextLabel('⌘', $hostPlatform.os)}-click or F12 / gd for definition` : undefined}
                        onclick={(e) => handleTokenClick(e, lineText, token.text, tokenOffsetInLine(tokens, tokIdx))}
                      >
                        {#if showWhitespace}
                          {token.text.replace(/ /g, '·').replace(/\t/g, '→   ')}
                        {:else}
                          {token.text}
                        {/if}
                      </span>
                    {/each}
                  {/if}
                  {#if symEntry}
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
            {/snippet}
          </VirtualList>
        </div>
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
    {/if}
  </div>

  <!-- Bottom Status Bar -->
  <div class="relative shrink-0 gp-section-edge text-micro font-mono text-textMuted select-none">
    <div bind:this={statusBar} class="gp-header-scroll">
      <div class="flex items-center justify-between gap-3 px-3 py-1 min-w-max w-full">
    <div class="flex items-center gap-3 shrink-0">
      <button
        type="button"
        onclick={() => void findFieldRef?.openLine()}
        disabled={totalLineCount === 0}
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
      <span>{totalLineCount} lines</span>
      <span>•</span>
      <span class="text-accent font-semibold">{language.toUpperCase()}</span>
    </div>
      </div>
    </div>
    <ScrollCue target={statusBar} axis="x" />
  </div>
</div>
