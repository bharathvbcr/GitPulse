import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

interface MockRepoState {
  currentPath: string | null;
  openTabs: Array<{ id: string; path: string; name: string }>;
}

const hoisted = vi.hoisted(() => {
  let state: MockRepoState = { currentPath: null, openTabs: [] };
  const subscribers = new Set<(value: MockRepoState) => void>();
  return {
    openRepo: vi.fn<(repoPath: string) => Promise<void>>(),
    mockRepoStore: {
      subscribe(run: (value: MockRepoState) => void) {
        run(state);
        subscribers.add(run);
        return () => {
          subscribers.delete(run);
        };
      },
      set(next: MockRepoState) {
        state = next;
        for (const fn of subscribers) fn(state);
      },
    },
  };
});

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    subscribe: hoisted.mockRepoStore.subscribe,
    openRepo: hoisted.openRepo,
  },
}));

const mockRepoState = hoisted.mockRepoStore;

import { render } from "svelte/server";
import PopoutShell from "./PopoutShell.svelte";

// Note: Vitest runs in `node` using `svelte/server` (which strips `onMount`),
// so live `onMount` `repoStore.openRepo` boot + same-repo/missing-repo guard
// behavior is verified end-to-end in `harness/popoutChecks.ts`.
describe("PopoutShell", () => {
  beforeEach(() => {
    hoisted.openRepo.mockReset();
    hoisted.openRepo.mockResolvedValue(undefined);
    mockRepoState.set({ currentPath: null, openTabs: [] });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("renders nothing when the popout query is absent or invalid", () => {
    vi.stubGlobal("window", { location: { search: "" } });
    const empty = render(PopoutShell);
    expect(empty.body).not.toContain('data-testid="popout-header"');
    expect(empty.body).not.toContain("<main");

    vi.stubGlobal("window", { location: { search: "?popout=invalid&repo=/work/app" } });
    const invalid = render(PopoutShell);
    expect(invalid.body).not.toContain('data-testid="popout-header"');
    expect(invalid.body).not.toContain("<main");
  });

  it("renders the drag-region banner, repo path, and LazyView for Detached Diff", () => {
    vi.stubGlobal("window", { location: { search: "?popout=diff&repo=%2Fwork%2Falpha" } });
    const { body } = render(PopoutShell);

    const header = body.match(/<div[^>]*data-testid="popout-header"[^>]*>/)?.[0] ?? "";
    expect(header).toContain('role="banner"');
    expect(header).toContain("data-tauri-drag-region");
    expect(body).toContain("Detached Diff");
    expect(body).toContain("/work/alpha");
    expect(body).toContain('aria-label="Loading Detached Diff"');
    expect(body).not.toContain('aria-label="Loading Detached Terminal"');
  });

  it("renders Detached Terminal and falls back to repoStore.currentPath when repo query is absent", () => {
    mockRepoState.set({
      currentPath: "/work/fallback-repo",
      openTabs: [{ id: "tab-1", path: "/work/fallback-repo", name: "fallback-repo" }],
    });
    vi.stubGlobal("window", { location: { search: "?popout=terminal" } });
    const { body } = render(PopoutShell);

    const header = body.match(/<div[^>]*data-testid="popout-header"[^>]*>/)?.[0] ?? "";
    expect(header).toContain('role="banner"');
    expect(header).toContain("data-tauri-drag-region");
    expect(body).toContain("Detached Terminal");
    expect(body).toContain("/work/fallback-repo");
    expect(body).toContain('aria-label="Loading Detached Terminal"');
    expect(body).not.toContain('aria-label="Loading Detached Diff"');
  });

  it("prefers explicit repo query over repoStore.currentPath in the header", () => {
    mockRepoState.set({
      currentPath: "/work/fallback-repo",
      openTabs: [{ id: "tab-1", path: "/work/fallback-repo", name: "fallback-repo" }],
    });
    vi.stubGlobal("window", { location: { search: "?popout=terminal&repo=%2Fwork%2Fexplicit" } });
    const { body } = render(PopoutShell);

    expect(body).toContain("/work/explicit");
    expect(body).not.toContain("/work/fallback-repo");
  });
});
