// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Pairs: closing, typing over, surrounding, deleting and matching them. */

import { lineEnd, lineStart, type EditorState, type TextEdit } from "./textEdit";
import type { EditorLanguage, Pair } from "./languageSettings";

const WORD = /[\p{L}\p{N}_$]/u;

/** What `char` typed at the selection should do, or null to let the browser type it. */
export function typeCharacter(state: EditorState, char: string, language: EditorLanguage): TextEdit | null {
  if (char.length !== 1) return null;
  const { text, selectionStart, selectionEnd } = state;
  const pair = language.autoClosing.find(([open]) => open === char);

  if (selectionEnd > selectionStart) {
    if (!pair) return null;
    return {
      from: selectionStart,
      to: selectionEnd,
      insert: pair[0] + text.slice(selectionStart, selectionEnd) + pair[1],
      selectionStart: selectionStart + 1,
      selectionEnd: selectionEnd + 1,
    };
  }

  const next = text[selectionStart] ?? "";
  const previous = text[selectionStart - 1] ?? "";
  const closes = language.autoClosing.find(([, close]) => close === char);
  if (next === char && closes && previous !== "\\" && canTypeOver(state, closes)) {
    const caret = selectionStart + 1;
    return { from: selectionStart, to: selectionStart, insert: "", selectionStart: caret, selectionEnd: caret };
  }

  if (!pair || pair[1].length === 0) return null;
  // Only in front of nothing that the new closer would capture.
  const roomAfter = next === "" || /\s/.test(next) || ";:.,=>".includes(next) || language.autoClosing.some(([, close]) => close === next);
  if (!roomAfter || previous === "\\") return null;
  if (pair[0] === pair[1] && (WORD.test(previous) || previous === char)) return null;
  const caret = selectionStart + 1;
  return { from: selectionStart, to: selectionStart, insert: pair[0] + pair[1], selectionStart: caret, selectionEnd: caret };
}

/** A closing bracket still owed on this line is typed, not stepped over. */
function canTypeOver({ text, selectionStart }: EditorState, [open, close]: Pair): boolean {
  if (open === close) return true;
  let depth = 0;
  const end = lineEnd(text, selectionStart);
  for (let i = lineStart(text, selectionStart); i < end; i += 1) {
    if (text[i] === open) depth += 1;
    else if (text[i] === close) depth -= 1;
  }
  return depth <= 0;
}

/** Backspace between an empty pair removes both halves. */
export function backspacePair(state: EditorState, language: EditorLanguage): TextEdit | null {
  const { text, selectionStart, selectionEnd } = state;
  if (selectionStart !== selectionEnd || selectionStart === 0) return null;
  const open = text[selectionStart - 1];
  const next = text[selectionStart];
  if (!language.autoClosing.some((pair) => pair[0] === open && pair[1] === next)) return null;
  const caret = selectionStart - 1;
  return { from: caret, to: selectionStart + 1, insert: "", selectionStart: caret, selectionEnd: caret };
}

export interface BracketPosition {
  line: number;
  column: number;
}

export interface BracketMatch {
  /** The bracket at the caret, and its partner when one was found. */
  at: BracketPosition;
  partner: BracketPosition | null;
  /** The search stopped at `maxLines`, so no partner is not "unbalanced". */
  limited: boolean;
}

/** How far the partner is looked for. */
export const BRACKET_SEARCH_LINES = 2_000;

/**
 * The bracket touching the caret and its partner. `isCode` is asked only at
 * bracket characters, so a brace inside a string or comment is not counted
 * without the whole range being tokenized.
 */
export function matchBracket(
  lines: readonly string[],
  caret: BracketPosition,
  brackets: readonly Pair[],
  isCode: (line: number, column: number) => boolean = () => true,
  maxLines = BRACKET_SEARCH_LINES,
): BracketMatch | null {
  const line = lines[caret.line] ?? "";
  for (const column of [caret.column, caret.column - 1]) {
    const char = line[column];
    if (char === undefined) continue;
    const pair = brackets.find(([open, close]) => open === char || close === char);
    if (!pair || pair[0].length !== 1 || pair[1].length !== 1 || !isCode(caret.line, column)) continue;
    const at = { line: caret.line, column };
    const step = char === pair[0] ? 1 : -1;
    let depth = 0;
    for (let row = caret.line, seen = 0; row >= 0 && row < lines.length; row += step, seen += 1) {
      if (seen >= maxLines) return { at, partner: null, limited: true };
      const text = lines[row];
      let i = row === caret.line ? column : step === 1 ? 0 : text.length - 1;
      for (; i >= 0 && i < text.length; i += step) {
        const c = text[i];
        if ((c !== pair[0] && c !== pair[1]) || !isCode(row, i)) continue;
        depth += (c === pair[0] ? 1 : -1) * step;
        if (depth === 0) return { at, partner: { line: row, column: i }, limited: false };
      }
    }
    return { at, partner: null, limited: false };
  }
  return null;
}
