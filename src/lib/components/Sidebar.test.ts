// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import type { RepoState } from "../stores/repoStore";
import Sidebar, { workingTreeSegments } from "./Sidebar.svelte";
import { functionBody } from "../stores/sourceScan";
import { slotRegistry } from "../ui/slotRegistry";
import { preloadMountForTests } from "./LazyMount.svelte";
import { loadSlotHost } from "./lazyLoaders";
import { summarizeStatuses, type StatusLike } from "../files/fileStatus";

const mockRepo = vi.hoisted(() => ({
  currentPath: null as string | null,
  currentBranch: null as string | null,
  isLoading: false,
  error: null as string | null,
  hasHydrated: false,
  statusUnavailableSince: null as number | null,
  statuses: [] as RepoState["statuses"],
  mutationActivity: {} as Record<string, string[]>,
}));

vi.mock("../stores/repoStore", async (importOriginal) => {
  const real = await importOriginal<typeof import("../stores/repoStore")>();
  const fieldStore = <T,>(read: () => T) => ({
    subscribe: (run: (value: T) => void) => {
      run(read());
      return () => {};
    },
  });
  const merge = (value: RepoState): RepoState => ({
    ...value,
    currentPath: mockRepo.currentPath,
    currentBranch: mockRepo.currentBranch,
    isLoading: mockRepo.isLoading,
    error: mockRepo.error,
    hasHydrated: mockRepo.hasHydrated,
    statusUnavailableSince: mockRepo.statusUnavailableSince,
    statuses: mockRepo.statuses,
  });
  const viewState = () => real.deriveRepoStatusViewState(merge({} as RepoState));
  return {
    ...real,
    currentRepoPath: fieldStore(() => mockRepo.currentPath),
    repoStatusViewState: fieldStore(viewState),
    repoStore: {
      ...real.repoStore,
      currentPath: fieldStore(() => mockRepo.currentPath),
      isLoading: fieldStore(() => mockRepo.isLoading),
      statusUnavailableSince: fieldStore(() => mockRepo.statusUnavailableSince),
      statuses: fieldStore(() => mockRepo.statuses),
      mutationActivity: fieldStore(() => mockRepo.mutationActivity),
      repoStatusViewState: fieldStore(viewState),
      subscribe: (run: (value: RepoState) => void) =>
        real.repoStore.subscribe((value) => run(merge(value))),
    },
  };
});

afterEach(() => {
  Object.assign(mockRepo, {
    currentPath: null,
    currentBranch: null,
    isLoading: false,
    error: null,
    hasHydrated: false,
    statusUnavailableSince: null,
    statuses: [],
    mutationActivity: {},
  });
});

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "Sidebar.svelte"),
  "utf8"
);

describe("Sidebar", () => {
  it("labels its icon-only controls for screen readers", () => {
    const { body } = render(Sidebar);
    // Gold standard (the view bar search field): every icon-only button carries an explicit
    // aria-label alongside its title.
    expect(body).toContain('aria-label="Collapse sidebar"');
    expect(body).toContain('aria-label="Float sidebar over the workspace"');
  });

  it("no longer carries its own Open button (decision D3)", () => {
    // Was: expect(body).toContain('aria-label="Open Repository"'). The title
    // bar's "Open" is the one place to open a repository (HEADER_SPEC §9 D3),
    // so the sidebar's icon was a third copy and is retired.
    const { body } = render(Sidebar);
    expect(body).not.toContain('aria-label="Open Repository"');
    expect(source).not.toContain("pickAndOpenRepo");
    expect(source).not.toContain("FolderOpen");
  });

  it("keeps the per-file stage/unstage affordances titled", () => {
    // File rows render from backend state (absent under SSR), so these are
    // asserted at source level like DiffViewer.test.ts does.
    expect(source).toContain('title="Unstage {f.path}"');
    expect(source).toContain('title="Stage {f.path}"');
  });
});

describe("Sidebar batch staging", () => {
  it("offers stage all and unstage all in the change-list headers", () => {
    expect(source).toContain("stageAll");
    expect(source).toContain("unstageAll");
    expect(source).toContain("stage all");
    expect(source).toContain("unstage all");
  });

  it("acts on the listed files only while a filter hides the others, and says so", () => {
    const stage = functionBody(source, "stageListed");
    expect(stage).toMatch(/isFiltering\s*\? await repoStore\.stageFiles\(filteredUnstaged\.map\(\(f\) => f\.path\)\)\s*: await repoStore\.stageAll\(\)/);
    const unstage = functionBody(source, "unstageListed");
    expect(unstage).toMatch(/isFiltering\s*\? await repoStore\.unstageFiles\(filteredStaged\.map\(\(f\) => f\.path\)\)\s*: await repoStore\.unstageAll\(\)/);
    // The labels name the same lists the actions take.
    expect(source).toContain('{isFiltering ? `stage ${filteredUnstaged.length} matching` : "stage all"}');
    expect(source).toContain('{isFiltering ? `unstage ${filteredStaged.length} matching` : "unstage all"}');
    expect(source).toContain("disabled={filteredUnstaged.length === 0}");
    expect(source).toContain("disabled={filteredStaged.length === 0}");
  });
});

