// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The rename and close prompts for a repository tab group.
 *
 * Shared by the group header in RepoTabBar (F2, Delete, middle click) and the
 * lazily loaded group menu, so neither entry point can lose them when the
 * other moves.
 */

import { askConfirm, askText } from "../stores/modalStore";
import { repoStore } from "../stores/repoStore";

export async function promptRenameGroup(group: string): Promise<void> {
  const next = await askText({
    title: `Rename group "${group}"`,
    message: "Enter a new name for this tab group:",
    placeholder: group,
    initialValue: group,
    confirmLabel: "Rename",
  });
  if (next !== null) repoStore.renameGroup(group, next);
}

export async function confirmCloseGroup(group: string, count: number): Promise<void> {
  const confirmed = await askConfirm({
    title: `Close group "${group}"`,
    message: `Close all ${count} repository ${count === 1 ? "tab" : "tabs"} in "${group}"?`,
    confirmLabel: "Close group tabs",
    destructive: true,
  });
  if (confirmed) repoStore.closeGroup(group);
}
