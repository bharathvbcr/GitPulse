// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Whole-line commands: comment, move, duplicate, delete, select, join, trim. */

import {
  composeChanges,
  lineEnd,
  lineStart,
  selectedLines,
  selectionEdit,
  type EditorState,
  type TextChange,
  type TextEdit,
} from "./textEdit";
import type { EditorLanguage, Pair } from "./languageSettings";

/**
 * Line comments on or off for every selected line. A language with only block
 * comments (HTML, CSS) wraps the lines instead. Null when it has neither.
 */
export function toggleLineComment(state: EditorState, language: EditorLanguage): TextEdit | null {
  const block = selectedLines(state);
  const mark = language.lineComment;
  if (mark === null) {
    if (!language.blockComment) return null;
    const body = state.text.slice(block.from, block.to);
    const from = block.from + (body.length - body.trimStart().length);
    const to = block.to - (body.length - body.trimEnd().length);
    return toggleBlock(state, language.blockComment, Math.min(from, to), Math.max(from, to));
  }
  const lines: { start: number; indent: number; blank: boolean }[] = [];
  let start = block.from;
  for (const line of state.text.slice(block.from, block.to).split("\n")) {
    const indent = line.length - line.trimStart().length;
    lines.push({ start, indent, blank: line.trim() === "" });
    start += line.length + 1;
  }
  const written = lines.filter((line) => !line.blank);
  const targets = written.length > 0 ? written : lines;
  const changes: TextChange[] = [];
  if (written.length > 0 && written.every((line) => state.text.startsWith(mark, line.start + line.indent))) {
    for (const line of written) {
      const from = line.start + line.indent;
      const to = from + mark.length;
      changes.push({ from, to: state.text[to] === " " ? to + 1 : to, insert: "" });
    }
  } else {
    // One column for the whole block, so the code keeps its shape.
    const column = Math.min(...targets.map((line) => line.indent));
    for (const line of targets) {
      changes.push({ from: line.start + column, to: line.start + column, insert: `${mark} ` });
    }
  }
  return composeChanges(state, changes);
}

function toggleBlock(state: EditorState, [open, close]: Pair, from: number, to: number): TextEdit {
  const { text } = state;
  const body = text.slice(from, to);
  // Already commented, with the marks inside the selection.
  if (body.length >= open.length + close.length && body.startsWith(open) && body.endsWith(close)) {
    const head = open.length + (body[open.length] === " " ? 1 : 0);
    const tail = close.length + (body.length - close.length > head && body[body.length - close.length - 1] === " " ? 1 : 0);
    return composeChanges(state, [
      { from, to: from + head, insert: "" },
      { from: to - tail, to, insert: "" },
    ])!;
  }
  // Or just outside it.
  for (const pad of [" ", ""]) {
    const before = open + pad;
    const after = pad + close;
    if (text.startsWith(before, from - before.length) && from >= before.length && text.startsWith(after, to)) {
      return composeChanges(state, [
        { from: from - before.length, to: from, insert: "" },
        { from: to, to: to + after.length, insert: "" },
      ])!;
    }
  }
  const start = from + open.length + 1;
  return {
    from,
    to,
    insert: `${open} ${body} ${close}`,
    selectionStart: start,
    selectionEnd: start + body.length,
  };
}

export function toggleBlockComment(state: EditorState, language: EditorLanguage): TextEdit | null {
  return language.blockComment
    ? toggleBlock(state, language.blockComment, state.selectionStart, state.selectionEnd)
    : null;
}

/** Null at the top or bottom of the file. */
export function moveLines(state: EditorState, direction: -1 | 1): TextEdit | null {
  const { text } = state;
  const block = selectedLines(state);
  const body = text.slice(block.from, block.to);
  if (direction === -1) {
    if (block.from === 0) return null;
    const start = lineStart(text, block.from - 1);
    const above = text.slice(start, block.from - 1);
    const shift = above.length + 1;
    return {
      from: start,
      to: block.to,
      insert: `${body}\n${above}`,
      selectionStart: state.selectionStart - shift,
      selectionEnd: state.selectionEnd - shift,
    };
  }
  if (block.to === text.length) return null;
  const end = lineEnd(text, block.to + 1);
  const below = text.slice(block.to + 1, end);
  const shift = below.length + 1;
  const length = text.length;
  return {
    from: block.from,
    to: end,
    insert: `${below}\n${body}`,
    selectionStart: Math.min(length, state.selectionStart + shift),
    selectionEnd: Math.min(length, state.selectionEnd + shift),
  };
}

/** Copies the lines; `direction` says which copy keeps the selection. */
export function duplicateLines(state: EditorState, direction: -1 | 1): TextEdit {
  const block = selectedLines(state);
  const body = state.text.slice(block.from, block.to);
  const shift = direction === 1 ? body.length + 1 : 0;
  const length = state.text.length + body.length + 1;
  return {
    from: block.to,
    to: block.to,
    insert: `\n${body}`,
    selectionStart: Math.min(length, state.selectionStart + shift),
    selectionEnd: Math.min(length, state.selectionEnd + shift),
  };
}

/** Deletes the lines and leaves the caret in its column on the line that takes their place. */
export function deleteLines(state: EditorState): TextEdit | null {
  const { text } = state;
  if (text === "") return null;
  const block = selectedLines(state);
  const column = state.selectionStart - lineStart(text, state.selectionStart);
  const hasNext = block.to < text.length;
  const from = hasNext || block.from === 0 ? block.from : block.from - 1;
  const to = hasNext ? block.to + 1 : block.to;
  const rest = text.slice(0, from) + text.slice(to);
  const start = lineStart(rest, from);
  const caret = Math.min(start + column, lineEnd(rest, start));
  return { from, to, insert: "", selectionStart: caret, selectionEnd: caret };
}

/** Selects the whole lines; again, one line more. */
export function selectLines(state: EditorState): TextEdit {
  const { text } = state;
  const block = selectedLines(state);
  const end = Math.min(text.length, block.to + 1);
  const already = state.selectionStart === block.from && state.selectionEnd === end && end > block.from;
  return selectionEdit(block.from, already ? Math.min(text.length, lineEnd(text, end) + 1) : end);
}

/** Joins the selected lines, or the caret's line with the next, on one space. */
export function joinLines(state: EditorState): TextEdit | null {
  const { text } = state;
  const block = selectedLines(state);
  const several = text.slice(block.from, block.to).includes("\n");
  const to = several ? block.to : block.to < text.length ? lineEnd(text, block.to + 1) : block.to;
  if (to === block.to && !several) return null;
  let joined = "";
  let seam = 0;
  text.slice(block.from, to).split("\n").forEach((line, index) => {
    if (index === 0) {
      joined = line;
      seam = line.length;
      return;
    }
    const left = joined.trimEnd();
    const right = line.trimStart();
    seam = left.length;
    joined = left && right ? `${left} ${right}` : left ? left : joined + right;
  });
  const caret = block.from + seam;
  return { from: block.from, to, insert: joined, selectionStart: caret, selectionEnd: caret };
}

/** Removes spaces and tabs at line ends across the whole file. */
export function trimTrailingWhitespace(state: EditorState): TextEdit | null {
  const changes: TextChange[] = [];
  let start = 0;
  for (const line of state.text.split("\n")) {
    let end = line.length;
    while (end > 0 && (line[end - 1] === " " || line[end - 1] === "\t")) end -= 1;
    if (end < line.length) changes.push({ from: start + end, to: start + line.length, insert: "" });
    start += line.length + 1;
  }
  return composeChanges(state, changes);
}
