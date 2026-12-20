// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { memoryStorage } from "../repos/persist";
import {
  createTerminalExplorerSidebarStore,
  EXPLORER_SIDEBAR_STORAGE_KEY,
  TERMINAL_EXPLORER_WIDTH_MAX,
} from "./explorerSidebar";

describe("terminal explorer sidebar store gestures", () => {
  it("toggles open and closed, saving each change", () => {
    const storage = memoryStorage({});
    const store = createTerminalExplorerSidebarStore(storage);
    const startOpen = get(store).open;
    store.toggle();
    expect(get(store).open).toBe(!startOpen);
    expect(JSON.parse(storage.getItem(EXPLORER_SIDEBAR_STORAGE_KEY) ?? "{}").open).toBe(!startOpen);
    store.toggle();
    expect(get(store).open).toBe(startOpen);
    expect(JSON.parse(storage.getItem(EXPLORER_SIDEBAR_STORAGE_KEY) ?? "{}").open).toBe(startOpen);
  });

  it("resizes live without saving, and saves only the width the drag ends on", () => {
    const storage = memoryStorage({});
    const store = createTerminalExplorerSidebarStore(storage);
    store.setWidthLive(10_000);
    expect(get(store).width).toBe(TERMINAL_EXPLORER_WIDTH_MAX);
    expect(storage.getItem(EXPLORER_SIDEBAR_STORAGE_KEY)).toBeNull();
    store.setWidth(get(store).width);
    expect(JSON.parse(storage.getItem(EXPLORER_SIDEBAR_STORAGE_KEY) ?? "{}").width).toBe(TERMINAL_EXPLORER_WIDTH_MAX);
  });
});
