// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Replace, over the matches `text/lineSearch.ts` finds. Finding stays there:
 * the pattern refusals, the zero-length guard and the deadline are its, so what
 * is replaced is exactly what the find bar counted.
 */

import { buildMatcher, findMatches, type LineMatch, type SearchOptions } from "../../text/lineSearch";
import { composeChanges, lineOffsets, type EditorState, type TextChange, type TextEdit } from "./textEdit";

/** Most replacements one Replace all makes; the caller says when it was reached. */
export const MAX_REPLACEMENTS = 100_000;
export const REPLACE_MAX_MILLIS = 2_000;

/** `$1`, `$<name>`, `$&`, `$$`, and `\n` `\t` `\\`, as VS Code's replace box reads them. */
export function expandTemplate(template: string, match: RegExpExecArray): string {
  return template.replace(/\\([nt\\])|\$(?:(\$)|(&)|(\d{1,2})|<([^>]*)>)/g, (whole, escape, dollar, all, digits, name) => {
    if (escape) return escape === "n" ? "\n" : escape === "t" ? "\t" : "\\";
    if (dollar) return "$";
    if (all) return match[0];
    if (digits !== undefined) {
      const index = Number(digits);
      if (index > 0 && index < match.length) return match[index] ?? "";
      // `$10` with one group is group 1 and a zero, as in String.replace.
      const first = Number(digits[0]);
      if (digits.length === 2 && first > 0 && first < match.length) return (match[first] ?? "") + digits[1];
      return whole;
    }
    return match.groups ? (match.groups[name] ?? "") : whole;
  });
}

function replacementFor(line: string, match: LineMatch, matcher: RegExp, template: string, regex: boolean): string {
  if (!regex) return template;
  matcher.lastIndex = match.colStart;
  const found = matcher.exec(line);
  return found && found.index === match.colStart ? expandTemplate(template, found) : template;
}

/** Replaces one match and leaves the caret after it. Null when it is no longer there. */
export function replaceMatch(
  text: string,
  lines: readonly string[],
  match: LineMatch,
  query: string,
  template: string,
  options: SearchOptions,
): TextEdit | null {
  const matcher = buildMatcher(query, options);
  const line = lines[match.lineIndex];
  if (!matcher || line === undefined) return null;
  let from = match.colStart;
  for (let i = 0; i < match.lineIndex; i += 1) from += lines[i].length + 1;
  const to = from + match.length;
  if (text.slice(from, to) !== line.slice(match.colStart, match.colStart + match.length)) return null;
  const insert = replacementFor(line, match, matcher, template, !!options.regex);
  const caret = from + insert.length;
  return { from, to, insert, selectionStart: caret, selectionEnd: caret };
}

export interface ReplaceAllResult {
  edit: TextEdit | null;
  count: number;
  /** A bound stopped the search, so matches may remain. */
  truncated: boolean;
}

export function replaceAll(
  state: EditorState,
  query: string,
  template: string,
  options: SearchOptions,
): ReplaceAllResult {
  const lines = state.text.split("\n");
  const matcher = buildMatcher(query, options);
  if (!matcher) return { edit: null, count: 0, truncated: false };
  const found = findMatches(lines, query, { maxMatches: MAX_REPLACEMENTS, maxMillis: REPLACE_MAX_MILLIS, ...options });
  const starts = lineOffsets(lines);
  const changes: TextChange[] = found.matches.map((match) => {
    const from = starts[match.lineIndex] + match.colStart;
    return {
      from,
      to: from + match.length,
      insert: replacementFor(lines[match.lineIndex], match, matcher, template, !!options.regex),
    };
  });
  return { edit: composeChanges(state, changes), count: changes.length, truncated: found.truncated };
}
