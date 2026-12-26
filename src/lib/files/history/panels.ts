// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable } from "svelte/store";

/**
 * Which editor groups have their History panel open. Outside the components,
 * so going to the History page and back finds the panel as it was left.
 */
const open = writable<ReadonlySet<string>>(new Set());

export const historyPanels = { subscribe: open.subscribe };

export function setHistoryPanel(groupId: string, shown: boolean): void {
  open.update((ids) => {
    if (ids.has(groupId) === shown) return ids;
    const next = new Set(ids);
    if (shown) next.add(groupId);
    else next.delete(groupId);
    return next;
  });
}

/** Group ids are reused, so a closed group must not leave its panel to the next one. */
export function keepHistoryPanels(groupIds: readonly string[]): void {
  open.update((ids) => {
    const next = [...ids].filter((id) => groupIds.includes(id));
    return next.length === ids.size ? ids : new Set(next);
  });
}
