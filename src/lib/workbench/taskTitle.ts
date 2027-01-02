// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A task's title for a list, a tab or a message: one line, bounded, never empty.
 *
 * Its own module because the title bar's task tabs need it at startup, while
 * taskDelete.ts, where it used to live, brings the delete and reorder code.
 */
export function displayTitle(title: unknown, cap = 80): string {
  if (typeof title !== "string") return "(untitled)";
  const cleaned = title.replace(/[\u0000-\u001F\u007F]/g, " ").replace(/\s+/g, " ").trim();
  if (!cleaned) return "(untitled)";
  if (!Number.isFinite(cap) || cap < 8) return cleaned.slice(0, 8);
  return cleaned.length > cap ? `${cleaned.slice(0, cap - 1)}…` : cleaned;
}
