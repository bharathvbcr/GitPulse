// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { WorktreeInfo } from "../branches/types";

/** A worktree row's hover text: path, then branch and change count, then the scan's note. */
export function worktreeRowTitle(
  wt: Pick<WorktreeInfo, "path" | "branch" | "dirty_files" | "scan_note">,
): string {
  const changes = wt.dirty_files === null ? (wt.scan_note ?? "not scanned") : `${wt.dirty_files} change(s)`;
  const lines = [wt.path, `${wt.branch ?? "detached"} · ${changes}`];
  if (wt.dirty_files !== null && wt.scan_note) lines.push(wt.scan_note);
  return lines.join("\n");
}
