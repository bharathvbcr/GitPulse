// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * `createCarryIndex` for a file being typed in.
 *
 * Every keystroke is a new list of lines, and a fresh index would tokenize from
 * the top of the file to the window each time. What a line starts inside
 * depends only on the lines above it, so everything above the first changed
 * line is kept.
 */

import { tokenizeLineWithCarry, type LineCarry, type SupportedLanguage } from "../syntaxHighlight";

export interface IncrementalCarry {
  /** Adopts `lines` and answers what a line starts inside. */
  update(lines: readonly string[], language: SupportedLanguage): (index: number) => LineCarry;
}

export function createIncrementalCarry(tokenize = tokenizeLineWithCarry): IncrementalCarry {
  let lines: readonly string[] = [];
  let language: SupportedLanguage | null = null;
  // carries[n] is the state line n starts in, known for every n up to its length.
  let carries: LineCarry[] = [null];

  return {
    update(next, nextLanguage) {
      if (nextLanguage !== language) carries = [null];
      else {
        const known = Math.min(carries.length - 1, lines.length, next.length);
        let same = 0;
        while (same < known && lines[same] === next[same]) same += 1;
        carries = carries.slice(0, same + 1);
      }
      lines = next;
      language = nextLanguage;
      const mine = carries;
      return (index) => {
        const target = Math.min(Math.max(0, index), next.length);
        while (mine.length <= target) {
          const line = mine.length - 1;
          mine.push(tokenize(next[line], nextLanguage, mine[line]).carry);
        }
        return mine[target];
      };
    },
  };
}