describe("Sidebar resize shell", () => {
  it("renders an accessible vertical separator with live value metadata", () => {
    expect(source).toContain('role="separator"');
    expect(source).toContain('aria-orientation="vertical"');
    expect(source).toContain('aria-label="Resize sidebar"');
    expect(source).toContain("aria-valuenow=");
    expect(source).toContain("aria-valuemin={SIDEBAR_MIN_WIDTH}");
    expect(source).toContain("aria-valuemax={SIDEBAR_MAX_WIDTH}");
    expect(source).toContain("tabindex=\"0\"");
  });

  it("resizes via pointer capture and keyboard steps, resetting on double-click", () => {
    expect(source).toContain("setPointerCapture");
    expect(source).toContain("SIDEBAR_RESIZE_STEP");
    expect(source).toContain('"ArrowLeft"');
    expect(source).toContain('"ArrowRight"');
    expect(source).toContain('case "Home"');
    expect(source).toContain('case "End"');
    // Double-click resets — but NOT within the post-drag suppression window:
    // a two-click fine-tune must never snap back to the default mid-gesture.
    expect(source).toContain("lastDragEndAt");
    expect(source).toMatch(/ondblclick=\{\(\) => \{\s*if \(Date\.now\(\) - lastDragEndAt > 250\)\s*layoutStore\.setWidth\(SIDEBAR_DEFAULT_WIDTH\);/);
  });

  it("drives width from the persisted layout store, not a hardcoded class", () => {
    expect(source).not.toContain("w-80 ");
    expect(source).toMatch(/style="width:\{shownCollapsed \? SIDEBAR_COLLAPSED_WIDTH : \$layoutStore\.width\}px"/);
    // Was: "transition-[width] duration-(--gp-dur-fast)" on every non-drag
    // frame, then the one-shot `gp-slide-docked` width utility. Nothing
    // animates layout now: the column takes its final width once (at the start
    // of an open, at the end of a close) and the panel slides on transform and
    // opacity (dockedSlide.ts), never mid-drag.
    expect(source).not.toContain("transition-[width]");
    expect(source).not.toContain("gp-slide-docked");
    expect(source).toMatch(/slideDocked\(dockedAside, "in", travel/);
    expect(source).toMatch(/slideDocked\(dockedAside, "out", travel/);
    expect(source).toMatch(/!changed \|\| floating \|\| dragging \|\| !dockedAside/);
    expect(source).toContain("if (!dragging) return;");
  });

  it("slides the overlay panel on transform and opacity only, from the motion tokens", () => {
    const panel = source.slice(source.indexOf("function panelIn("), source.indexOf("onDestroy("));
    expect(panel).toContain('motionMs("base")');
    expect(panel).toContain('motionExitMs("base")');
    expect(panel).toContain("translate3d(");
    expect(panel).not.toMatch(/\b(width|height|margin|left|top)\s*:/);
    expect(source).toContain("in:panelIn");
    expect(source).toContain("out:panelOut");
  });

  it("keeps a 44 px rail in the column while the overlay panel floats", () => {
    expect(source).toContain("data-sidebar-rail-slot");
    expect(source).toContain("style=\"width:{SIDEBAR_COLLAPSED_WIDTH}px\"");
    expect(source).toContain("inert={!collapsed}");
    expect(source).toContain("data-sidebar-panel");
  });

  it("hides the resizer while collapsed", () => {
    const railStart = source.indexOf("Collapsed rail");
    expect(railStart).toBeGreaterThan(-1);
    // The resizer snippet is rendered only beside the expanded shell: once in
    // the docked aside and once in the overlay panel, each inside its own
    // `{#if !collapsed}` / `{#if !shownCollapsed}` (the docked column draws the
    // panel until its slide-out ends), and never in the rail.
    expect(source.match(/\{#if !(?:collapsed|shownCollapsed)\}/g)?.length).toBe(2);
    expect(source.match(/\{@render resizer\(\)\}/g)?.length).toBe(2);
    const rail = source.slice(source.indexOf("{#snippet rail()}"), source.indexOf("{#snippet resizer()}"));
    expect(rail).not.toContain('role="separator"');
  });
});

describe("Sidebar mode", () => {
  it("offers a docked or overlay toggle in the header, persisted by panelMode", () => {
    expect(source).toContain('panelModes.toggle("sidebar")');
    expect(source).toContain("data-sidebar-mode-toggle");
    expect(source).toContain("aria-pressed={overlay}");
  });

  it("closes the floating panel on an outside pointerdown, through the popover owner and the portal-aware selector", () => {
    expect(source).toContain("use:popover={panelDismissOptions}");
    expect(source).toContain('floatingPanelDismiss("[data-sidebar-panel]")');
    expect(source).toContain("if (overlay && !collapsed) layoutStore.toggleCollapsed();");
  });

  it("lets Escape close a floating panel only when the key was not taken inside it", () => {
    expect(source).toContain("event.defaultPrevented");
    expect(source).toContain('closest("[data-sidebar-panel]")');
  });
});

describe("Sidebar collapse toggle", () => {
  it("toggles and persists collapse state from the header and the rail", () => {
    // The header and the rail both call the shared toggle, which plays the
    // one-shot docked slide before it flips the persisted flag.
    expect((source.match(/onclick=\{toggleCollapsed\}/g) ?? []).length).toBe(2);
    expect(source).toContain("layoutStore.toggleCollapsed();");
    expect(source).toContain("PanelLeftClose");
    expect(source).toContain("PanelLeftOpen");
    expect(source).toContain('aria-label="Collapse sidebar"');
    expect(source).toContain('aria-label="Expand sidebar"');
    expect(source).toContain("SIDEBAR_COLLAPSED_WIDTH");
  });

  it("shows the dirty-file badge with warn emphasis on the collapsed rail", () => {
    expect(source).toContain("{dirtyCount}");
    expect(source).toMatch(/dirtyCount > 0\s*\?\s*'bg-warn\/15 text-warn/);
  });
});

describe("Sidebar repo pulse strip", () => {
  it("guards every derivation against a missing current branch", () => {
    // Detached HEAD must not crash the strip or leak remote counts.
    expect(source).toContain('$repoStore.currentBranch ?? "detached"');
    expect(source).toContain("b.is_current && !b.is_remote");
    expect(source).toContain("currentBranchInfo?.ahead_count ?? 0");
    expect(source).toContain("currentBranchInfo?.behind_count ?? 0");
  });

  it("shows upstream sync chips and the default marker for the current branch only", () => {
    expect(source).toContain("{#if aheadCount > 0}");
    expect(source).toContain("{#if behindCount > 0}");
    expect(source).toContain("{#if currentBranchInfo?.is_default}");
    // Chip styling matches BranchList's ok-up / warn-down pills.
    expect(source).toContain("bg-ok/15 text-ok border border-ok/35");
    expect(source).toContain("bg-warn/15 text-warn border border-warn/35");
  });

  it("summarizes the working tree with additions, deletions, conflicts, or clean state", () => {
    expect(source).toContain("+{totalAdditions}");
    expect(source).toContain("−{totalDeletions}");
    expect(source).toContain("{dirtyCount} changed file{dirtyCount === 1 ? \"\" : \"s\"}");
    expect(source).toContain("{#if conflictedCount > 0}");
    expect(source).toContain("<AlertTriangle");
    expect(source).toContain("Working tree clean");
    expect(source).toContain("<CheckCircle2");
  });

  it("lays a clean working tree out as a title row plus an empty change bar", () => {
    const card = source.slice(
      source.indexOf("At-a-glance repo pulse"),
      source.indexOf("Main Scrollable Section"),
    );
    const title = card.indexOf(">Working tree clean<");
    const bar = card.indexOf("data-working-tree-bar");
    // The old status was one 16px line. The title has to sit above a track.
    expect(title).toBeGreaterThan(-1);
    expect(bar).toBeGreaterThan(title);
    expect(card).toContain('class="flex h-1.5 w-full overflow-hidden rounded-full');
    expect(card).toContain("{#each changeSegments as segment (segment.kind)}");
    expect(card).toContain('style:flex="{segment.count} 0 0px"');
    expect(card).toContain('$repoStore.currentBranch ?? "detached"');
  });

  it("sizes the change bar from staged, unstaged, untracked, and conflict counts", () => {
    const row = (partial: Partial<StatusLike> & Pick<StatusLike, "path" | "status_code">): StatusLike => ({
      is_staged: false,
      is_conflicted: false,
      additions: 0,
      deletions: 0,
      ...partial,
    });
    const summary = summarizeStatuses([
      row({ path: "a.ts", status_code: "M ", is_staged: true }),
      row({ path: "b.ts", status_code: "M ", is_staged: true }),
      row({ path: "c.ts", status_code: " M" }),
      row({ path: "d.ts", status_code: "??" }),
      row({ path: "e.ts", status_code: "UU", is_conflicted: true }),
    ]);
    expect(summary).toMatchObject({ staged: 2, unstaged: 1, untracked: 1, conflicted: 1, dirty: 5 });
    expect(workingTreeSegments(summary)).toEqual([
      { kind: "staged", count: 2, percent: 40 },
      { kind: "unstaged", count: 1, percent: 20 },
      { kind: "untracked", count: 1, percent: 20 },
      { kind: "conflict", count: 1, percent: 20 },
    ]);
    // A file staged and unstaged at once counts in both segments, once as a dirty file.
    const mixed = summarizeStatuses([
      row({ path: "mixed.ts", status_code: "MM", is_staged: true, additions: 3, deletions: 2 }),
    ]);
    expect(mixed.dirty).toBe(1);
    expect(workingTreeSegments(mixed)).toEqual([
      { kind: "staged", count: 1, percent: 50 },
      { kind: "unstaged", count: 1, percent: 50 },
    ]);
    expect(workingTreeSegments({ staged: 0, unstaged: 0, untracked: 0, conflicted: 0 })).toEqual([]);
  });

  it("stays hidden when no repository is open", () => {
    expect(source).toContain('{#if $repoStore.currentPath}');
  });
});

describe("Sidebar quick actions", () => {
  it("wires fetch/pull/push/stash as fire-and-forget actions disabled while loading", () => {
    expect(source).toContain("void repoStore.fetch()");
    expect(source).toContain("void repoStore.pull()");
    expect(source).toContain("void repoStore.push()");
    expect(source).toContain("void repoStore.stashSave()");
    expect((source.match(/disabled={\$repoStore\.isLoading \|\| \w+Busy}/g) ?? []).length).toBeGreaterThanOrEqual(4);
    expect(source).toContain('aria-label="Fetch from remote"');
    expect(source).toContain('aria-label="Pull from upstream"');
    expect(source).toContain('aria-label="Push to upstream"');
    expect(source).toContain('aria-label="Stash changes"');
  });

  it("turns a button off while its own operation runs in this repository, and no other", () => {
    const labels = ["Fetch from remote", "Pull from upstream", "Push to upstream", "Stash changes"];
    const off = (activity: Record<string, string[]>) => {
      Object.assign(mockRepo, { currentPath: "/r/busy", currentBranch: "main", hasHydrated: true, mutationActivity: activity });
      const buttons = render(Sidebar).body.match(/<button[^>]*>/g) ?? [];
      return labels.filter((label) => {
        const tag = buttons.find((html) => html.includes(`aria-label="${label}"`))!;
        expect(tag, label).toBeDefined();
        const disabled = /\sdisabled(=|\s|>)/.test(tag);
        expect(tag.includes('aria-busy="true"'), label).toBe(disabled);
        return disabled;
      });
    };
    expect(off({})).toEqual([]);
    expect(off({ "/r/other": ["fetch", "pull", "push", "stash"] })).toEqual([]);
    expect(off({ "/r/busy": ["fetch"] })).toEqual([labels[0]]);
    expect(off({ "/r/busy": ["pull-rebase"] })).toEqual([labels[1]]);
    expect(off({ "/r/busy": ["push-force"] })).toEqual([labels[2]]);
    expect(off({ "/r/busy": ["stash", "commit"] })).toEqual([labels[3]]);
    expect(off({ "/r/busy": ["stash-pop"] })).toEqual([]);
    // The collapsed rail draws the same three from the same flags.
    const rail = source.slice(source.indexOf("{#snippet rail()}"), source.indexOf("{#snippet resizer()}"));
    for (const flag of ["fetchBusy", "pullBusy", "pushBusy"]) {
      expect(rail).toContain(`disabled={$repoStore.isLoading || ${flag}}`);
    }
  });

  it("shows fetch, pull, push, and stash as pills that become icons before they overflow", () => {
    const start = source.indexOf("<!-- Quick actions -->");
    const row = source.slice(start, source.indexOf("</div>", start));
    expect(row).toContain("gp-btn");
    expect(row).toContain("flex-1");
    expect(row).toContain("min-w-0");
    expect(row).toContain("@container/actions");
    expect(row).not.toContain("gp-icon-btn");
    // Visible words. Stash is the short label; the tooltip stays the full one.
    expect(row).toContain(">Fetch</span>");
    expect(row).toContain(">Pull</span>");
    expect(row).toContain(">Push</span>");
    expect(row).toContain(">Stash</span>");
    expect(row).not.toContain(">Stash changes</span>");
    expect(row).toContain('title="Stash changes"');
    expect(row).toContain('aria-label="Fetch from remote"');
    expect(row).toContain('aria-label="Pull from upstream"');
    expect(row).toContain('aria-label="Push to upstream"');
    expect(row).toContain('aria-label="Stash changes"');
    // The row's own width, not the collapsed rail, hides the words together.
    expect(row).toContain("@max-[279px]/actions:hidden");
    expect(row.match(/@max-\[279px\]\/actions:hidden/g)?.length).toBe(4);
  });
});

describe("Sidebar pull and push options", () => {
  it("opens the lazily loaded menu for the checked-out branch and closes it on a repository switch", () => {
    expect(source).toContain("{#if currentBranchInfo}");
    expect(source).toContain("load={loadSidebarPushMenu}");
    expect(source).toContain("branch: currentBranchInfo,");
    const scope = source.slice(source.indexOf("repoScope(\n"));
    expect(scope.slice(0, scope.indexOf("\n  );"))).toContain("pushMenuOpen = false;");
    const start = source.indexOf("data-sidebar-push-trigger");
    const trigger = source.slice(start, source.indexOf("</button>", start));
    expect(trigger).toContain('aria-haspopup="menu"');
    expect(trigger).toContain("aria-expanded={pushMenuOpen}");
    expect(trigger).toContain('aria-label="Pull and push options"');
  });
});

describe("Sidebar change lists", () => {
  it("filters both lists through one shared case-insensitive input", () => {
    expect(source).toContain('placeholder="Filter files…"');
    expect(source).toContain('aria-label="Filter files"');
    expect(source).toContain("path.toLowerCase().includes(query)");
    expect(source).toContain("${filteredStaged.length} of ${stagedFiles.length}");
    expect(source).toContain("${filteredUnstaged.length} of ${unstagedFiles.length}");
    expect(source).toMatch(/isFiltering \? `No matches for '\$\{fileFilter\}'` : /);
  });

  it("keeps stage/unstage batch actions out of collapsed sections", () => {
    expect(source).toContain("!sections.staged && stagedFiles.length > 0");
    expect(source).toContain("!sections.unstaged && unstagedFiles.length > 0");
    expect(source).toContain("aria-expanded={!sections.staged}");
    expect(source).toContain("aria-expanded={!sections.unstaged}");
  });

  it("windows both lists through VirtualList instead of growing them in steps", () => {
    expect(source).toContain('import VirtualList from "./VirtualList.svelte"');
    expect(source).toContain("items={filteredStaged}");
    expect(source).toContain("items={filteredUnstaged}");
    expect(source).toContain("items={filteredFlagged}");
    expect((source.match(/rowHeight=\{CHANGE_ROW_HEIGHT\}/g) ?? []).length).toBe(3);
    // The box is bounded, so the window is a handful of rows however many files changed.
    expect(source).toContain("Math.min(count, MAX_LIST_ROWS) * CHANGE_ROW_HEIGHT");
    // Nothing renders the whole list or asks for the rest with a button.
    expect(source).not.toContain("FILE_LIST_STEP");
    expect(source).not.toMatch(/Show (all|\$\{)/);
    // Rows are keyed by path (made unique per list) so a stage button's focus never slides to the next file.
    expect(source).toContain("key={(_, i) => stagedKeys[i]}");
    expect(source).toContain("key={(_, i) => unstagedKeys[i]}");
    expect(source).toContain("uniqueRowKeys(filteredStaged.map((f) => f.path))");
    expect(source).toContain("uniqueRowKeys(filteredUnstaged.map((f) => f.path))");
    expect(source).not.toContain("visibleStaged");
    expect(source).not.toContain("visibleUnstaged");
  });

  it("styles conflicted paths warn-semibold in both lists via one helper", () => {
    const uses = source.match(/pathClass\(f\.is_conflicted\)/g) ?? [];
    expect(uses.length).toBe(2);
    expect(source).toContain('return conflicted ? "text-warn font-semibold" : "text-textPrimary";');
  });

  it("no longer nests interactive buttons inside a role=button row", () => {
    expect(source).not.toContain('role="button"');
    expect(source).not.toContain("onkeydown={(e) =>");
    // The path itself is now a real button that opens the diff.
    expect((source.match(/repoStore\.selectFileDiff\(f\.path, true\)/g) ?? []).length).toBe(1);
    expect((source.match(/repoStore\.selectFileDiff\(f\.path, false\)/g) ?? []).length).toBe(1);
    expect(source).toContain('aria-label="Stage {f.path}"');
    expect(source).toContain('aria-label="Unstage {f.path}"');
  });

  it("uses roomier spacing per the density pass", () => {
    expect(source).toContain("overflow-y-auto p-3 space-y-5");
    expect(source).toContain("py-1.5 rounded-full flex items-center gap-1");
    expect(source).toContain("py-1.5");
  });

  it("persists section collapse flags under the sections storage key", async () => {
    expect(source).toContain('from "../sidebar/layoutStore"');
    const layoutStoreSource = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "../sidebar/layoutStore.ts"),
      "utf8"
    );
    expect(layoutStoreSource).toContain('"gitpulse_sidebar_sections"');
    expect(layoutStoreSource).toContain('"gitpulse_sidebar_layout"');
    expect(source).toContain("saveSections(sections)");
    expect(source).toContain("loadSections(readSectionsRaw())");
  });

  it("renders LanguageLogo and formatPathParts for staged and unstaged files", () => {
    expect(source).toContain("LanguageLogo");
    expect(source).toContain("formatPathParts");
    expect(source).toContain("filePath={f.path}");
  });

  it("switches between Git and File Explorer in both expanded header and collapsed rail, keeps Explorer lazy, and supports drag-to-terminal", () => {
    const explorerPaneSource = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "SidebarExplorerPane.svelte"),
      "utf8",
    );
    // Expanded switcher + collapsed rail navigation buttons with icons. The
    // expanded switcher is its own component; SidebarViewSwitch.test.ts
    // renders it and holds its test ids.
    const switchSource = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "SidebarViewSwitch.svelte"),
      "utf8",
    );
    expect(switchSource).toContain('data-testid="sidebar-view-switcher"');
    expect(switchSource).toContain('data-testid="sidebar-view-{id}"');
    expect(source).toContain('data-testid="sidebar-rail-git"');
    expect(source).toContain('data-testid="sidebar-rail-files"');
    expect(source).toContain("FolderTree");
    // Lazy-loaded Explorer chunk so main stays under the 640 kB budget
    expect(source).toContain('const loadSidebarExplorer = () => import("./SidebarExplorerPane.svelte")');
    expect(source).not.toContain('from "./files/ExplorerRail.svelte"');
    expect(source).toContain("load={loadSidebarExplorer}");
    // Explicit user control over where clicked files open (Auto | Code | Tab |
    // Split), through the shared control (ExplorerOpenTarget.test.ts renders it
    // and holds its markup), plus 1-click "Move Explorer to the dock".
    expect(explorerPaneSource).toContain('testidPrefix: "sidebar-explorer"');
    expect(explorerPaneSource).toContain('const OPEN_TARGETS = ["auto", "code", "tab", "split"] as const;');
    expect(explorerPaneSource).toContain('data-testid="sidebar-explorer-dock-terminal"');
    // Routing goes through the one shared resolver, `resolveFileOpen` (which
    // lets a double-click follow its own clicks), unit-tested in
    // layoutStore.test. "Auto" needs the last-used surface and the dock's state.
    expect(explorerPaneSource).toContain("resolveFileOpen(");
    expect(explorerPaneSource).toContain('terminalActive: $repoStore.terminalOpen && ($lastSurface === "terminal" || $terminalDockExpanded)');
    expect(explorerPaneSource).not.toMatch(/altKey \? "split"|metaOrCtrlKey \? /);
    // A double-click (onPinFile) asks to keep the file's tab.
    expect(explorerPaneSource).toContain("onPinFile={(path) => void handleOpenFile(path, null, null, true)}");
    // Moving the tree to the dock moves it: one file tree per checkout, so
    // the sidebar goes back to Git rather than keep a second copy.
    expect(explorerPaneSource).toContain("terminalExplorerSidebar.setOpen(true)");
    expect(explorerPaneSource).toContain('sidebarNavStore.setView("git")');
    // ...and hands the dock the checkout it moved, so the dock shows that tree.
    expect(explorerPaneSource).toContain("requestDockExplorer(effectiveRepoPath);");
    // A focus request made while this lazy pane was loading is still answered.
    expect(explorerPaneSource).toContain("isFreshExplorerRequest($sidebarExplorerFocusRequest) ? -1");
    // The dock hands focus to this tree rather than open a second one.
    expect(explorerPaneSource).toContain("$sidebarExplorerFocusRequest");
    expect(explorerPaneSource).toContain("new AbortController()");
    expect(explorerPaneSource).toContain("TERMINAL_SESSION_CANCELED");
    // Staged & unstaged file rows can also be dragged directly into terminal panes
    expect((source.match(/startSidebarFileDrag\(e, f\.path\)/g) ?? []).length).toBe(2);
    expect(source).toContain("terminalDropZones.beginInAppDrag(");
    expect(source).toContain("setSidebarExplorerDocked(");
  });

  it("offers the commit graph as a third view: tab, rail button, a lazy chunk mounted only while shown", () => {
    expect(source).toContain('data-testid="sidebar-rail-graph"');
    expect(source).toContain('onclick={() => selectRailView("graph")}');
    expect(source).toContain("GitGraph");
    // Its own chunk (the canvas renderer and the hover card's Markdown are
    // not in the entry), and not mounted behind a hidden tab, where it would
    // page history and read provenance for rows nobody is looking at.
    expect(source).toContain('const loadSidebarGraph = () => import("./SidebarGraphPane.svelte")');
    expect(source).not.toContain('from "./SidebarGraphPane.svelte"');
    expect(source).not.toContain('from "./CommitGraphRail.svelte"');
    expect(source).toMatch(/\{#if sidebarView === "graph"\}\s*<LazyView load=\{loadSidebarGraph\}/);
    // The panel itself always exists, so the tab's aria-controls resolves.
    expect(source).toContain('id={panelId("sidebar-view", "graph")}');
    const paneSource = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "SidebarGraphPane.svelte"),
      "utf8",
    );
    // The Diff view's History graph, not a second implementation, under its
    // own row ids and freshness consumer so the two columns never collide.
    expect(paneSource).toContain("<CommitGraphRail");
    expect(paneSource).toContain('idPrefix="sidebar-graph"');
    expect(paneSource).toContain('consumer="sidebar-graph"');
  });

  it("draws the Git | Explorer switcher as tabs whose panels exist for them to point at", () => {
    expect(source).toContain('import SidebarViewSwitch from "./SidebarViewSwitch.svelte"');
    expect(source).toContain("<SidebarViewSwitch view={sidebarView} onSelect={selectSidebarView} />");
    // Each panel names itself after its tab, so aria-controls resolves and a
    // screen reader can say which tab a panel belongs to.
    expect(source).toContain('id={panelId("sidebar-view", "git")}');
    expect(source).toContain('id={panelId("sidebar-view", "files")}');
    // With no repository there is no switch, so the Git column is no tab's panel.
    expect(source).toContain('role={$repoStore.currentPath ? "tabpanel" : undefined}');
    expect(source).toContain('aria-labelledby={$repoStore.currentPath ? tabId("sidebar-view", "git") : undefined}');
    expect(source).toContain('aria-labelledby={tabId("sidebar-view", "files")}');
    // The Explorer panel exists from the first paint; only its contents wait
    // until it is first shown. Gating the container dangled aria-controls.
    const panel = source.indexOf('data-testid="sidebar-explorer-container"');
    const gate = source.lastIndexOf("{#if", panel);
    expect(source.slice(gate, panel)).not.toContain("explorerMounted");
    expect(source.slice(panel, source.indexOf("</div>", panel))).toContain("{#if explorerMounted}");
  });

  it("opens the Explorer page from a double-click on the docked Explorer's empty space or chrome, never a row", () => {
    const explorerPaneSource = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "SidebarExplorerPane.svelte"),
      "utf8",
    );
    const root = explorerPaneSource.slice(
      explorerPaneSource.indexOf('data-testid="sidebar-explorer-pane"'),
      explorerPaneSource.indexOf(">", explorerPaneSource.indexOf("onpointerdowncapture")),
    );
    // One decision owns which targets count (opensExplorerPage); a row keeps
    // its own double-click, which pins the file where its click opened it.
    expect(root).toMatch(/ondblclick=\{\(event\) => \{\s*if \(opensExplorerPage\(event\)\) showExplorerPage\(\);\s*\}\}/);
    expect(explorerPaneSource).toContain('import { opensExplorerPage } from "../files/explorerPageGesture"');
    // Navigation goes through the page owner every other entry point uses.
    expect(explorerPaneSource).toContain('import { showExplorerPage } from "../files/openInCode"');
    // A gesture alone is mouse-only; the same move is one labelled button.
    expect(explorerPaneSource).toContain('data-testid="sidebar-explorer-open-page"');
    expect(explorerPaneSource).toContain('aria-label="Open the Explorer page"');
    expect(explorerPaneSource).toContain("onclick={showExplorerPage}");
  });
});

describe("Sidebar repoStatusViewState guards", () => {
  it("never renders clean or empty copy while loading", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/loading",
      currentBranch: "main",
      isLoading: true,
      hasHydrated: false,
    });
    const { body } = render(Sidebar);
    expect(body).toContain("Loading status…");
    expect(body).not.toContain("No staged changes");
    expect(body).not.toContain("Working tree clean");
  });

  it("marks the change totals as a lower bound when a row's count was flagged", () => {
    const row = (partial: Partial<StatusLike> & Pick<StatusLike, "path" | "status_code">): StatusLike => ({
      is_staged: false,
      is_conflicted: false,
      additions: 0,
      deletions: 0,
      ...partial,
    });
    Object.assign(mockRepo, {
      currentPath: "/r/flagged",
      currentBranch: "main",
      hasHydrated: true,
      statuses: [
        row({ path: "a.ts", status_code: " M", additions: 2, deletions: 1 }),
        row({ path: "big.bin", status_code: "??", warnings: ["untracked file not line-counted: budget spent"] }),
      ],
    });
    const flagged = render(Sidebar).body;
    expect(flagged).toContain("~+2");
    expect(flagged).toContain("1 file couldn't be fully counted");

    mockRepo.statuses = [row({ path: "a.ts", status_code: " M", additions: 2, deletions: 1 })];
    const verified = render(Sidebar).body;
    expect(verified).not.toContain("~+2");
    expect(verified).toContain('title="Total added / deleted lines across all changed files"');
  });

  it("renders error notices with a refresh action instead of clean copy on read failure", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/error",
      currentBranch: "main",
      error: "git status failed",
      hasHydrated: false,
    });
    const { body } = render(Sidebar);
    expect(body).toContain("Status unavailable");
    expect(body).toContain("Try again");
    expect(body).not.toContain("No staged changes");
    expect(body).not.toContain("Working tree clean");
    expect(source).toContain("onclick={() => void repoStore.refresh()}");
  });

  it("renders stale warnings with a refresh action instead of clean copy when status polls stall", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/stale",
      currentBranch: "main",
      hasHydrated: true,
      statusUnavailableSince: 1_700_000_000_000,
    });
    const { body } = render(Sidebar);
    expect(body).toContain("Status stale");
    expect(body).toContain("Refresh");
    expect(body).not.toContain("No staged changes");
    expect(body).not.toContain("Working tree clean");
  });

  it("enforces error > loading > stale precedence via repoStatusViewState", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/precedence",
      currentBranch: "main",
      error: "boom",
      isLoading: true,
      hasHydrated: true,
      statusUnavailableSince: 12345,
    });
    const errBody = render(Sidebar).body;
    expect(errBody).toContain("Status unavailable");
    expect(errBody).not.toContain("Loading status…");
    expect(errBody).not.toContain("Status stale");

    mockRepo.error = null;
    const loadBody = render(Sidebar).body;
    expect(loadBody).toContain("Loading status…");
    expect(loadBody).not.toContain("Status stale");
  });

  it("keeps populated staged and unstaged file lists visible when degraded", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/populated",
      currentBranch: "main",
      hasHydrated: true,
      error: "revocation denied",
      isLoading: true,
      statusUnavailableSince: 12345,
      statuses: [
        { path: "src/staged.ts", is_staged: true, status_code: "M", is_conflicted: false, additions: 1, deletions: 0 },
        { path: "src/unstaged.ts", is_staged: false, status_code: "??", is_conflicted: false, additions: 2, deletions: 1 },
      ],
    });

    const { body } = render(Sidebar);
    expect(body).toContain("Staged Changes (1)");
    expect(body).toContain("Changes (1)");
    expect(body).toContain('style="height: 30px"');
    expect(body).not.toContain("No staged changes");
    expect(body).not.toContain("Working tree clean");
  });

  it("renders normal clean copy when hydrated, healthy, and empty", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/clean",
      currentBranch: "main",
      hasHydrated: true,
    });
    const { body } = render(Sidebar);
    expect(body).toContain("No staged changes");
    expect(body).toContain("Working tree clean");
  });
});

describe("Sidebar footer slot", () => {
  afterEach(() => slotRegistry.clear());

  it("draws what a mod puts in sidebar:footer, and only that", async () => {
    await preloadMountForTests(loadSlotHost);
    expect(render(Sidebar).body).not.toContain('data-waylode-slot-host="sidebar:footer"');
    slotRegistry.replaceAll([
      { id: "m:a", modId: "m", slot: "sidebar:footer", node: { kind: "text", text: "Footer note" } },
      { id: "m:b", modId: "m", slot: "statusbar:left", node: { kind: "text", text: "Bar note" } },
    ]);
    const { body } = render(Sidebar);
    expect(body).toContain('data-waylode-slot-host="sidebar:footer"');
    expect(body).toContain("Footer note");
    expect(body).not.toContain("Bar note");
  });
});
