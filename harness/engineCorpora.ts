// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Deterministic terminal output for the engine benches, in 64 KiB messages as the PTY reader sends it. */
import { line, rng } from "./scrollScript";

export const MESSAGE_BYTES = 64 * 1024;
export type Corpus = "plain" | "sgr" | "tui" | "unicode";
export const CORPORA: readonly Corpus[] = ["plain", "sgr", "tui", "unicode"];

const WORDS = "error warning build crate module function return value test passed failed src lib main index".split(" ");

function text(corpus: Corpus, bytes: number, cols: number, rows: number): string {
  const next = rng(41);
  const out: string[] = [];
  let size = 0;
  for (let i = 0; size < bytes; i += 1) {
    let piece = "";
    if (corpus === "plain") {
      const width = 20 + Math.floor(next() * (cols - 24));
      while (piece.length < width) piece += `${WORDS[Math.floor(next() * WORDS.length)]} `;
      piece = `${piece.slice(0, width)}\r\n`;
    } else if (corpus === "sgr") {
      piece = line(next, i);
    } else if (corpus === "tui") {
      // One full-screen repaint of a TUI: home, then every row addressed, coloured and erased to its end.
      piece = "\x1b[H";
      for (let r = 1; r <= rows; r += 1) {
        const width = Math.floor(next() * (cols - 30));
        piece += `\x1b[${r};1H\x1b[38;5;${Math.floor(next() * 256)}m│\x1b[0m \x1b[1m${WORDS[r % WORDS.length]}\x1b[22m ${"x".repeat(width)}\x1b[48;2;30;40;${r}m ${i} \x1b[0m\x1b[K`;
      }
    } else {
      piece = `終端の出力 ${i} 日本語テキスト é́ 한국어 🚀 ${WORDS[i % WORDS.length]} ─┼─ ✓ résumé naïve\r\n`;
    }
    out.push(piece);
    size += piece.length;
  }
  return out.join("");
}

export function messages(corpus: Corpus, bytes: number, cols: number, rows: number): Uint8Array[] {
  const all = new TextEncoder().encode(text(corpus, bytes, cols, rows));
  const out: Uint8Array[] = [];
  for (let at = 0; at < all.length; at += MESSAGE_BYTES) out.push(all.slice(at, at + MESSAGE_BYTES));
  return out;
}
