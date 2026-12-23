// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The defaults the app runs with: the refusal notice, the graph store, and the commit form's setters. */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { createViewNavigation, type ViewNavigationDeps } from "./viewNavigation";
import { graphStore } from "../stores/graphStore";
import { toastStore } from "../stores/toastStore";
import { historySelectionLabel } from "../views/historyList";
import type { RepoSession } from "./storeTypes";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => ({ text: "", truncated: false })) }));
vi.mock("../stores/graphStore", () => ({ graphStore: { selectCommitById: vi.fn(), reloadDetailsForParent: vi.fn() } }));
vi.mock("../stores/toastStore", () => ({ toastStore: { action: vi.fn(), error: vi.fn(), info: vi.fn() } }));

function setup(session: Partial<RepoSession> | null, disabled: string[] = []) {
  const patches: unknown[] = [];
  const current = session ? ({ id: "s1", generation: 1, path: "/r", viewSections: {}, activeTab: "work", ...session } as unknown as RepoSession) : null;
  const nav = createViewNavigation({
    invoke: vi.fn().mockResolvedValue({ text: "", truncated: false }) as never,
    options: { caseInsensitive: false },
    activeSession: () => current ?? undefined,
    applyToSession: (_id, _generation, patch) => {
      patches.push(typeof patch === "function" ? patch(current!) : patch);
      return true;
    },
    getOpenEpoch: () => 0,
    bumpOpenEpoch: () => 1,
    openRepo: vi.fn() as never,
    flushPersist: vi.fn(),
    disabledFeatures: () => disabled,
  } satisfies ViewNavigationDeps);
  return { nav, patches };
}

beforeEach(() => { vi.clearAllMocks(); vi.unstubAllGlobals(); });

describe("view navigation defaults", () => {
  it("says which destination is off and offers the Features settings", () => {
    const dispatch = vi.fn();
    vi.stubGlobal("window", { dispatchEvent: dispatch });
    const { nav, patches } = setup({}, ["view:history"]);
    nav.setActiveTab("history");
    expect(patches).toEqual([]);
    expect(toastStore.action).toHaveBeenCalledWith("History is turned off in Settings → Features.", "Open Features settings", expect.any(Function));
    vi.mocked(toastStore.action).mock.calls[0]![2]();
    const event = dispatch.mock.calls[0]![0] as CustomEvent;
    expect(event.type).toBe("waylode:open-settings");
    expect(event.detail).toEqual({ section: "features" });
    vi.unstubAllGlobals();
  });

  it("selects a history commit through the graph store, keeping its label", () => {
    const { nav } = setup({});
    nav.selectHistoryCommit("");
    expect(graphStore.selectCommitById).not.toHaveBeenCalled();
    nav.selectHistoryCommit("abc", { summary: "Suspect #1", pin: true, label: "HEAD@{3}" });
    expect(graphStore.selectCommitById).toHaveBeenCalledWith("abc", { summary: "Suspect #1", pin: true });
    expect(get(historySelectionLabel)).toEqual({ commitId: "abc", label: "HEAD@{3}" });
    nav.selectHistoryCommit("def");
    expect(get(historySelectionLabel)).toBeNull();
  });

  it("reloads a merge commit's details against the chosen parent, once per change", () => {
    const { nav } = setup({ selectionKind: "commit", selectedCommitId: "abc", selectedCommitParentIndex: null, selectedFilePath: null });
    // Parent 1 is what is already shown.
    nav.setCommitParentIndex(1);
    expect(graphStore.reloadDetailsForParent).not.toHaveBeenCalled();
    nav.setCommitParentIndex(2);
    expect(graphStore.reloadDetailsForParent).toHaveBeenCalledWith("abc", 2, "/r");
  });

  it("keeps a commit target and amending exclusive, and stores the chosen session", () => {
    const { nav, patches } = setup({});
    const target = { branch: "main" } as never;
    nav.setCommitTarget(target);
    nav.setCommitTarget(null);
    const chosen = { id: "session" } as never;
    nav.setSelectedCommitSession(chosen);
    expect(patches).toEqual([{ commitTarget: target, isAmending: false }, { commitTarget: null }, { selectedCommitSession: chosen }]);
  });

  it("changes nothing with no open session", () => {
    const { nav, patches } = setup(null);
    nav.setCommitTarget(null);
    nav.setSelectedCommitSession({} as never);
    expect(patches).toEqual([]);
  });
});
