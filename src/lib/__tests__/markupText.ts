// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** `html` without what lies between each `open` and the next `close`; what is never closed goes to the end. */
function without(html: string, open: string, close: string): string {
  let kept = "";
  let from = 0;
  for (;;) {
    const start = html.indexOf(open, from);
    if (start < 0) return kept + html.slice(from);
    kept += html.slice(from, start);
    const end = html.indexOf(close, start + open.length);
    if (end < 0) return kept;
    from = end + close.length;
  }
}

/**
 * Rendered markup without its comments: Svelte leaves markers around blocks,
 * which split text that reads as one line. For assertions, not for sanitizing.
 */
export const withoutComments = (html: string): string => without(html, "<!--", "-->");

/** The text of rendered markup, still escaped. For assertions, not for sanitizing. */
export const textOf = (html: string): string => without(withoutComments(html), "<", ">");
