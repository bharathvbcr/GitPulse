<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The editing half of `CodeViewer`: a native textarea whose own text is
   * transparent, over a coloured copy of the lines in view.
   *
   * The textarea stays the one owner of the text, caret, selection, IME and
   * undo. Everything here either draws from it or asks it to make an edit
   * (`textEdit.ts`), so losing the backdrop loses colour and nothing else: past
   * the bounds below the textarea simply shows its own text again.
   */
  import { tick, untrack, type Snippet } from "svelte";
  import { hostPlatform } from "../../stores/platformStore";
  import { toastStore } from "../../stores/toastStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { isImeComposition } from "../../keyboard/imeGuard";
  import { computeWindow } from "../../dom/virtualWindow";
  import { observeResize } from "../../dom/observeResize";
  import { sliceTokensWithMatches, type LineMatchRange } from "../../text/lineSearch";
  import { MAX_HIGHLIGHT_CHARS } from "../../diff/highlight";
  import { extensionsRevision, languageForPath, snippetsForLanguage } from "../../vscode/extensionStore";
  import { tokenClass, tokenizeLineWithCarry, type SupportedLanguage, type SyntaxToken } from "../syntaxHighlight";
  import type { MarginView } from "../margin/marginView";
  import EditorSuggest from "../../components/files/EditorSuggest.svelte";
  import { backspacePair, BRACKET_SEARCH_LINES, matchBracket, typeCharacter } from "./brackets";
  import { commandForKey, type EditorCommand } from "./commands";
  import { createIncrementalCarry } from "./incrementalCarry";
  import { defaultIndent, detectIndent, enterEdit, indentLines, outdentLines, tabEdit } from "./indent";
  import { editorLanguage } from "./languageSettings";
  import {
    deleteLines,
    duplicateLines,
    joinLines,
    moveLines,
    selectLines,
    toggleBlockComment,
    toggleLineComment,
    trimTrailingWhitespace,
  } from "./lineCommands";
  import {
    activeRange,
    applyMirrors,
    expandSnippet,
    MAX_SNIPPET_CHARS,
    mirrorChanges,
    moveSession,
    sessionHolds,
    startSession,
    stepSession,
    type SnippetSession,
  } from "./snippets";
  import { MIN_AUTO_PREFIX, suggestions, wordBefore, type Suggestion } from "./suggest";
  import {
    applyToTextarea,
    changeFromInput,
    composeChanges,
    lineOffsets,
    positionAt,
    selectionEdit,
    trimEdit,
    type EditorState,
    type TextEdit,
  } from "./textEdit";

  /** What the caret or selection covers, one-based. */
  export interface EditorSelection {
    startLine: number;
    endLine: number;
    column: number;
    /** Characters selected. */
    length: number;
  }

  let {
    value,
    lines,
    filePath,
    language,
    rowPx,
    zoomPercent,
    wordWrap = false,
    showWhitespace = false,
    disabled = false,
    highlight = true,
    matchesByLine,
    workspaceName = "",
    lineMarks,
    before,
    after,
    aligned = $bindable(true),
    textarea = $bindable(),
    tabMovesFocus = $bindable(false),
    notice = $bindable(null),
    oninput,
    onselection,
  }: {
    value: string;
    /** `value` split on line breaks, whole. */
    lines: readonly string[];
    filePath: string;
    language: SupportedLanguage;
    rowPx: number;
    zoomPercent: number;
    wordWrap?: boolean;
    showWhitespace?: boolean;
    disabled?: boolean;
    /** False shows plain text: the file is past what the viewer draws. */
    highlight?: boolean;
    matchesByLine: ReadonlyMap<number, LineMatchRange[]>;
    workspaceName?: string;
    /** The worst language finding on each one-based line, marked beside its number. */
    lineMarks?: ReadonlyMap<number, string>;
    /** Drawn left of the line numbers and right of the text, against the rows this surface lays out. */
    before?: Snippet<[MarginView]>;
    after?: Snippet<[MarginView]>;
    /** False while the height of a line isn't known, so nothing can be drawn beside it. */
    aligned?: boolean;
    textarea?: HTMLTextAreaElement;
    tabMovesFocus?: boolean;
    /** Why something the editor normally draws is missing, or null. */
    notice?: string | null;
    oninput: (value: string) => void;
    /** The person moved the caret or selection themselves. */
    onselection: (selection: EditorSelection) => void;
  } = $props();

  /** Past this the text is shown uncoloured; retokenizing it as it is typed costs frames. */
  const MAX_COLOURED_CHARS = 1024 * 1024;
  /** Wrapped lines have no fixed height, so every one is laid out; past this they are not. */
  const MAX_WRAPPED_LINES = 2_000;
  const OVERSCAN = 12;
  const PAD_Y = 8;
  const PAD_X = 8;
  const TAB_SIZE = 4;

  const uid = $props.id();
  const listId = `${uid}-suggest`;
  const hintId = `${uid}-hint`;

  let backdrop: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);
  let scrollLeft = $state(0);
  let viewWidth = $state(0);
  let viewHeight = $state(0);
  let selectionStart = $state(0);
  let selectionEnd = $state(0);
  let focused = $state(false);

  let coloured = $derived(highlight && value.length <= MAX_COLOURED_CHARS);
  let laidOut = $derived(!wordWrap || lines.length <= MAX_WRAPPED_LINES);
  let drawn = $derived(coloured && laidOut);
  /** Wrapped lines are measured on the drawn copy; without it their heights are not known. */
  let measured = $derived(!wordWrap || drawn);
  $effect(() => {
    aligned = measured;
  });

  let settings = $derived.by(() => {
    void $extensionsRevision;
    return editorLanguage(filePath, language, languageForPath(filePath));
  });
  let indentStyle = $derived(detectIndent(lines, defaultIndent(settings.id)));

  let starts = $derived(lineOffsets(lines));
  let caret = $derived(positionAt(starts, selectionStart));
  let collapsed = $derived(selectionStart === selectionEnd);

  let win = $derived(
    wordWrap
      ? { start: 0, end: laidOut ? lines.length : 0 }
      : computeWindow(scrollTop - PAD_Y, viewHeight, lines.length, rowPx, OVERSCAN),
  );

  const carry = createIncrementalCarry();
  let carryAt = $derived(carry.update(coloured ? lines : [], language));

  function tokensFor(index: number): SyntaxToken[] {
    const line = lines[index] ?? "";
    if (line === "") return [];
    if (line.length > MAX_HIGHLIGHT_CHARS) return [{ text: line, type: "text" }];
    return tokenizeLineWithCarry(line, language, carryAt(index)).tokens;
  }

  function isCode(line: number, column: number): boolean {
    let offset = 0;
    for (const token of tokensFor(line)) {
      offset += token.text.length;
      if (column < offset) return token.type !== "string" && token.type !== "comment" && token.type !== "regex";
    }
    return true;
  }

  let bracket = $derived(
    focused && collapsed && coloured ? matchBracket(lines, caret, settings.brackets, isCode) : null,
  );
  let bracketsByLine = $derived.by(() => {
    const map = new Map<number, LineMatchRange[]>();
    if (!bracket?.partner) return map;
    for (const { line, column } of [bracket.at, bracket.partner]) {
      map.set(line, [...(map.get(line) ?? []), { start: column, end: column + 1, active: false }]);
    }
    return map;
  });

  interface Segment {
    text: string;
    class: string;
  }

  function segmentsFor(index: number): Segment[] {
    const line = lines[index] ?? "";
    const plain = (text: string): SyntaxToken => ({ text, type: "text" });
    const found = sliceTokensWithMatches(line, tokensFor(index), matchesByLine.get(index) ?? [], plain);
    const layered = found.map(({ match, ...token }) => ({ ...token, find: match }));
    const segments = sliceTokensWithMatches(line, layered, bracketsByLine.get(index) ?? [], (text) => ({
      ...plain(text),
      find: "none" as const,
    })).map((part) => ({
      text: part.text,
      class: `${tokenClass(part.type)} ${
        part.find === "active" ? "rounded-sm bg-warn text-onWarn" : part.find === "match" ? "rounded-sm bg-warn/30" : ""
      } ${part.match === "none" ? "" : "rounded-sm bg-accent/25"}`,
    }));
    if (!showWhitespace) return segments;
    // Nothing here may change a character's width, so a space becomes a dot of
    // the same cell and a tab keeps its own and is underlined.
    return segments.flatMap((segment) =>
      segment.text
        .split(/(\t)/)
        .filter(Boolean)
        .map((text) =>
          text === "\t"
            ? { text, class: `${segment.class} underline decoration-dotted decoration-edgeStrong` }
            : { text: text.replace(/ /g, "·"), class: segment.class },
        ),
    );
  }

  // --- Geometry -------------------------------------------------------------

  /** Where each wrapped line starts, read from the backdrop's own layout. */
  let wrapTops = $state.raw<number[]>([]);
  $effect(() => {
    void [lines, viewWidth, rowPx, zoomPercent, showWhitespace];
    const node = backdrop;
    if (!wordWrap || !drawn || !node) {
      if (untrack(() => wrapTops.length) > 0) wrapTops = [];
      return;
    }
    const rows = node.children;
    const tops = new Array<number>(rows.length + 1);
    for (let i = 0; i < rows.length; i += 1) tops[i] = (rows[i] as HTMLElement).offsetTop;
    const last = rows[rows.length - 1] as HTMLElement | undefined;
    tops[rows.length] = last ? last.offsetTop + last.offsetHeight : 0;
    wrapTops = tops;
  });

  /** Pixels from the top of the text to a zero-based line, before scrolling. */
  export function lineTop(index: number): number {
    return PAD_Y + (wordWrap ? (wrapTops[index] ?? index * rowPx) : index * rowPx);
  }

  function lineHeight(index: number): number {
    return wordWrap && wrapTops.length > index + 1 ? wrapTops[index + 1] - wrapTops[index] : rowPx;
  }

  /** The line at a height, by bisection. */
  function lineAt(y: number): number {
    let low = 0;
    let high = lines.length - 1;
    while (low < high) {
      const middle = (low + high + 1) >> 1;
      if (lineTop(middle) <= y) low = middle;
      else high = middle - 1;
    }
    return low;
  }

  /** The lines numbered and coloured. Wrapped text draws every line for its height, the rest of them plain. */
  let near = $derived(
    !wordWrap ? win : laidOut ? { start: lineAt(scrollTop - 200), end: lineAt(scrollTop + viewHeight + 200) + 1 } : { start: 0, end: 0 },
  );

  /** The row at a height, with how far through it that is. */
  function rowAt(y: number): number {
    const row = lineAt(y);
    return Math.max(0, row + (y - lineTop(row)) / Math.max(1, lineHeight(row)));
  }

  function scrollToRow(row: number): void {
    if (!textarea) return;
    const whole = Math.min(lines.length - 1, Math.max(0, Math.floor(row)));
    textarea.scrollTop = lineTop(whole) - PAD_Y + (row - whole) * lineHeight(whole);
  }

  let sideView = $derived.by<MarginView>(() => {
    const topRow = rowAt(scrollTop);
    return {
      rows: lines.length,
      first: near.start,
      last: near.end,
      scrollTop,
      height: viewHeight,
      rowTop: lineTop,
      topRow,
      rowsInView: rowAt(scrollTop + viewHeight) - topRow,
      scrollToRow,
      scrollBy: (pixels) => {
        if (textarea) textarea.scrollTop += pixels;
      },
    };
  });

  /** The caret's box in viewport pixels. Null when its line is not drawn. */
  function caretBox(offset: number): { x: number; top: number; bottom: number } | null {
    const area = textarea;
    if (!area || !drawn || !backdrop) return null;
    const { line, column } = positionAt(starts, offset);
    const row = backdrop.children[line - win.start];
    if (!row || line < win.start) return null;
    const range = document.createRange();
    let left = column;
    const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
    let node = walker.nextNode() as Text | null;
    while (node && left > node.data.length) {
      left -= node.data.length;
      node = walker.nextNode() as Text | null;
    }
    const box = row.getBoundingClientRect();
    if (!node) return { x: box.left, top: box.top, bottom: box.top + rowPx };
    range.setStart(node, left);
    const at = range.getBoundingClientRect();
    return { x: at.left, top: at.top, bottom: at.bottom };
  }

  function revealCaret(): void {
    const area = textarea;
    if (!area) return;
    const { line } = positionAt(starts, area.selectionEnd);
    const top = lineTop(line);
    if (top < area.scrollTop + PAD_Y) area.scrollTop = Math.max(0, top - PAD_Y);
    else if (top + rowPx > area.scrollTop + area.clientHeight - PAD_Y) {
      area.scrollTop = top + rowPx - area.clientHeight + PAD_Y;
    }
    void tick().then(() => {
      const box = caretBox(area.selectionEnd);
      if (!box || wordWrap) return;
      const view = area.getBoundingClientRect();
      if (box.x < view.left + PAD_X) area.scrollLeft -= view.left + PAD_X - box.x;
      else if (box.x > view.left + area.clientWidth - 24) area.scrollLeft += box.x - view.left - area.clientWidth + 24;
    });
  }

  $effect(() => {
    const area = textarea;
    if (!area) return;
    const measure = () => {
      viewWidth = area.clientWidth;
      viewHeight = area.clientHeight;
    };
    // The observer answers a frame or more later, which would show as text jumping into place.
    measure();
    return observeResize(area, measure);
  });

  // --- Text, caret and undo ---------------------------------------------------

  /** The text the last event left, to tell what the next one changed. */
  let known = untrack(() => value);
  /** An edit of ours is going in: its input event must not start another. */
  let applying = false;
  /** Whether the caret is where the person put it, not where opening the file did. */
  let placed = false;
  let session: SnippetSession | null = null;

  $effect(() => {
    // Someone else's text: another view of this draft, or a discard.
    if (value === known) return;
    known = value;
    session = null;
    closeSuggestions();
  });

  function currentState(): EditorState {
    return {
      text: textarea?.value ?? value,
      selectionStart: textarea?.selectionStart ?? 0,
      selectionEnd: textarea?.selectionEnd ?? 0,
    };
  }

  function readCaret(): void {
    const area = textarea;
    if (!area || applying) return;
    selectionStart = area.selectionStart;
    selectionEnd = area.selectionEnd;
    if (session && !sessionHolds(session, selectionStart, selectionEnd)) session = null;
    if (popup && !popup.refreshing && (selectionStart !== popup.caret || selectionEnd !== popup.end)) closeSuggestions();
    if (!placed) return;
    const from = positionAt(starts, selectionStart);
    const to = positionAt(starts, selectionEnd);
    onselection({
      startLine: from.line + 1,
      // Reaching only the first column of a line does not take that line in.
      endLine: (to.line > from.line && to.column === 0 ? to.line - 1 : to.line) + 1,
      column: from.column + 1,
      length: selectionEnd - selectionStart,
    });
  }

  /** Makes an edit as one undo step. False when the editor cannot take one now. */
  export function apply(edit: TextEdit | null): boolean {
    const area = textarea;
    if (!area || !edit || disabled) return false;
    const before = area.value;
    placed = true;
    area.focus({ preventScroll: true });
    applying = true;
    let result;
    try {
      result = applyToTextarea(area, edit);
    } finally {
      applying = false;
    }
    known = area.value;
    if (known !== before) oninput(known);
    if (session && result !== "unchanged") session = moveSession(session, trimEdit(before, edit));
    if (result === "scripted") {
      toastStore.warning("This edit could not be added to the undo history, so Undo may skip it.");
    }
    readCaret();
    revealCaret();
    if (result !== "unchanged") syncMirrors();
    return true;
  }

  function handleInput(event: Event): void {
    // `apply` reports its edit once; WebKit sends an event for every line of it.
    if (applying) return;
    const area = event.currentTarget as HTMLTextAreaElement;
    const next = area.value;
    const before = known;
    known = next;
    oninput(next);
    const { inputType, isComposing } = event as InputEvent;
    if (session) {
      // Undo and redo step through the mirrored edits too; following them would undo the undo.
      session = inputType?.startsWith("history")
        ? null
        : moveSession(session, changeFromInput(before, next, area.selectionEnd));
      if (!isComposing) syncMirrors();
    }
    const narrowing = !isComposing && (inputType === "insertText" || (popup !== null && inputType === "deleteContentBackward"));
    // Asked for, it stays while a word is typed; otherwise it has to earn its place each time.
    const asked = popup?.explicit === true && popup.items[0]?.kind !== "choice" && wordBefore(next, area.selectionStart) !== "";
    if (popup && narrowing) popup = { ...popup, refreshing: true };
    readCaret();
    if (narrowing) void suggest(asked);
    else closeSuggestions();
  }

  /** Repeats the active stop's text wherever the snippet uses it again. */
  function syncMirrors(): void {
    if (!session) return;
    const state = currentState();
    const changes = mirrorChanges(session, state.text);
    const edit = composeChanges(state, changes);
    if (!edit) return;
    const source = activeRange(session);
    const next = applyMirrors(session, changes);
    const shift = activeRange(next).from - source.from;
    session = null;
    apply({ ...edit, selectionStart: state.selectionStart + shift, selectionEnd: state.selectionEnd + shift });
    session = next;
  }

  /** Puts the caret on a line and column, both one-based, without taking the reader's selection over. */
  export function focusAt(line: number, column: number): void {
    const area = textarea;
    if (!area) return;
    const offset = (starts[line - 1] ?? 0) + Math.max(0, column - 1);
    area.focus({ preventScroll: true });
    area.setSelectionRange(offset, offset);
    readCaret();
    revealCaret();
  }

  /** Selects a span of the text and brings it into view. */
  export function select(from: number, to: number): void {
    const area = textarea;
    if (!area) return;
    placed = true;
    area.focus({ preventScroll: true });
    area.setSelectionRange(from, to);
    readCaret();
    revealCaret();
  }

  // --- Commands ---------------------------------------------------------------

  export function run(command: EditorCommand): void {
    if (disabled) return;
    const state = currentState();
    const comments = (edit: TextEdit | null) => {
      if (!edit) toastStore.info("Waylode knows no comment syntax for this file type.");
      return edit;
    };
    switch (command) {
      case "suggest": void suggest(true); return;
      case "tab-moves-focus": tabMovesFocus = !tabMovesFocus; return;
      case "indent": apply(indentLines(state, indentStyle)); return;
      case "outdent": apply(outdentLines(state, indentStyle)); return;
      case "line-comment": apply(comments(toggleLineComment(state, settings))); return;
      case "block-comment": apply(comments(toggleBlockComment(state, settings))); return;
      case "move-up": apply(moveLines(state, -1)); return;
      case "move-down": apply(moveLines(state, 1)); return;
      case "copy-up": apply(duplicateLines(state, -1)); return;
      case "copy-down": apply(duplicateLines(state, 1)); return;
      case "delete-line": apply(deleteLines(state)); return;
      case "select-line": apply(selectLines(state)); return;
      case "join-lines": apply(joinLines(state)); return;
      case "trim-whitespace": {
        const edit = trimTrailingWhitespace(state);
        if (edit) apply(edit);
        else toastStore.info("No line ends in whitespace.");
        return;
      }
    }
  }

  // --- Suggestions and snippets -------------------------------------------------

  let popup = $state.raw<{
    items: Suggestion[];
    total: number;
    partial: boolean;
    active: number;
    explicit: boolean;
    /** The selection it was opened for; it closes when that moves. */
    caret: number;
    end: number;
    refreshing: boolean;
    box: { x: number; top: number; bottom: number };
  } | null>(null);
  let announcement = $state("");

  function closeSuggestions(): void {
    if (popup) popup = null;
    announcement = "";
  }

  /** Prose is not completed as it is typed: Enter there means a new line. */
  const PROSE = new Set<SupportedLanguage>(["plaintext", "markdown", "restructuredtext", "latex", "diff", "ignore"]);

  async function suggest(explicit: boolean, choices?: readonly string[]): Promise<void> {
    const { text, selectionStart: from, selectionEnd: to } = currentState();
    let list: { items: Suggestion[]; total: number; partial: boolean };
    if (choices) {
      const items = choices.map((label): Suggestion => ({ kind: "choice", label, detail: "", from, snippet: null }));
      list = { items, total: items.length, partial: false };
    } else {
      if (!explicit) {
        const at = positionAt(starts, from);
        const typed = wordBefore(text, from);
        if (from !== to || typed.length < MIN_AUTO_PREFIX || PROSE.has(language) || !drawn || !isCode(at.line, Math.max(0, at.column - 1))) {
          closeSuggestions();
          return;
        }
      }
      list = suggestions(text, from, snippetsForLanguage(settings.id));
    }
    if (list.items.length === 0) {
      closeSuggestions();
      if (explicit) announcement = "No suggestions";
      return;
    }
    // The line being typed in must be drawn before the caret can be measured on it.
    if (popup) popup = { ...popup, refreshing: true };
    await tick();
    const area = textarea;
    if (!area || area.selectionStart !== from || area.selectionEnd !== to || area.value !== text) return closeSuggestions();
    const box = caretBox(from);
    if (!box) {
      closeSuggestions();
      if (explicit) toastStore.info("Suggestions are off while this file is shown as plain text.");
      return;
    }
    popup = { ...list, active: 0, explicit, caret: from, end: to, refreshing: false, box };
    announcement = `${list.total} suggestion${list.total === 1 ? "" : "s"}`;
  }

  function accept(index: number): void {
    const item = popup?.items[index];
    const state = currentState();
    closeSuggestions();
    if (!item) return;
    if (!item.snippet) {
      const at = item.from + item.label.length;
      apply({ from: item.from, to: state.selectionEnd, insert: item.label, selectionStart: at, selectionEnd: at });
      if (item.kind === "choice") moveStop(1);
      return;
    }
    const at = positionAt(starts, item.from);
    const line = lines[at.line] ?? "";
    const expanded = expandSnippet(item.snippet.body, {
      filePath,
      workspaceName,
      selectedText: state.text.slice(state.selectionStart, state.selectionEnd),
      currentLine: line,
      currentWord: wordBefore(state.text, state.selectionStart),
      lineIndex: at.line,
      lineComment: settings.lineComment,
      blockComment: settings.blockComment as [string, string] | null,
      indentation: /^[ \t]*/.exec(line.slice(0, at.column))?.[0] ?? "",
      indentUnit: indentStyle.unit,
    });
    if (!expanded) {
      toastStore.error(`"${item.snippet.name}" was not inserted: it expands too far (over ${MAX_SNIPPET_CHARS.toLocaleString()} characters, or too many repeated stops).`);
      return;
    }
    session = null;
    const end = item.from + (expanded.stops.at(-1)?.ranges[0].from ?? expanded.text.length);
    apply({ from: item.from, to: state.selectionEnd, insert: expanded.text, selectionStart: end, selectionEnd: end });
    session = startSession(expanded, item.from);
    selectStop();
  }

  function selectStop(): void {
    if (!session) return;
    const stop = session.stops[session.active];
    const range = activeRange(session);
    apply(selectionEdit(range.from, range.to));
    if (stop.index === 0) session = null;
    else if (stop.choices) void suggest(true, stop.choices);
  }

  function moveStop(delta: 1 | -1): void {
    if (!session) return;
    session = stepSession(session, delta) ?? (delta === 1 ? null : session);
    selectStop();
  }

  /** Typing at an edge scrolls too, so the list follows the caret and closes only when it is out of view. */
  async function handleScroll(event: Event): Promise<void> {
    const area = event.currentTarget as HTMLTextAreaElement;
    scrollTop = area.scrollTop;
    scrollLeft = area.scrollLeft;
    if (!popup) return;
    await tick();
    const box = caretBox(area.selectionStart);
    const view = area.getBoundingClientRect();
    if (!popup) return;
    if (!box || box.top < view.top || box.bottom > view.bottom || box.x < view.left || box.x > view.right) closeSuggestions();
    else popup = { ...popup, box };
  }

  // --- Keys ---------------------------------------------------------------------

  /** After Escape, the next Tab leaves the editor instead of indenting. */
  let leaving = $state(false);

  function handlePopupKey(event: KeyboardEvent): boolean {
    if (!popup || event.metaKey || event.ctrlKey || event.altKey) return false;
    const count = popup.items.length;
    const move = (to: number) => {
      if (popup) popup = { ...popup, active: (to + count) % count };
    };
    switch (event.key) {
      case "ArrowDown": move(popup.active + 1); return true;
      case "ArrowUp": move(popup.active - 1); return true;
      case "PageDown": move(Math.min(count - 1, popup.active + 8)); return true;
      case "PageUp": move(Math.max(0, popup.active - 8)); return true;
      case "Escape": closeSuggestions(); return true;
      case "Enter":
      case "Tab":
        if (event.shiftKey) return false;
        accept(popup.active);
        return true;
      default: return false;
    }
  }

  function handleEditorKey(event: KeyboardEvent): boolean {
    if (handlePopupKey(event)) return true;
    const bare = !event.metaKey && !event.ctrlKey && !event.altKey;
    if (event.key === "Escape" && bare) {
      if (session) {
        session = null;
        const { selectionEnd: at } = currentState();
        apply(selectionEdit(at));
        return true;
      }
      // Not taken: the find bar closes on it too.
      leaving = true;
      return false;
    }
    if (event.key === "Tab" && bare) {
      if (tabMovesFocus || leaving) return false;
      if (session) moveStop(event.shiftKey ? -1 : 1);
      else apply(event.shiftKey ? outdentLines(currentState(), indentStyle) : tabEdit(currentState(), indentStyle));
      return true;
    }
    if (event.key === "Enter" && bare && !event.shiftKey) {
      apply(enterEdit(currentState(), indentStyle, settings));
      return true;
    }
    if (event.key === "Backspace" && bare) return apply(backspacePair(currentState(), settings));
    const command = commandForKey(event, $hostPlatform.os === "macos");
    if (!command) return false;
    run(command);
    return true;
  }

  function handleKeydown(event: KeyboardEvent): void {
    // Enter, Tab and Escape inside a composition belong to the input method.
    if (disabled || isImeComposition(event)) return;
    if (event.key === "Shift" || event.key === "Control" || event.key === "Alt" || event.key === "Meta") return;
    placed = true;
    if (handleEditorKey(event)) {
      event.preventDefault();
      event.stopPropagation();
    }
    if (event.key !== "Escape") leaving = false;
  }

  /** `beforeinput` and not a key: it carries the character, whatever keys the layout needed for it. */
  function handleBeforeInput(event: InputEvent): void {
    if (applying || disabled || event.isComposing || event.inputType !== "insertText" || !event.data) return;
    const edit = typeCharacter(currentState(), event.data, settings);
    if (!edit) return;
    event.preventDefault();
    closeSuggestions();
    apply(edit);
  }

  function handleGutterPointer(event: PointerEvent, index: number): void {
    if (event.button !== 0 || !textarea) return;
    event.preventDefault();
    placed = true;
    const line = selectionEdit(starts[index], Math.min(textarea.value.length, starts[index] + lines[index].length + 1));
    if (!event.shiftKey) return void apply(line);
    const state = currentState();
    apply(selectionEdit(Math.min(state.selectionStart, line.selectionStart), Math.max(state.selectionEnd, line.selectionEnd)));
  }

  let limits = $derived(
    !highlight || value.length > MAX_COLOURED_CHARS
      ? "Plain text: this file is too large to colour while editing"
      : !laidOut
        ? `Plain text: word wrap colours up to ${MAX_WRAPPED_LINES.toLocaleString()} lines while editing`
        : bracket?.limited
          ? `No matching bracket within ${BRACKET_SEARCH_LINES.toLocaleString()} lines`
          : null,
  );
  $effect(() => {
    notice = limits;
  });

  const MARK_SHAPES: Record<string, { glyph: string; tone: string; name: string }> = {
    error: { glyph: "✕", tone: "text-danger", name: "an error" },
    warning: { glyph: "!", tone: "text-warn", name: "a warning" },
    style: { glyph: "~", tone: "text-textMuted", name: "a style note" },
  };

  let digits = $derived(Math.max(3, String(lines.length).length));
  let metrics = $derived(
    `font-size: ${0.75 * (zoomPercent / 100)}rem; line-height: ${rowPx}px; tab-size: ${TAB_SIZE}; letter-spacing: 0; font-variant-ligatures: none;`,
  );
