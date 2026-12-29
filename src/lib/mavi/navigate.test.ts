// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { composeMaviThread, continueMaviThread } from "./navigate";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { maviStore } from "./store.svelte";

vi.mock("../stores/interfaceStore", () => ({ interfaceStore: { setGlobalSurface: vi.fn() } }));
vi.mock("../stores/repoStore", () => ({ repoStore: { setActiveTab: vi.fn() } }));
vi.mock("./store.svelte", () => ({ maviStore: { requestCompose: vi.fn(), placeInDraft: vi.fn(), open: vi.fn(async () => {}), records: [] } }));

beforeEach(() => { vi.clearAllMocks(); });

describe("composeMaviThread", () => {
  it("shows the Manvi page of the repository and seeds the new-thread form", () => {
    composeMaviThread("@src/a.ts ", { newWorktree: true });
    expect(interfaceStore.setGlobalSurface).toHaveBeenCalledWith("repository");
    expect(repoStore.setActiveTab).toHaveBeenCalledWith("mavi");
    expect(maviStore.requestCompose).toHaveBeenCalledWith("@src/a.ts ", { newWorktree: true });
    composeMaviThread();
    expect(maviStore.requestCompose).toHaveBeenLastCalledWith("", {});
  });
});

describe("continueMaviThread", () => {
  it("puts the text in the thread's message box before opening it", () => {
    vi.mocked(maviStore.placeInDraft).mockReturnValue(true);
    const onSent = vi.fn();
    expect(continueMaviThread("t1", "review", { onSent })).toBe(true);
    expect(maviStore.placeInDraft).toHaveBeenCalledWith("t1", "review", onSent);
    expect(repoStore.setActiveTab).toHaveBeenCalledWith("mavi");
    expect(maviStore.open).toHaveBeenCalledWith("t1");
    expect(vi.mocked(maviStore.placeInDraft).mock.invocationCallOrder[0]).toBeLessThan(
      vi.mocked(repoStore.setActiveTab).mock.invocationCallOrder[0]!,
    );
  });

  it("goes nowhere when the thread is gone", () => {
    vi.mocked(maviStore.placeInDraft).mockReturnValue(false);
    expect(continueMaviThread("gone", "review")).toBe(false);
    expect(repoStore.setActiveTab).not.toHaveBeenCalled();
    expect(maviStore.open).not.toHaveBeenCalled();
  });
});
