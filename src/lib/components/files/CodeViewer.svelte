<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { tick, untrack } from "svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { currentHeadTip } from "../../stores/headTip";
  import { densityStore } from "../../stores/densityStore";
  import { CODE_ZOOM_MAX, CODE_ZOOM_MIN, rowHeight, scaledRowHeight } from "../../ui/density";
  import { invoke } from "../../ipc/invoke";
  import {
    detectLanguageFromPath,
    detectLanguageHintFromPath,
    tokenizeLineWithCarry,
    createCarryIndex,
    tokenClass,
    type SupportedLanguage,
    type SyntaxToken,
  } from "../../files/syntaxHighlight";
  import {
    highlightDocument,
    MAX_HIGHLIGHT_CHARS,
    usesTreeSitter,
  } from "../../diff/highlight";
  import { copyText } from "../../desktop/clipboard";
  import { describeError } from "../../ui/copy/describeFailure";
  import { askConfirm } from "../../stores/modalStore";
  import { createAsyncGuard } from "../../async/guard";
  import WrapText from "@lucide/svelte/icons/wrap-text";
  import Copy from "@lucide/svelte/icons/copy";
  import Check from "@lucide/svelte/icons/check";
  import Edit3 from "@lucide/svelte/icons/edit-3";
  import Save from "@lucide/svelte/icons/save";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Loader2 from "@lucide/svelte/icons/loader-2";
  import Send from "@lucide/svelte/icons/send";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import MessageSquarePlus from "@lucide/svelte/icons/message-square-plus";
  import ListPlus from "@lucide/svelte/icons/list-plus";
  import ListTree from "@lucide/svelte/icons/list-tree";
  import ArrowUpRight from "@lucide/svelte/icons/arrow-up-right";
  import ArrowDownLeft from "@lucide/svelte/icons/arrow-down-left";
  import X from "@lucide/svelte/icons/x";
  import {
    extractIdentifierAt,
    loadFileSymbolIntelligence,
    pickIdentifierOnLine,
    resolveSymbolDefinition,
    type FileSymbolIntelligence,
  } from "../../codeintel/inlineNavigation";
  import { requestReveal, consumeReveal, goToLineTarget, revealIsFor, revealRequest } from "../../files/revealRequests";
  import EditorSurface, { type EditorSelection } from "../../files/editing/EditorSurface.svelte";
  import { composeEditRequest } from "../../files/editing/agentEdit";
  import { EDITOR_COMMANDS, type EditorCommand } from "../../files/editing/commands";
  import { foldRanges, foldsHiding, rowOfLine, visibleLines } from "../../files/editing/folding";
  import { defaultIndent, detectIndent, indentLabel } from "../../files/editing/indent";
  import { replaceAll, replaceMatch } from "../../files/editing/replace";
  import { portal } from "../../dom/portal";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";
  import { LAYERS } from "../../ui/layers";
  import { displayName } from "../../repos/paths";
  import { toastStore } from "../../stores/toastStore";
  import { isImeComposition } from "../../keyboard/imeGuard";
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
  import type { Guarded } from "../../stores/harnessStore";
  import type { LineEnding, SavedFile } from "../../files/types";
  import type { TextEdit } from "../../files/editing/textEdit";
  import LanguageGuards from "./LanguageGuards.svelte";
  import MarginMenu from "../../files/margin/MarginMenu.svelte";
  import MarginStrip from "../../files/margin/MarginStrip.svelte";
  import OverviewRuler from "../../files/margin/OverviewRuler.svelte";
  import { changeStepForKey } from "../../files/margin/marginKeys";
  import { bodyLength, describeChange, stepChange } from "../../files/margin/marginModel";
  import { marginPref } from "../../files/margin/marginPref";
  import { createMarginState } from "../../files/margin/marginState.svelte";
  import type { MarginView } from "../../files/margin/marginView";
  import { computeWindow } from "../../dom/virtualWindow";

  let {
    filePath,
    content,
    eol = null,
    invalidUtf8Bytes = 0,
    diskBase = null,
    readOnly: readOnlyProp = false,
    draftContent = null,
    dirty = false,
    onSave,
    onDraftChange,
    onRequestDiscard,
    revealTarget = null,
    revealScope = null,
    onSendSelectionToAgent,
    agentSend,
    repoPath,
    revision = null,
    previousRevision,
    previousPath = null,
    onOpenRevision,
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
    /** Which viewer this is to `revealRequests`; null on the Code page. */
    revealScope?: string | null;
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
    /**
     * The checkout `filePath` is in, for the marks beside the code; null when
     * it is in none. Left out, it is the checkout sends use, or the active
     * repository, and none for a read-only file: that can be any folder's.
     */
    repoPath?: string | null;
    /** Set when `content` is the file as of this commit, which makes it read-only. */
    revision?: string | null;
    /** With `revision`: the version its changes are marked against. Null marks every line as added. */
    previousRevision?: string | null;
    /** The file's path in `previousRevision`, when it had another one. */
    previousPath?: string | null;
    /** Shows the file as of a commit. Without it the blame card does not offer that. */
    onOpenRevision?: (commitId: string, path: string, focusList?: boolean) => void;
  } = $props();

  let readOnly = $derived(readOnlyProp || revision !== null);

  let ROW_HEIGHT = $derived(rowHeight("code", $densityStore));
  let actionBar: HTMLDivElement | undefined = $state();
  let statusBar: HTMLDivElement | undefined = $state();
  const OVERSCAN = 20;
  const MAX_RENDER_LINES = 80_000;
  const NO_PROBLEMS: ReadonlyMap<number, string> = new Map();

  let isEditing = $state(false);
  let editDraft = $state("");
  let isSaving = $state(false);
  let saveSuccess = $state(false);
  let copied = $state(false);
  let previousFilePath = "";
  let restoredBefore: string | null = null;
  let sourceBefore = "";
  /** The disk version a draft without an owner was made from; see `saveChanges`. */
  let draftBase: string | null = null;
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
    // The index describes the current file, so its lines are wrong for an old version.
    if (!repo || !path || isEditing || revision !== null) {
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
    const symbolName =
      lineText.length > MAX_HIGHLIGHT_CHARS
        ? identifierUnderPointer(event, lineText)
        : (extractIdentifierAt(lineText, tokenStartOffset + 1)?.name ?? pickIdentifierOnLine(clickedText, 1));
    if (!symbolName) return;
    event.preventDefault();
    event.stopPropagation();
    void jumpToSymbolDefinition(symbolName);
  }

  /**
   * The identifier drawn under the pointer, or null when it is on anything else.
   *
   * A line past the highlight limit is one token, so the token says nothing
   * about which name was clicked. Guessing would open the wrong definition.
   */
  function identifierUnderPointer(event: MouseEvent, lineText: string): string | null {
    // Older WebKit has only the second of these.
    const position = document.caretPositionFromPoint?.(event.clientX, event.clientY);
    const range = position ? null : document.caretRangeFromPoint?.(event.clientX, event.clientY);
    const node = position?.offsetNode ?? range?.startContainer;
    let offset = position?.offset ?? range?.startOffset ?? 0;
    if (!(node instanceof Text) || !(event.currentTarget as Node).contains(node)) return null;
    if (offset > 0) {
      // A caret sits in the nearest gap, which is past the character when its right half is clicked.
      const before = document.createRange();
      before.setStart(node, offset - 1);
      before.setEnd(node, offset);
      if (before.getBoundingClientRect().right > event.clientX) offset -= 1;
    }
    if (showWhitespace) {
      // Each tab is drawn as four characters.
      let shown = 0;
      let index = 0;
      while (index < lineText.length && (shown += lineText[index] === "\t" ? 4 : 1) <= offset) index += 1;
      offset = index;
    }
    const found = extractIdentifierAt(lineText, offset, true);
    // The lookup also accepts the name that ends just before the offset.
    return found && offset < found.endCol ? found.name : null;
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
  let editorSurface: ReturnType<typeof EditorSurface> | undefined = $state();
  let editorNotice = $state<string | null>(null);
  let tabMovesFocus = $state(false);
  /** Characters selected in the editor. */
  let selectedChars = $state(0);

  let scrollTop = $state(0);

  let language = $derived<SupportedLanguage>(detectLanguageFromPath(filePath));
  /** What the Rust highlighter is asked for: `language`, or the backend's own name where it has a closer one. */
  let highlightLanguage = $derived(detectLanguageHintFromPath(filePath));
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
    // `all` is for the editor, which numbers and indents by the whole draft.
    return { lines: truncated ? lines.slice(0, MAX_RENDER_LINES) : lines, truncated, all: lines };
  });
  let rawLines = $derived(splitFile.lines);
  let linesTruncated = $derived(splitFile.truncated);

  // Folding, in the read view only: the textarea shows every line it holds.
  // A fold is kept with the text of its line, so a file that changed under it
  // cannot leave some other lines hidden.
  let folded = $state.raw<ReadonlyMap<number, string>>(new Map());
  let foldable = $derived(isEditing ? new Map() : foldRanges(rawLines));
  let activeFolds = $derived(
    new Set([...folded].filter(([line, text]) => rawLines[line] === text && foldable.has(line)).map(([line]) => line)),
  );
  /** The lines shown, or null with nothing folded, when a row is its line. */
  let visibleRows = $derived(activeFolds.size > 0 ? visibleLines(rawLines.length, foldable, activeFolds) : null);

  function setFold(lineIdx: number, fold: boolean) {
    const next = new Map(folded);
    if (fold && foldable.has(lineIdx)) next.set(lineIdx, rawLines[lineIdx]);
    else next.delete(lineIdx);
    folded = next;
  }

  /** Opens whatever hides a line, so a find hit or a reveal lands on something shown. */
  function unfoldTo(lineIdx: number) {
    const hiding = foldsHiding(lineIdx, foldable, activeFolds);
    if (hiding.length === 0) return;
    const next = new Map(folded);
    for (const line of hiding) next.delete(line);
    folded = next;
  }

  /** Folds the selected line, or the innermost block around it; unfolds the same. */
  function foldAtSelection(fold: boolean) {
    const from = (selectedLine ?? 1) - 1;
    if (!fold) return setFold(from, false);
    let start = -1;
    for (const range of foldable.values()) {
      if (range.start <= from && range.end >= from && range.start > start && !activeFolds.has(range.start)) start = range.start;
    }
    if (start < 0) return;
    setFold(start, true);
    selectedLine = start + 1;
    selectedLineEnd = null;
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
    const lang = highlightLanguage;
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
    // A span per token of a minified line freezes the view, so it is drawn plain.
    if (line.length > MAX_HIGHLIGHT_CHARS) return [{ text: line, type: "text" }];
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
  let lastSearchAsked = "";
  $effect(() => {
    const asked = `${filePath}\u0000${debouncedQuery}\u0000${isCaseSensitive}\u0000${isRegex}`;
    const signature = `${asked}\u0000${searchMatches.length}`;
    if (signature === lastSearchSignature) return;
    const sameSearch = asked === lastSearchAsked;
    lastSearchSignature = signature;
    lastSearchAsked = asked;
    if (sameSearch && untrack(() => isEditing) && searchMatches.length > 0) {
      // The draft changed, not the question: moving to a hit would take the
      // caret away from whoever is typing.
      untrack(() => {
        currentMatchIdx = Math.min(currentMatchIdx, searchMatches.length - 1);
      });
      return;
    }
    if (searchMatches.length === 0) {
      untrack(() => {
        currentMatchIdx = 0;
      });
      return;
    }
    const anchor = firstMatchFrom(
      searchMatches,
      untrack(() => {
        const row = Math.max(0, Math.floor(scrollTop / Math.max(1, rowPx)));
        return visibleRows ? (visibleRows[Math.min(row, visibleRows.length - 1)] ?? 0) : row;
      }),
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
      ? visibleRows
        ? buildMatchTicks(
            searchMatches.map((match) => ({ ...match, lineIndex: rowOfLine(visibleRows, match.lineIndex) })),
            visibleRows.length,
            currentMatchIdx,
          )
        : buildMatchTicks(searchMatches, rawLines.length, currentMatchIdx)
      : [],
  );

  // --- Beside the code: change marks or blame on the left, an overview on the right ---
  const contentRevisions = repoStore.contentRevisions;
  const statusesStore = repoStore.statuses;
  let marginRepo = $derived(
    repoPath !== undefined ? repoPath : readOnlyProp && revision === null ? null : (agentSend?.checkout ?? $currentRepoPath),
  );
  /** Status and branches in the store are the active repository's; another checkout goes by its content revision. */
  let marginStatus = $derived(
    marginRepo !== null && marginRepo === $currentRepoPath
      ? ($statusesStore.find((status) => status.path === filePath) ?? null)
      : null,
  );
  let committedVersion = $derived.by(() => {
    // An old version never changes.
    if (marginRepo === null || revision !== null) return "";
    const tip = marginRepo === $currentRepoPath ? $currentHeadTip : "";
    return tip || ($contentRevisions[marginRepo] ?? "");
  });
  let blameSide = $derived($marginPref.side === "blame-strip" || $marginPref.side === "blame-names");
  const margin = createMarginState(() => ({
    subject: { repo: marginRepo, path: filePath, revision, previousRevision, previousPath, status: marginStatus },
    version: committedVersion,
    lines: splitFile.all,
    wantChanges: $marginPref.side === "changes" || $marginPref.overview,
    wantBlame: blameSide,
  }));
  let marks = $derived(margin.changes.marks ?? []);
  let sideTrack = $derived(blameSide ? margin.blame : margin.changes);
  let showMargin = $derived($marginPref.side !== "off" && (sideTrack.marks !== null || sideTrack.pending));
  /** When the blame was read: ages are measured from then, so they don't shift under the reader. */
  let blameNow = $derived.by(() => {
    void margin.blame.source;
    return Date.now();
  });
  let editorAligned = $state(true);
  let marginNotes = $derived.by(() => {
    const notes = new Set<string>();
    if ($marginPref.side !== "off" && sideTrack.note) notes.add(sideTrack.note);
    if ($marginPref.overview && margin.changes.note) notes.add(margin.changes.note);
    if (isEditing && !editorAligned) notes.add("Nothing is shown beside a file this long while its lines wrap.");
    if (linesTruncated && !isEditing) notes.add(`Only the first ${MAX_RENDER_LINES.toLocaleString()} lines are shown.`);
    return [...notes];
  });

  let readHeight = $state(0);
  let readView = $derived.by<MarginView>(() => {
    const rows = visibleRows?.length ?? rawLines.length;
    const { start, end } = computeWindow(scrollTop, readHeight, rows, rowPx, 4);
    const px = Math.max(1, rowPx);
    const scrollTo = (top: number) => (scrollTop = Math.max(0, Math.min(top, rows * px - readHeight)));
    return {
      rows,
      first: start,
      last: end,
      scrollTop,
      height: readHeight,
      rowTop: (row) => row * px,
      topRow: scrollTop / px,
      rowsInView: readHeight / px,
      scrollToRow: (row) => scrollTo(row * px),
      scrollBy: (pixels) => scrollTo(scrollTop + pixels),
    };
  });

  let changeAnnouncement = $state("");
  /** `from` is a change to step from, by its place in `marks`; the menu and the keys go by the caret. */
  function goToChange(delta: 1 | -1, from?: number) {
    const total = Math.max(1, Math.min(bodyLength(splitFile.all), rawLines.length));
    const at =
      from !== undefined && from < marks.length
        ? (from + delta + marks.length) % marks.length
        : stepChange(marks, (selectedLine ?? 1) - 1, delta, total);
    if (at < 0) {
      const { note } = margin.changes;
      const followed = $marginPref.side === "changes" || $marginPref.overview;
      toastStore.info(
        note ?? (followed ? "This file has no changes to step through." : "Turn on Changes or the overview in the Margin menu to step through changes."),
      );
      return;
    }
    handleGoToLine(Math.min(marks[at].start, total - 1) + 1, 1);
    changeAnnouncement = `${describeChange(marks[at])}. Change ${at + 1} of ${marks.length}.`;
  }

  // --- Language guards, while editing ---
  let guardMarks = $state.raw<ReadonlyMap<number, string>>(new Map());
  function applyGuardFix(edit: TextEdit) {
    if (!isSaving) editorSurface?.apply(edit);
  }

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
    editorTextareaEl.scrollTop = Math.max(0, (editorSurface?.lineTop(lineNum - 1) ?? (lineNum - 1) * Math.max(1, rowPx)) - 80);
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
    unfoldTo(lineIdx);
    scrollTop = Math.max(0, rowOfLine(visibleRows, lineIdx) * rowPx - 80);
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

  function focusCode() {
    if (isEditing && editorTextareaEl) {
      editorTextareaEl.focus({ preventScroll: true });
    } else if (codeViewerRoot) {
      codeViewerRoot.focus({ preventScroll: true });
    }
  }

  function startEdit() {
    if (readOnly || editBlockedReason) return;
    editDraft = draftContent ?? editBaseline;
    draftBase = diskBase;
    isEditing = true;
    const line = selectedLine ?? 1;
    // Only the caret goes to the line picked while reading. Selecting it would
    // let the first key typed replace it.
    void tick().then(() => editorSurface?.focusAt(line, 1));
  }

  // --- Replace, in the find bar while editing ---
  let replaceText = $state("");
  let replaceInputEl: HTMLInputElement | undefined = $state();
  let searchOptions = $derived({ caseSensitive: isCaseSensitive, regex: isRegex });

  /** Acts on what is in the box now, not on the query the debounce last let through. */
  function settleQuery() {
    applySearchQuery.cancel();
    debouncedQuery = searchQuery;
  }

  function replaceCurrent() {
    settleQuery();
    const match = searchMatches[currentMatchIdx];
    if (!match || !editorSurface) return;
    const edit = replaceMatch(editDraft, rawLines, match, debouncedQuery, replaceText, searchOptions);
    if (!edit || !editorSurface.apply(edit)) return;
    // On to the next hit after what was just put in, so a replacement that
    // contains the query is not replaced again.
    const before = editDraft.slice(0, edit.selectionEnd);
    const line = before.split("\n").length - 1;
    const column = before.length - (before.lastIndexOf("\n") + 1);
    const next = searchMatches.findIndex((hit) => hit.lineIndex > line || (hit.lineIndex === line && hit.colStart >= column));
    currentMatchIdx = Math.max(0, next);
    if (searchMatches.length > 0) scrollToMatch(currentMatchIdx);
    replaceInputEl?.focus({ preventScroll: true });
  }

  function replaceEvery() {
    settleQuery();
    if (!editorSurface) return;
    const state = {
      text: editDraft,
      selectionStart: editorTextareaEl?.selectionStart ?? 0,
      selectionEnd: editorTextareaEl?.selectionEnd ?? 0,
    };
    const { edit, count, truncated } = replaceAll(state, debouncedQuery, replaceText, searchOptions);
    if (edit && !editorSurface.apply(edit)) return;
    const done = `Replaced ${count.toLocaleString()} match${count === 1 ? "" : "es"}.`;
    if (truncated) toastStore.warning(`${done} The search stopped at its limit, so there may be more: replace again.`);
    else toastStore.info(done);
    replaceInputEl?.focus({ preventScroll: true });
  }

  function handleReplaceKey(event: KeyboardEvent) {
    if (isImeComposition(event)) return;
    if (event.key === "Enter") {
      event.preventDefault();
      event.stopPropagation();
      if (event.metaKey || event.ctrlKey) replaceEvery();
      else replaceCurrent();
    }
  }

  async function openReplace() {
    await findFieldRef?.openFind(extractSelectionSeed(editorTextareaEl, codeViewerRoot));
    await tick();
    if (searchQuery) replaceInputEl?.focus();
  }

  // --- Editing commands ---
  let commandsOpen = $state(false);
  let commandsAnchor: HTMLElement | undefined = $state();
  const commandsDismissal = $derived<PopoverOptions>({
    anchor: { kind: "element", element: commandsAnchor, gap: 4, place: "below", align: "end" },
    estimate: { width: 260, height: 400 },
    inset: 8,
    dismiss: { inside: "[data-editor-commands], [data-editor-commands-trigger]", pointer: "pointerdown", escape: "capture" },
    menuKeyboard: { restoreFocusTo: () => commandsAnchor },
    onDismiss: () => (commandsOpen = false),
  });

  function runEditorCommand(command: EditorCommand) {
    commandsOpen = false;
    editorTextareaEl?.focus({ preventScroll: true });
    editorSurface?.run(command);
  }

  /** The editor's caret is the selection the send controls and the status bar go by. */
  function followEditorSelection(selection: EditorSelection) {
    selectedLine = selection.startLine;
    selectedLineEnd = selection.endLine === selection.startLine ? null : selection.endLine;
    selectedColumn = selection.column;
    selectedChars = selection.length;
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
        const repo = $repoStore.currentPath;
        if (!repo) throw new Error("No active repository");
        // Standalone use has no draft owner to remember the base, so the file
        // is saved against the version this text was made from, which is not
        // the one on hand once the file has changed under the draft.
        const saved = await invoke<Guarded<SavedFile>>("cmd_write_file_content", {
          repoPath: repo,
          filePath: path,
          content: contentToSave,
          expectedBase: draftBase,
        });
        if (filePath === path && editorGeneration === generation) draftBase = saved.output.disk_base;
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
    menuKeyboard: { restoreFocusTo: () => pickerAnchor },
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

  /** Sends the selected lines with a request left open for the person to finish; nothing is submitted. */
  function askAgentToEdit() {
    if (!onSendSelectionToAgent || !filePath) return;
    if (!selectionRange) {
      toastStore.error("Select lines first: click a line number, shift-click to extend.");
      return;
    }
    const request = composeEditRequest({
      path: filePath,
      checkoutName: displayName(sendCheckout || filePath),
      startLine: selectionRange.lo,
      lines: rawLines.slice(selectionRange.lo - 1, selectionRange.hi),
      unsaved: draftContent !== null ? draftContent !== editBaseline : isEditing && editDraft !== editBaseline,
    });
    if (!request.text) {
      toastStore.error("That selection is past the end of the file.");
      return;
    }
    if (request.omittedLines > 0) {
      toastStore.warning(`The selection is too long to send whole: ${request.omittedLines} lines were left out, and the text says so.`);
    }
    onSendSelectionToAgent(request.text, sendCheckout || undefined);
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

  /**
   * An action sent to the whole page is for one viewer: not one in an editor
   * group that isn't active, nor the editor waiting under an old version.
   */
  function takesPageActions(viewer: HTMLElement): boolean {
    const group = viewer.closest<HTMLElement>("[data-editor-group]");
    return group?.dataset.activeGroup !== "false" && !viewer.closest("[inert]");
  }

  $effect(() => {
    if (typeof window === "undefined") return;
    const onKeymapAction = (rawEvent: Event) => {
      if (rawEvent.defaultPrevented || isEditing) return;
      if (!codeViewerRoot || codeViewerRoot.getClientRects().length === 0 || !takesPageActions(codeViewerRoot)) return;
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
    // VS Code's Replace. Control+H deletes backwards on a Mac, so it is not taken there.
    const replaceChord = macos
      ? e.metaKey && e.altKey && !e.shiftKey && e.code === "KeyF"
      : e.ctrlKey && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "h";
    if (isEditing && replaceChord) {
      e.preventDefault();
      e.stopPropagation();
      void openReplace();
      return;
    }
    const changeStep = changeStepForKey(e);
    if (changeStep !== null) {
      e.preventDefault();
      e.stopPropagation();
      goToChange(changeStep);
      return;
    }
    const foldChord = macos ? e.metaKey && e.altKey && !e.shiftKey : e.ctrlKey && e.shiftKey && !e.altKey;
    if (!isEditing && !inTextInput && foldChord && (e.code === "BracketLeft" || e.code === "BracketRight")) {
      e.preventDefault();
      e.stopPropagation();
      foldAtSelection(e.code === "BracketLeft");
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
      sourceBefore = source;
      untrack(() => {
        draftBase = diskBase;
        editorGeneration += 1;
        editDraft = restored ?? source;
        isEditing = restored !== null;
        isSaving = false;
        saveSuccess = false;
        folded = new Map();
        selectedChars = 0;
        selectedLine = null;
        selectedLineEnd = null;
        selectedColumn = 1;
      });
      return;
    }
    const droppedDraft = restoredBefore !== null && restored === null;
    restoredBefore = restored;
    const sourceWas = sourceBefore;
    sourceBefore = source;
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
    } else {
      // Open for editing with nothing typed, and the file changed on disk. The
      // editor follows it: old text kept here would be saved as a change to the
      // new version and undo it. Text typed without a draft owner is kept, with
      // the version it was made from.
      void diskBase;
      untrack(() => {
        if (editDraft !== sourceWas && editDraft !== source) return;
        editDraft = source;
        draftBase = diskBase;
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
    if (!path || lineCount === 0 || !revealIsFor(pending, path, revealScope)) return;
    const target = consumeReveal(path, undefined, revealScope);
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

  let marginRetry = $derived.by(() => {
    const failed = [margin.changes, margin.blame].filter((track) => track.failed);
    return failed.length > 0 ? () => failed.forEach((track) => track.retry()) : undefined;
  });

  let indentInfo = $derived(indentLabel(detectIndent(rawLines, defaultIndent(language))));
</script>

{#snippet marginStrip(view: MarginView)}
  {#if showMargin && $marginPref.side !== "off"}
    <MarginStrip
      {view}
      side={$marginPref.side}
      {marks}
      runs={margin.blame.marks ?? []}
      visible={visibleRows}
      base={margin.changes.source ?? []}
      repo={marginRepo}
      now={blameNow}
      {zoomPercent}
      onStep={goToChange}
      onFocusBack={focusCode}
      {onOpenRevision}
    />
  {/if}
{/snippet}
{#snippet overviewRuler(view: MarginView)}
  {#if $marginPref.overview}
    <OverviewRuler {view} {marks} visible={visibleRows} problems={isEditing ? guardMarks : NO_PROBLEMS} />
  {/if}
{/snippet}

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
    class="flex items-center relative shrink-0 gp-section-edge select-none"
    data-tip-place="above"
  >
    <div class="relative min-w-0 flex-1">
    <div bind:this={actionBar} class="gp-header-scroll">
      <div class="flex items-center justify-between gap-2 px-3 py-1.5 min-w-max w-full">
    <div class="flex items-center gap-2 shrink-0">
      <span class="text-meta font-mono text-textMuted">{rawLines.length}{linesTruncated ? "+" : ""} lines</span>
      <span class="text-faint">•</span>
      <span class="text-meta font-mono text-textMuted">{(byteSize / 1024).toFixed(1)} KB</span>
      <span class="text-faint">•</span>
      <span class="text-micro font-mono uppercase px-1.5 py-0.5 rounded bg-accent/15 text-accent font-semibold">{highlightLanguage}</span>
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
          onclose={focusCode}
        />
        {#if isEditing && isSearchOpen && searchMode === "find"}
          <input
            bind:this={replaceInputEl}
            bind:value={replaceText}
            onkeydown={handleReplaceKey}
            type="text"
            class="gp-field w-40 shrink-0"
            data-size="sm"
            placeholder="Replace with…"
            aria-label="Replace with"
            title={isRegex ? "$1 or $<name> inserts a group, $& the match, \\n a line break" : undefined}
            data-testid="code-replace"
          />
          <button
            type="button"
            class="gp-btn shrink-0 text-meta"
            data-size="sm"
            disabled={matchCount === 0 || isSaving}
            onclick={replaceCurrent}
            title="Replace this match (Enter)"
          >Replace</button>
          <button
            type="button"
            class="gp-btn shrink-0 text-meta"
            data-size="sm"
            disabled={matchCount === 0 || isSaving}
            onclick={replaceEvery}
            title="Replace every match ({shortcutTextLabel('⌘Enter', $hostPlatform.os)})"
          >Replace all</button>
        {/if}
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
        <button
          type="button"
          onclick={askAgentToEdit}
          data-testid="code-ask-agent-edit"
          class="gp-btn py-0.5! px-2! flex items-center gap-1 text-meta"
          title="Put these lines and an unfinished edit request in the agent's prompt, for you to complete and send"
        >
          <MessageSquarePlus size={11} />
          <span>Ask to edit</span>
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
            tabindex="-1"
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
        aria-label="Word wrap (edit mode)"
      >
        <WrapText size={13} />
      </button>

      <button
        type="button"
        onclick={() => (showWhitespace = !showWhitespace)}
        class="gp-icon-btn {showWhitespace ? 'text-accent bg-accent/15' : 'text-textMuted hover:text-textPrimary'}"
        title="Show whitespace"
        aria-label="Show whitespace"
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
          aria-label="Zoom out"
        >−</button>
        <span class="text-micro font-mono text-textMuted min-w-8 text-center">{zoomPercent}%</span>
        <button
          type="button"
          onclick={() => (zoomPercent = Math.min(CODE_ZOOM_MAX, zoomPercent + 10))}
          class="text-textMuted hover:text-textPrimary text-micro px-1"
          title="Zoom in"
          aria-label="Zoom in"
        >+</button>
      </div>

      {#if isEditing && !readOnly}
        <button
          type="button"
          bind:this={commandsAnchor}
          onclick={() => (commandsOpen = !commandsOpen)}
          data-editor-commands-trigger
          data-testid="code-editor-commands"
          aria-haspopup="menu"
          aria-expanded={commandsOpen}
          class="gp-btn px-2.5! flex items-center gap-1 text-meta" data-size="sm"
        >
          <span>Commands</span>
          <ChevronDown size={12} />
        </button>
        {#if commandsOpen}
          <div
            use:portal={"body"}
            use:popover={commandsDismissal} out:popoverExit
            data-editor-commands
            class="fixed gp-menu gp-pop p-1 min-w-56 max-h-[calc(100vh-16px)] overflow-y-auto flex flex-col font-sans"
            style="z-index: {LAYERS.MENU}"
            role="menu"
            aria-label="Edit commands"
            tabindex="-1"
          >
            {#each EDITOR_COMMANDS as command (command.id)}
              <button
                type="button"
                role={command.id === "tab-moves-focus" ? "menuitemcheckbox" : "menuitem"}
                aria-checked={command.id === "tab-moves-focus" ? tabMovesFocus : undefined}
                class="gp-menu-item text-meta"
                onclick={() => runEditorCommand(command.id)}
              >
                <span class="flex-1">{command.label}</span>
                {#if command.id === "tab-moves-focus" && tabMovesFocus}<Check size={11} class="shrink-0" />{/if}
                {#if command.keys}<span class="gp-keycap text-micro!">{shortcutTextLabel(command.keys, $hostPlatform.os)}</span>{/if}
              </button>
            {/each}
          </div>
        {/if}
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
    <!-- Outside the part that scrolls: a way to save must not be a scroll away. -->
    {#if !readOnly}
      <div class="flex shrink-0 items-center gap-1.5 pl-1.5 pr-3" data-testid="code-edit-actions">
        {#if !isEditing}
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
        {:else}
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
      </div>
    {/if}
  </div>

  <!-- Main Code Surface -->
  <div class="flex-1 min-h-0 relative overflow-hidden bg-background flex flex-col">
    {#if linesTruncated && !isEditing}
      <div class="shrink-0 px-3 py-1.5 text-meta text-warn bg-warn/10">
        Showing the first {MAX_RENDER_LINES.toLocaleString()} lines. Open the file externally to view the rest.
      </div>
    {/if}
    {#if isEditing}
      <!-- Inline Code Editor Mode -->
      <EditorSurface
        bind:this={editorSurface}
        bind:textarea={editorTextareaEl}
        bind:tabMovesFocus
        bind:notice={editorNotice}
        value={editDraft}
        lines={splitFile.all}
        {filePath}
        {language}
        {rowPx}
        {zoomPercent}
        {wordWrap}
        {showWhitespace}
        disabled={isSaving}
        highlight={!linesTruncated}
        {matchesByLine}
        workspaceName={displayName(sendCheckout || filePath)}
        lineMarks={guardMarks}
        before={marginStrip}
        after={overviewRuler}
        bind:aligned={editorAligned}
        oninput={onEditInput}
        onselection={followEditorSelection}
      />
      <LanguageGuards
        path={filePath}
        text={editDraft}
        disabled={isSaving}
        onApply={applyGuardFix}
        onReveal={(start, end) => editorSurface?.select(start, end)}
        onLines={(lines) => (guardMarks = lines)}
      />
    {:else}
      <!-- Read-Only Syntax Highlighted View -->
      <div class="relative flex-1 w-full min-h-0 flex">
        {@render marginStrip(readView)}
        <div class="relative flex-1 min-w-0 min-h-0" bind:clientHeight={readHeight}>
        <div
          class="font-mono text-xs min-w-full h-full"
          style="font-size: {0.75 * (zoomPercent / 100)}rem; tab-size: 4;"
        >
          <VirtualList
            itemCount={visibleRows?.length ?? rawLines.length}
            rowHeight={rowPx}
            overscan={OVERSCAN}
            contentWidth
            bind:scrollTop
            class="h-full"
          >
            {#snippet row(_, rowIdx)}
              {@const lineIdx = visibleRows?.[rowIdx] ?? rowIdx}
              {@const lineNum = lineIdx + 1}
              {@const line = rawLines[lineIdx]}
              {@const foldRange = foldable.get(lineIdx)}
              {@const isFolded = activeFolds.has(lineIdx)}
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
                {#if foldRange}
                  <button
                    type="button"
                    class="flex w-4 shrink-0 self-stretch items-center justify-center text-faint transition-colors hover:text-textPrimary"
                    aria-expanded={!isFolded}
                    aria-label="{isFolded ? 'Unfold' : 'Fold'} lines {lineNum + 1} to {foldRange.end + 1}"
                    data-testid="code-fold"
                    onclick={() => setFold(lineIdx, !isFolded)}
                  >
                    {#if isFolded}<ChevronRight size={11} />{:else}<ChevronDown size={11} />{/if}
                  </button>
                {:else}
                  <span class="w-4 shrink-0" aria-hidden="true"></span>
                {/if}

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
                  {#if isFolded && foldRange}
                    <span class="ml-2 select-none rounded-sm bg-surfaceHover px-1.5 font-sans text-micro text-textMuted"
                    >{foldRange.end - lineIdx} line{foldRange.end - lineIdx === 1 ? "" : "s"} folded</span>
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
        {@render overviewRuler(readView)}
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
                  {revision !== null ? "Symbols are listed for the current version of a file only." : symbolIntel?.reason ?? "No DevMap symbols indexed for this file yet."}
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
        disabled={rawLines.length === 0}
        class="hover:text-textPrimary transition-colors cursor-pointer disabled:cursor-default disabled:hover:text-textMuted"
        title="Go to line ({shortcutTextLabel('⌘G', $hostPlatform.os)})"
        data-status-goto-line
      ><span>Ln {selectedLine ?? 1}, Col {selectedColumn}</span></button>
      <span>•</span>
      {#if isEditing && selectedChars > 0}
        <span>({selectedChars.toLocaleString()} selected)</span>
        <span>•</span>
      {/if}
      <span>{indentInfo}</span>
      <span>•</span>
      <span>UTF-8</span>
      {#if isEditing}
        <span>•</span>
        <button
          type="button"
          class="hover:text-textPrimary transition-colors cursor-pointer"
          aria-pressed={tabMovesFocus}
          title="Tab indents while editing. To leave the editor, press Escape and then Tab, or switch this ({shortcutTextLabel('⌃M', $hostPlatform.os)})."
          onclick={() => (tabMovesFocus = !tabMovesFocus)}
          data-testid="code-tab-mode"
        >{tabMovesFocus ? "Tab moves focus" : "Tab indents"}</button>
        {#if editorNotice}
          <span>•</span>
          <span class="text-warn" role="status" data-testid="code-editor-notice">{editorNotice}</span>
        {/if}
      {/if}
      {#if saveSuccess}
        <span class="text-ok font-semibold flex items-center gap-1">✓ Saved</span>
      {/if}
    </div>
    <div class="flex items-center gap-3 shrink-0">
      <span class="sr-only" role="status">{changeAnnouncement}</span>
      <MarginMenu
        notes={marginNotes}
        changeCount={margin.changes.marks?.length ?? null}
        onStep={goToChange}
        onRetry={marginRetry}
      />
      <span>•</span>
      <span>{rawLines.length} lines</span>
      <span>•</span>
      <span class="text-accent font-semibold">{highlightLanguage.toUpperCase()}</span>
    </div>
      </div>
    </div>
    <ScrollCue target={statusBar} axis="x" />
  </div>
</div>
