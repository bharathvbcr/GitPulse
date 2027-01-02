#!/usr/bin/env bun
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// Build-time generator for scripts/fixtures/hidden-codepoints.json, the one
// table of which code points the notification text cleaner drops or turns into
// a space. Rust (src-tauri/src/alerts/text.rs, include_str!) and the renderer
// (src/lib/terminal/sessionActivity.ts, a JSON import) both read that file, so
// the two cleaners cannot disagree and are pinned to one Unicode version.
//
//   drop  = \p{Cf} | \p{Co}                 invisible, reordering or private use
//   space = (\p{Cc} | \s) minus drop        separators: become one space
//
// Two more ranges serve the check of text somebody else wrote before it goes
// into a file (Rust `alerts::text::first_unseen`, src/lib/text/unseenCharacters.ts):
//
//   ignorable   = \p{Default_Ignorable_Code_Point} minus drop   shown as nothing
//   pictographic = \p{Extended_Pictographic}                    emoji a joiner may join
//
// `bun scripts/hidden-codepoints.mjs` rewrites the file; `--check` exits 1 when
// the committed file differs from what this runtime's regular expressions yield.
// The vitest drift test (scripts/hidden-codepoints.test.ts) runs the same check,
// so a Unicode update fails loudly and is fixed by regenerating. A runtime older
// than the table cannot make it: both modes refuse there and leave the file alone.

import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

export const TABLE_PATH = fileURLToPath(new URL("./fixtures/hidden-codepoints.json", import.meta.url));

const DROP = /^[\p{Cf}\p{Co}]$/u;
const SEPARATOR = /^[\p{Cc}\s]$/u;
const IGNORABLE = /^\p{Default_Ignorable_Code_Point}$/u;
const PICTOGRAPHIC = /^\p{Extended_Pictographic}$/u;

/**
 * Inclusive `[lo, hi]` ranges of the code points `matches` accepts.
 * @param {(ch: string) => boolean} matches
 * @returns {number[][]}
 */
function ranges(matches) {
  const out = [];
  for (let cp = 0; cp <= 0x10ffff; cp += 1) {
    if (cp >= 0xd800 && cp <= 0xdfff) continue; // surrogates are not scalar values
    if (!matches(String.fromCodePoint(cp))) continue;
    const last = out[out.length - 1];
    if (last && last[1] === cp - 1) last[1] = cp;
    else out.push([cp, cp]);
  }
  return out;
}

/**
 * The Unicode version of this runtime's regular expressions.
 * `process.versions.unicode` names ICU's, and Bun's engine compiles its own
 * property tables, which can trail it: Bun 1.5.0 reports 18.0 and matches as
 * 17.0. Unicode 18.0 took U+1F1AE out of Extended_Pictographic, so an engine
 * that still matches it is older than 18.0 whatever ICU says.
 */
export function regexUnicode() {
  const reported = String(process.versions.unicode);
  return Number(reported) >= 18 && PICTOGRAPHIC.test("\u{1F1AE}") ? "17.0" : reported;
}

export function generate() {
  return {
    unicode: regexUnicode(),
    drop: ranges((ch) => DROP.test(ch)),
    space: ranges((ch) => SEPARATOR.test(ch) && !DROP.test(ch)),
    ignorable: ranges((ch) => IGNORABLE.test(ch) && !DROP.test(ch)),
    pictographic: ranges((ch) => PICTOGRAPHIC.test(ch)),
  };
}

/** @param {{ unicode: string, drop: number[][], space: number[][], ignorable: number[][], pictographic: number[][] }} table */
export function render(table) {
  return `${JSON.stringify(table)}\n`;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const committed = JSON.parse(readFileSync(TABLE_PATH, "utf8"));
  if (Number(regexUnicode()) < Number(committed.unicode)) {
    console.error(`cannot run: the committed table is Unicode ${committed.unicode} and this runtime matches as ${regexUnicode()}; use a newer Bun`);
    process.exit(2);
  }
  const fresh = render(generate());
  if (process.argv.includes("--check")) {
    if (readFileSync(TABLE_PATH, "utf8") !== fresh) {
      console.error("scripts/fixtures/hidden-codepoints.json is stale for this runtime's Unicode data; run: bun scripts/hidden-codepoints.mjs");
      process.exit(1);
    }
  } else {
    writeFileSync(TABLE_PATH, fresh);
  }
}