</script>

<svelte:document onselectionchange={readCaret} />

<div class="relative flex min-h-0 w-full flex-1 bg-background" data-testid="code-editor">
  {#if measured}{@render before?.(sideView)}{/if}
  {#if measured}
    <!-- Justified: pointer shortcut only. Select line is a keyboard command, and the numbers repeat what the status bar says. -->
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div
      class="relative shrink-0 select-none overflow-hidden font-mono"
      style="{metrics} width: calc({digits}ch + 1.5rem);"
      data-testid="code-editor-gutter"
      onwheel={(event) => {
        if (textarea) textarea.scrollTop += event.deltaY;
      }}
    >
      {#each { length: near.end - near.start } as _, i (near.start + i)}
        {@const index = near.start + i}
        {@const mark = MARK_SHAPES[lineMarks?.get(index + 1) ?? ""]}
        <div
          class="absolute inset-x-0 cursor-pointer pr-3 text-right {index === caret.line && focused ? 'text-textPrimary' : 'text-faint hover:text-textPrimary'}"
          style="top: {lineTop(index) - scrollTop}px; height: {rowPx}px;"
          aria-hidden="true"
          onpointerdown={(event) => handleGutterPointer(event, index)}
        >{index + 1}</div>{#if mark}
          <span
            class="absolute left-1 font-semibold {mark.tone}"
            style="top: {lineTop(index) - scrollTop}px;"
            role="img"
            aria-label="Line {index + 1} has {mark.name}"
            title="Line {index + 1} has {mark.name}. Language checks below the editor say what it is."
            data-testid="code-guard-mark"
            data-severity={lineMarks?.get(index + 1)}
          >{mark.glyph}</span>
        {/if}
      {/each}
    </div>
  {/if}

  <div class="relative min-h-0 min-w-0 flex-1">
    {#if laidOut}
      <div
        class="pointer-events-none absolute left-0 top-0 overflow-hidden font-mono"
        style="{metrics} width: {viewWidth}px; height: {viewHeight}px;"
        aria-hidden="true"
      >
        {#if focused && collapsed}
          <div
            class="absolute inset-x-0 bg-surfaceHover/60"
            style="top: {lineTop(caret.line) - scrollTop}px; height: {lineHeight(caret.line)}px;"
            data-testid="code-current-line"
          ></div>
        {/if}
        {#if drawn}
          <div
            bind:this={backdrop}
            class="editor-text absolute"
            style="left: {PAD_X - scrollLeft}px; top: {PAD_Y + win.start * rowPx - scrollTop}px; {wordWrap ? `width: ${viewWidth - PAD_X * 2}px;` : ''}"
            data-testid="code-editor-backdrop"
          >{#each { length: win.end - win.start } as _, i}<div
              class={wordWrap ? "wrap-break-word whitespace-pre-wrap" : "whitespace-pre"}
              style="min-height: {rowPx}px;"
            >{#if win.start + i >= near.start && win.start + i < near.end}{#each segmentsFor(win.start + i) as segment}<span class={segment.class}>{segment.text}</span>{/each}{:else}{lines[win.start + i]}{/if}</div>{/each}</div>
        {/if}
      </div>
    {/if}
    <textarea
      bind:this={textarea}
      {value}
      oninput={handleInput}
      onbeforeinput={handleBeforeInput}
      onkeydown={handleKeydown}
      onpointerdown={() => (placed = true)}
      oncompositionstart={closeSuggestions}
      oncompositionend={() => queueMicrotask(syncMirrors)}
      onscroll={handleScroll}
      onkeyup={readCaret}
      onselect={readCaret}
      onfocus={() => {
        focused = true;
        readCaret();
      }}
      onblur={() => {
        focused = false;
        leaving = false;
        closeSuggestions();
      }}
      {disabled}
      spellcheck="false"
      autocapitalize="off"
      autocomplete="off"
      aria-label="Edit {filePath}"
      aria-describedby={hintId}
      aria-autocomplete="list"
      aria-controls={popup ? listId : undefined}
      aria-activedescendant={popup ? `${listId}-${popup.active}` : undefined}
      class="editor-area gp-scroll absolute inset-0 m-0 h-full w-full resize-none border-none bg-transparent font-mono text-textPrimary focus:outline-hidden {drawn
        ? 'editor-clear'
        : ''} {wordWrap ? 'whitespace-pre-wrap overflow-x-hidden' : 'whitespace-pre overflow-x-auto'}"
      style="{metrics} padding: {PAD_Y}px {PAD_X}px;"
    ></textarea>
  </div>
  {#if measured}{@render after?.(sideView)}{/if}

  <span id={hintId} class="sr-only">
    Tab indents. To leave the editor, press Escape and then Tab or Shift Tab, or press
    {shortcutTextLabel("⌃M", $hostPlatform.os)} so that Tab always moves focus.
  </span>
  <span class="sr-only" role="status">{announcement}</span>
  {#if popup}
    <EditorSuggest
      id={listId}
      items={popup.items}
      active={popup.active}
      total={popup.total}
      partial={popup.partial}
      x={popup.box.x}
      top={popup.box.top}
      bottom={popup.box.bottom}
      onpick={accept}
    />
  {/if}
</div>

<style>
  /* The textarea's own glyphs are hidden and its caret kept; WebKit paints the
     fill colour, not `color`, on form controls. */
  .editor-clear {
    color: transparent;
    -webkit-text-fill-color: transparent;
    caret-color: rgb(var(--c-text));
  }
  /* Colour only. A bold or slanted face can have its own advance width, which
     would walk the text out from under the caret. */
  .editor-text :global(span) {
    font-weight: inherit;
    font-style: inherit;
  }
  /* The system paints the textarea's text itself here, so one copy is enough. */
  @media (forced-colors: active) {
    .editor-text {
      display: none;
    }
    .editor-clear {
      -webkit-text-fill-color: currentColor;
    }
  }
</style>
