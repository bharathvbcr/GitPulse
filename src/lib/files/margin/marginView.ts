// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What the margin and the overview need to know of the code pane they stand beside. */
export interface MarginView {
  /** Rows shown: lines, less any that are folded away. */
  rows: number;
  /** The rows near the window, end-exclusive; marks outside them are not drawn. */
  first: number;
  last: number;
  scrollTop: number;
  /** Height of the window in pixels. */
  height: number;
  /** Pixels from the top of the scrolled text to a row; `rows` answers with its end. */
  rowTop: (row: number) => number;
  /** The window in rows, with fractions, for the overview. */
  topRow: number;
  rowsInView: number;
  scrollToRow: (row: number) => void;
  scrollBy: (pixels: number) => void;
}
