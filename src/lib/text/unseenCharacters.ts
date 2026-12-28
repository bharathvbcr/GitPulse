// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Characters in text somebody else wrote that a reader cannot see, or that
 * change how the text around them reads.
 *
 * That is every control character but the tab, the line and paragraph
 * separators, format and private use characters, and the others that show as
 * nothing. Emoji need some of them, so these pass, and only here:
 * - a variation selector or a skin tone right after an emoji;
 * - a zero-width joiner between two emoji, as in a family;
 * - the selector inside a keycap: a digit, `#` or `*`, then U+FE0F U+20E3.
 *
 * The same characters anywhere else do not pass. Persian and Indic words, the
 * flags of England, Scotland and Wales, and Han variants can hold them for good
 * reason, but no short rule tells those from text made to mislead, so a person
 * has to type them in.
 *
 * Rust's `alerts::text::first_unseen` applies the same rule before a file is
 * written, and `scripts/fixtures/unseen-cases.json` tests both.
 */

import { codePointRanges } from "./codePointRanges";

const EMOJI = `[${codePointRanges("pictographic")}][\\ufe0e\\ufe0f\\u{1f3fb}-\\u{1f3ff}]?`;
const PASSES = `${EMOJI}(?:\\u200d${EMOJI})*|[0-9#*]\\ufe0f\\u20e3`;
const UNSEEN = `(?!\\t)[\\p{Cc}\\u2028\\u2029${codePointRanges("drop")}${codePointRanges("ignorable")}]`;
const SCAN = new RegExp(`${PASSES}|(?<unseen>${UNSEEN})`, "gu");

export interface TextPart {
  readonly text: string;
  /** `text` is one unseen character, written out as `\u{202e}`. */
  readonly unseen: boolean;
}

const hex = (char: string) => char.codePointAt(0)!.toString(16);

function unseenIn(line: string): { char: string; at: number }[] {
  return [...line.matchAll(SCAN)].flatMap((match) =>
    match.groups?.unseen === undefined ? [] : [{ char: match[0], at: match.index }],
  );
}

/** The different unseen characters of `lines`, as `U+202E`, in the order they come. */
export function unseenCharacters(lines: readonly string[]): string[] {
  const names = lines.flatMap((line) => unseenIn(line).map(({ char }) => `U+${hex(char).toUpperCase().padStart(4, "0")}`));
  return [...new Set(names)];
}

/** `line` in parts, each unseen character written out in a part of its own. */
export function withUnseenWrittenOut(line: string): TextPart[] {
  const parts: TextPart[] = [];
  let from = 0;
  for (const { char, at } of unseenIn(line)) {
    if (at > from) parts.push({ text: line.slice(from, at), unseen: false });
    parts.push({ text: `\\u{${hex(char)}}`, unseen: true });
    from = at + char.length;
  }
  if (from < line.length) parts.push({ text: line.slice(from), unseen: false });
  return parts;
}

/** `text`, of any number of lines, to draw with its unseen characters written out. */
export function writtenOut(text: string): string {
  const inLine = (line: string) => withUnseenWrittenOut(line).map((part) => part.text).join("");
  return text.split("\n").map(inLine).join("\n");
}

/** One line for the reader about the unseen characters of `texts`, or null when there are none. */
export function unseenNotice(texts: readonly string[]): string | null {
  const found = unseenCharacters(texts.flatMap((text) => text.split("\n")));
  if (found.length === 0) return null;
  const named = found.slice(0, 3).join(", ") + (found.length > 3 ? ` and ${found.length - 3} more` : "");
  return `This text contains characters that can't be seen or that change how it reads (${named}). They are written out as codes, such as \\u{202e}.`;
}

/** Line endings are the file's own, so a line of a diff is taken without its carriage return. */
export const withoutLineEnd = (line: string) => line.replace(/\r$/, "");
