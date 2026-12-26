// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The editor's one kind of change: a single replaced span and the selection it
 * leaves. Every command returns one of these from a pure function, so it can be
 * tested without a textarea, and is applied as one native undo step.
 */

export interface EditorState {
  text: string;
  selectionStart: number;
  selectionEnd: number;
}

export interface TextEdit {
  from: number;
  /** Exclusive. */
  to: number;
  insert: string;
  selectionStart: number;
  selectionEnd: number;
}

/** One of several spans to change together; offsets are into the original text. */
export interface TextChange {
  from: number;
  to: number;
  insert: string;
}

export function applyEdit(state: EditorState, edit: TextEdit): EditorState {
  return {
    text: state.text.slice(0, edit.from) + edit.insert + state.text.slice(edit.to),
    selectionStart: edit.selectionStart,
    selectionEnd: edit.selectionEnd,
  };
}

/** Moves the selection and changes nothing. */
export function selectionEdit(start: number, end = start): TextEdit {
  return { from: start, to: start, insert: "", selectionStart: start, selectionEnd: end };
}

/**
 * Where `offset` lands once `changes` (sorted, not overlapping) are made.
 * `stick` decides an insertion exactly at the offset: `before` keeps the offset
 * in front of the new text, `after` carries it past.
 */
export function mapOffset(offset: number, changes: readonly TextChange[], stick: "before" | "after"): number {
  let delta = 0;
  for (const change of changes) {
    if (change.from > offset || (change.from === offset && change.to > offset)) break;
    if (change.to < offset || (change.to === offset && change.from < change.to)) {
      delta += change.insert.length - (change.to - change.from);
      continue;
    }
    if (change.from === offset) {
      if (stick === "after") delta += change.insert.length;
      continue;
    }
    // Inside a replaced span: there is no true answer, so land at its end.
    return change.from + delta + change.insert.length;
  }
  return offset + delta;
}

/**
 * Folds several changes into the one span an undo step can hold, carrying the
 * selection through them. Null when there is nothing to change.
 */
export function composeChanges(state: EditorState, changes: readonly TextChange[]): TextEdit | null {
  if (changes.length === 0) return null;
  const from = changes[0].from;
  const to = changes[changes.length - 1].to;
  const parts: string[] = [];
  let cursor = from;
  for (const change of changes) {
    parts.push(state.text.slice(cursor, change.from), change.insert);
    cursor = change.to;
  }
  const collapsed = state.selectionStart === state.selectionEnd;
  return {
    from,
    to,
    insert: parts.join(""),
    selectionStart: mapOffset(state.selectionStart, changes, collapsed ? "after" : "before"),
    selectionEnd: mapOffset(state.selectionEnd, changes, "after"),
  };
}

const isLowSurrogate = (unit: number) => unit >= 0xdc00 && unit <= 0xdfff;

/** Drops the ends the old and new text share, so the browser retypes only what changed. */
export function trimEdit(text: string, edit: TextEdit): TextEdit {
  let { from, to, insert } = edit;
  let head = 0;
  const headMax = Math.min(to - from, insert.length);
  while (head < headMax && text.charCodeAt(from + head) === insert.charCodeAt(head)) head += 1;
  // Never cut a surrogate pair in two: the lone half would be typed as U+FFFD.
  if (head > 0 && (isLowSurrogate(text.charCodeAt(from + head)) || isLowSurrogate(insert.charCodeAt(head)))) head -= 1;
  from += head;
  insert = insert.slice(head);
  let tail = 0;
  const tailMax = Math.min(to - from, insert.length);
  while (tail < tailMax && text.charCodeAt(to - 1 - tail) === insert.charCodeAt(insert.length - 1 - tail)) tail += 1;
  if (tail > 0 && isLowSurrogate(text.charCodeAt(to - tail))) tail -= 1;
  return { ...edit, from, to: to - tail, insert: tail > 0 ? insert.slice(0, insert.length - tail) : insert };
}

/** Start of the line holding `offset`. */
export function lineStart(text: string, offset: number): number {
  return offset <= 0 ? 0 : text.lastIndexOf("\n", offset - 1) + 1;
}

/** End of the line holding `offset`, before its line break. */
export function lineEnd(text: string, offset: number): number {
  const next = text.indexOf("\n", offset);
  return next === -1 ? text.length : next;
}

/**
 * The whole lines a selection covers, without the last line break. A selection
 * that stops at the first column of a line does not take that line in, as in
 * VS Code: dragging over two lines and their breaks is two lines, not three.
 */
export function selectedLines(state: EditorState): { from: number; to: number } {
  const { text, selectionStart, selectionEnd } = state;
  const last =
    selectionEnd > selectionStart && lineStart(text, selectionEnd) === selectionEnd ? selectionEnd - 1 : selectionEnd;
  return { from: lineStart(text, selectionStart), to: lineEnd(text, last) };
}

