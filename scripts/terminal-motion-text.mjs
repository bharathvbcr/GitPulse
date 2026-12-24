// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Fills a terminal with lines no two of which look alike, for
 * scripts/terminal-motion-bench.swift, then waits.
 *
 *   node scripts/terminal-motion-text.mjs [lines] [lines a second to go on printing]
 */
const [lines = "4000", rate = "0"] = process.argv.slice(2);
let seed = 7;
const next = () => (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0) / 2 ** 32;
const line = (/** @type {number} */ i) => {
  let text = String(i).padStart(6, "0");
  while (text.length < 78) {
    const word = "#".repeat(1 + Math.floor(next() * 9));
    text += ` \x1b[${31 + Math.floor(next() * 7)}m${next() < 0.4 ? " ".repeat(word.length) : word}\x1b[0m`;
    if (text.replace(/\x1b\[\d+m/g, "").length > 78) break;
  }
  return `${text}\r\n`;
};
let at = 0;
let out = "\x1b[?25l";
for (; at < Number(lines); at += 1) out += line(at);
process.stdout.write(out);
if (Number(rate) > 0) setInterval(() => { process.stdout.write(line(at)); at += 1; }, 1000 / Number(rate));
else setInterval(() => {}, 60_000);
