// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Indentation: what a file uses, and Tab, Shift+Tab and Enter over it. */

import {
  composeChanges,
  lineEnd,
  lineStart,
  selectedLines,
  type EditorState,
  type TextChange,
  type TextEdit,
} from "./textEdit";
import type { EditorLanguage } from "./languageSettings";

export interface IndentStyle {
  /** What one level inserts: a tab, or `size` spaces. */
  unit: string;
  size: number;
  /** False when the file has no indented line to read it from. */
  detected: boolean;
}

/** The lines read to tell a file's indentation. */
export const INDENT_SAMPLE_LINES = 2_000;

const TAB_LANGUAGES = new Set(["go", "makefile"]);
const FOUR_SPACE_LANGUAGES = new Set(["python", "rust", "java", "csharp", "kotlin", "c", "cpp", "swift", "php", "zig"]);

/** What a new file in this language starts with. */
export function defaultIndent(languageId: string): IndentStyle {
  if (TAB_LANGUAGES.has(languageId)) return { unit: "\t", size: 4, detected: false };
  const size = FOUR_SPACE_LANGUAGES.has(languageId) ? 4 : 2;
  return { unit: " ".repeat(size), size, detected: false };
}

/**
 * Reads the step between a line and the one above it, not the depth of each:
 * a deeply nested two-space file has more four- and six-space lines than
 * two-space ones, and counting depth calls it a four-space file.
 */
export function detectIndent(lines: readonly string[], fallback: IndentStyle): IndentStyle {
  let tabs = 0;
  let spaced = 0;
  const steps = new Map<number, number>();
  let previous = 0;
  const limit = Math.min(lines.length, INDENT_SAMPLE_LINES);
  for (let i = 0; i < limit; i += 1) {
    const line = lines[i];
    if (line.startsWith("\t")) {
      tabs += 1;
      continue;
    }
    let width = 0;
    while (line.charCodeAt(width) === 32) width += 1;
    // A blank line says nothing, and ` * ` is a comment's margin, not a level.
    if (width === line.length || (line[width] === "*" && width % 2 === 1)) continue;
    if (width > 0) spaced += 1;
    const step = Math.abs(width - previous);
    previous = width;
    if (step >= 2 && step <= 8) steps.set(step, (steps.get(step) ?? 0) + 1);
  }
  if (tabs > spaced) return { unit: "\t", size: 4, detected: true };
  let size = 0;
  let best = 0;
  for (const [step, count] of steps) {
    if (count > best || (count === best && step < size)) {
      best = count;
      size = step;
    }
  }
  return size === 0 ? fallback : { unit: " ".repeat(size), size, detected: true };
}

export function indentLabel(style: IndentStyle): string {
  return style.unit === "\t" ? "Tabs" : `Spaces: ${style.size}`;
}

function* linesIn(text: string, from: number, to: number): Generator<{ start: number; end: number }> {
  let start = from;
  for (;;) {
    const end = Math.min(to, lineEnd(text, start));
    yield { start, end };
    if (end >= to) return;
    start = end + 1;
  }
}

export function indentLines(state: EditorState, style: IndentStyle): TextEdit | null {
  const block = selectedLines(state);
  const changes: TextChange[] = [];
  const single = !state.text.slice(block.from, block.to).includes("\n");
  for (const { start, end } of linesIn(state.text, block.from, block.to)) {
    // An empty line gains no trailing whitespace, unless it is the only one.
    if (start === end && !single) continue;
    changes.push({ from: start, to: start, insert: style.unit });
  }
  return composeChanges(state, changes);
}

export function outdentLines(state: EditorState, style: IndentStyle): TextEdit | null {
  const block = selectedLines(state);
  const changes: TextChange[] = [];
  for (const { start } of linesIn(state.text, block.from, block.to)) {
    if (state.text[start] === "\t") {
      changes.push({ from: start, to: start + 1, insert: "" });
      continue;
    }
    let width = 0;
    while (width < style.size && state.text[start + width] === " ") width += 1;
    if (width > 0) changes.push({ from: start, to: start + width, insert: "" });
  }
  return composeChanges(state, changes);
}

/** Tab: indents a selection of whole or several lines, otherwise types one indent. */
export function tabEdit(state: EditorState, style: IndentStyle): TextEdit | null {
  const { text, selectionStart, selectionEnd } = state;
  if (selectionEnd > selectionStart) {
    const selected = text.slice(selectionStart, selectionEnd);
    const wholeLine = selectionStart === lineStart(text, selectionStart) && selectionEnd === lineEnd(text, selectionStart);
    if (selected.includes("\n") || wholeLine) return indentLines(state, style);
  }
  let insert = style.unit;
  if (style.unit !== "\t") {
    // To the next stop, as the columns of the line above it are.
    const column = selectionStart - lineStart(text, selectionStart);
    insert = " ".repeat(style.size - (column % style.size));
  }
  const caret = selectionStart + insert.length;
  return { from: selectionStart, to: selectionEnd, insert, selectionStart: caret, selectionEnd: caret };
}

/**
 * Enter: the line's own indentation, one level more after an opening bracket
 * (or a Python block's colon), and a closing bracket that follows put on a line
 * of its own.
 */
export function enterEdit(state: EditorState, style: IndentStyle, language: EditorLanguage): TextEdit {
  const { text, selectionStart, selectionEnd } = state;
  const start = lineStart(text, selectionStart);
  const before = text.slice(start, selectionStart);
  const base = /^[ \t]*/.exec(before)?.[0] ?? "";
  const code = before.trimEnd();
  const pair = language.brackets.find(([open]) => open.length === 1 && code.endsWith(open));
  const opens = pair !== undefined || (language.id === "python" && code.endsWith(":"));
  const inner = `\n${base}${opens ? style.unit : ""}`;
  const splits = pair !== undefined && text.startsWith(pair[1], selectionEnd);
  const caret = selectionStart + inner.length;
  return {
    from: selectionStart,
    to: selectionEnd,
    insert: splits ? `${inner}\n${base}` : inner,
    selectionStart: caret,
    selectionEnd: caret,
  };
}