/** The offset each line starts at. */
export function lineOffsets(lines: readonly string[]): number[] {
  const starts = new Array<number>(lines.length);
  let offset = 0;
  for (let i = 0; i < lines.length; i += 1) {
    starts[i] = offset;
    offset += lines[i].length + 1;
  }
  return starts;
}

/** Zero-based line and column of `offset`, over the offsets above. */
export function positionAt(starts: readonly number[], offset: number): { line: number; column: number } {
  let low = 0;
  let high = starts.length - 1;
  while (low < high) {
    const mid = (low + high + 1) >>> 1;
    if (starts[mid] <= offset) low = mid;
    else high = mid - 1;
  }
  return { line: low, column: Math.max(0, offset - (starts[low] ?? 0)) };
}

/**
 * The span one input event replaced, read off the caret it left: everything
 * after the caret was already there. Repeated characters make a plain prefix
 * diff ambiguous, and a snippet's tab stops must know which side was typed on.
 */
export function changeFromInput(before: string, after: string, caret: number): TextChange {
  const suffix = after.length - caret;
  let to = before.length - suffix;
  let end = caret;
  if (to < 0 || before.slice(to) !== after.slice(caret)) {
    let shared = 0;
    const max = Math.min(before.length, after.length);
    while (shared < max && before.charCodeAt(before.length - 1 - shared) === after.charCodeAt(after.length - 1 - shared)) shared += 1;
    to = before.length - shared;
    end = after.length - shared;
  }
  let from = 0;
  const max = Math.min(to, end);
  while (from < max && before.charCodeAt(from) === after.charCodeAt(from)) from += 1;
  return { from, to, insert: after.slice(from, end) };
}

/** The parts of a textarea an edit needs. */
export interface EditTarget {
  value: string;
  selectionStart: number;
  selectionEnd: number;
  focus(options?: FocusOptions): void;
  setSelectionRange(start: number, end: number): void;
  setRangeText(text: string, start: number, end: number, mode: SelectionMode): void;
  dispatchEvent(event: Event): boolean;
  readonly ownerDocument: { execCommand(command: string, showUi?: boolean, value?: string): boolean };
}

/** How the text went in. `scripted` means the browser refused the command and its undo history is gone. */
export type ApplyResult = "native" | "scripted" | "unchanged";

/** Up to this many line breaks `insertText` is quick enough; past it, `insertHTML` goes first. */
const TYPED_LINE_BREAKS = 20;
/** Past this many, `insertText` is not tried at all: WebKit took 12 s over 1,500 lines, and more than twice that for twice as many. */
const MAX_TYPED_LINE_BREAKS = 1_000;

/**
 * Replaces the selection through the browser, trying the quickest command that
 * leaves exactly `expected`. A textarea takes `insertHTML` as text and as one
 * step, in time that grows with the text and not its square. WebKit drops one
 * final line break from it, hence the second try with one to spare.
 */
function typeOver(target: EditTarget, insert: string, before: string, expected: string): void {
  const page = target.ownerDocument;
  if (insert === "") {
    page.execCommand("delete");
    return;
  }
  const breaks = insert.split("\n", MAX_TYPED_LINE_BREAKS + 2).length - 1;
  if (breaks > TYPED_LINE_BREAKS) {
    const { selectionStart, selectionEnd } = target;
    const html = insert.replace(/&/g, "&amp;").replace(/</g, "&lt;");
    for (const attempt of insert.endsWith("\n") ? [html, `${html}\n`] : [html]) {
      page.execCommand("insertHTML", false, attempt);
      if (target.value === expected) return;
      if (target.value !== before) page.execCommand("undo");
      if (target.value !== before) return;
      target.setSelectionRange(selectionStart, selectionEnd);
    }
    if (breaks > MAX_TYPED_LINE_BREAKS) return;
  }
  page.execCommand("insertText", false, insert);
}

/**
 * Makes `edit` as if it had been typed. `execCommand` is deprecated and is
 * still the only route that joins the textarea's own undo history; assigning
 * the value or `setRangeText` clears or bypasses it. The result is checked, not
 * trusted: if the browser refused or altered the text, it is set outright.
 */
export function applyToTextarea(target: EditTarget, edit: TextEdit): ApplyResult {
  const before = target.value;
  const { from, to, insert } = trimEdit(before, edit);
  const expected = before.slice(0, from) + insert + before.slice(to);
  let result: ApplyResult = "unchanged";
  if (expected !== before) {
    target.focus({ preventScroll: true });
    target.setSelectionRange(from, to);
    try {
      typeOver(target, insert, before, expected);
    } catch {
      // Judged by the text below, like a refusal.
    }
    result = "native";
    if (target.value !== expected) {
      if (target.value === before) target.setRangeText(insert, from, to, "end");
      if (target.value !== expected) target.value = expected;
      target.dispatchEvent(new Event("input", { bubbles: true }));
      result = "scripted";
    }
  }
  target.setSelectionRange(edit.selectionStart, edit.selectionEnd);
  return result;
}
