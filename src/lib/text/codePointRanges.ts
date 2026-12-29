// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The code point table `scripts/hidden-codepoints.mjs` generates, for regular
 * expressions. Rust's `alerts::text` reads the same file, so both sides are
 * pinned to one Unicode version, which the running engine's `\p{…}` classes
 * are not.
 */

import table from "../../../scripts/fixtures/hidden-codepoints.json";

/** The ranges of one class of the table, to go between `[` and `]` with the `u` flag. */
export function codePointRanges(name: "drop" | "space" | "ignorable" | "pictographic"): string {
  const at = (cp: number) => `\\u{${cp.toString(16)}}`;
  return (table[name] as Array<[number, number]>).map(([lo, hi]) => (lo === hi ? at(lo) : `${at(lo)}-${at(hi)}`)).join("");
}
