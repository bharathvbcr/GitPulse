// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The group actions reachable both from the group context menu
 * (RepoTabBarMenus, a lazily loaded chunk) and from the group header's own
 * keys (F2, Delete, middle-click in RepoTabBar, which must work before that
 * chunk has ever loaded). One copy here so the two cannot drift.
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
  if (next !== null) {
    repoStore.renameGroup(group, next);
  }
}

export async function confirmCloseGroup(group: string, count: number): Promise<void> {
  const confirmed = await askConfirm({
    title: `Close group "${group}"`,
    message: `Close all ${count} repository ${count === 1 ? "tab" : "tabs"} in "${group}"?`,
    confirmLabel: "Close group tabs",
    destructive: true,
  });
  if (confirmed) {
    repoStore.closeGroup(group);
  }
}
