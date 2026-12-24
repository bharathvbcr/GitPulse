// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { composeMaviThread } from "./navigate";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { maviStore } from "./store.svelte";

vi.mock("../stores/interfaceStore", () => ({ interfaceStore: { setGlobalSurface: vi.fn() } }));
vi.mock("../stores/repoStore", () => ({ repoStore: { setActiveTab: vi.fn() } }));
vi.mock("./store.svelte", () => ({ maviStore: { requestCompose: vi.fn(), records: [] } }));

beforeEach(() => { vi.clearAllMocks(); });

describe("composeMaviThread", () => {
  it("shows the Mavi page of the repository and seeds the new-thread form", () => {
    composeMaviThread("@src/a.ts ", { newWorktree: true });
    expect(interfaceStore.setGlobalSurface).toHaveBeenCalledWith("repository");
    expect(repoStore.setActiveTab).toHaveBeenCalledWith("mavi");
    expect(maviStore.requestCompose).toHaveBeenCalledWith("@src/a.ts ", { newWorktree: true });
    composeMaviThread();
    expect(maviStore.requestCompose).toHaveBeenLastCalledWith("", {});
  });
});
