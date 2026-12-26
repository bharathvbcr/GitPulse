// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

const MAX_PAGE_NODES = 2_000;

/**
 * The page count of a PDF, when it is written in plain bytes; null otherwise.
 *
 * This reads no PDF: most modern files keep the page tree in a compressed
 * stream, and a wrong count is worse than none. A linearized file states its
 * count up front. Otherwise the root page tree is the one without a parent, and
 * an edited file appends a new one, so the last wins.
 */
export function pdfPageCount(bytes: Uint8Array): number | null {
  if (bytes.length < 5) return null;
  const text = new TextDecoder("latin1").decode(bytes);
  if (!text.slice(0, 1024).includes("%PDF-")) return null;
  const incremental = text.indexOf("%%EOF") !== text.lastIndexOf("%%EOF");

  let count: number | null = null;
  let examined = 0;
  for (const match of text.matchAll(/\/Type\s*\/Pages\b/g)) {
    // Bounded, so a file made of nothing but these marks stays cheap.
    if ((examined += 1) > MAX_PAGE_NODES) return null;
    // Only this object's own dictionary.
    const before = text.slice(Math.max(0, match.index - 65_536), match.index);
    const after = text.slice(match.index, match.index + 65_536);
    const end = after.indexOf("endobj");
    const object = before.slice(before.lastIndexOf(" obj") + 1) + (end === -1 ? after : after.slice(0, end));
    if (/\/Parent\b/.test(object)) continue;
    const pages = /\/Count\s+(\d{1,9})\b(?!\s+\d+\s+R)/.exec(object);
    if (pages) count = Number(pages[1]);
  }
  if (count !== null) return count;

  // A linearized file already has two %%EOF marks; a third means it was edited since.
  const linear = /\/Linearized\b[^>]{0,400}?\/N\s+(\d{1,9})\b/.exec(text.slice(0, 2048));
  if (linear && (!incremental || text.split("%%EOF").length <= 3)) return Number(linear[1]);
  return null;
}
