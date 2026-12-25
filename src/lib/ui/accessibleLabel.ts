// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { plural } from "../format";

/**
 * The accessible name of an icon button that draws a count: "Inbox, 3 unread
 * notifications". An `aria-label` replaces the button's content, so a badge
 * drawn inside it is otherwise never read out. The name comes first and is
 * unchanged, so "click Inbox" still finds it by voice.
 */
export function badgedIconLabel(label: string, count: number, singular: string): string {
  return count > 0 ? `${label}, ${plural(count, singular)}` : label;
}
