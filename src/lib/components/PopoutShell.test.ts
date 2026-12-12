import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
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

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "PopoutShell.svelte"), "utf8");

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

  it("renders Detached Terminal, falls back to repoStore.currentPath, and wires LazyView props", () => {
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

    // Pin the LazyView loaders and terminal props contract so refactors cannot drop them.
    expect(source).toContain('const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte")');
    expect(source).toContain('const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte")');
    expect(source).toContain("repoPath: target.repoPath ?? $repoStore.currentPath");
    expect(source).toContain("visible: true");
    expect(source).toContain("checkouts: $repoStore.openTabs");
  });

  it("boots the requested repository in onMount only when it differs from currentPath", () => {
    // Svelte 5's server compiler strips `onMount`; live execution of the mount
    // hook is verified in `harness/popoutChecks.ts`, and its exact guard is
    // pinned here so a refactor cannot drop or widen the openRepo call.
    const mountIdx = source.indexOf("onMount(() => {");
    expect(mountIdx).toBeGreaterThan(-1);
    const mountBlock = source.slice(mountIdx, source.indexOf("});", mountIdx) + 3);
    expect(mountBlock).toContain("const repoPath = target?.repoPath;");
    expect(mountBlock).toContain("if (repoPath && $repoStore.currentPath !== repoPath)");
    expect(mountBlock).toContain("void repoStore.openRepo(repoPath);");
  });
});
