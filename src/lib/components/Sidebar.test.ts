import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import Sidebar, { workingTreeSegments } from "./Sidebar.svelte";
import { preloadMountForTests } from "./LazyMount.svelte";
import { loadSlotHost } from "./lazyLoaders";
import { layoutStore } from "../sidebar/layoutStore";
import { panelModes } from "../ui/panelMode";
import { slotRegistry } from "../ui/slotRegistry";
import { summarizeStatuses, type StatusLike } from "../files/fileStatus";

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
    expect(source).toContain('title="Unstage file"');
    expect(source).toContain('title="Stage file"');
    expect(source).toContain('title="Discard changes"');
    expect(source).toContain('aria-label="Discard changes"');
  });

  it("exposes single-file discard button and context menu only on unstaged rows", () => {
    expect(source).toContain("void confirmAndDiscardFile(f.path)");
    expect(source).toContain("oncontextmenu={(e) => openUnstagedMenu(f.path, e)}");
    expect(source).toContain("data-sidebar-unstaged-menu");
    expect(source).toContain("<span>Stage file</span>");
    expect(source).toContain("<span>Discard changes…</span>");
    const stagedSection = source.slice(
      source.indexOf("items={filteredStaged}"),
      source.indexOf("items={filteredUnstaged}"),
    );
    expect(stagedSection).not.toContain("confirmAndDiscardFile");
    expect(stagedSection).not.toContain("openUnstagedMenu");
  });
});

describe("Sidebar batch staging", () => {
  it("offers stage all and unstage all in the change-list headers", () => {
    expect(source).toContain("stageAll");
    expect(source).toContain("unstageAll");
    expect(source).toContain("stage all");
    expect(source).toContain("unstage all");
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
    expect(source).toContain("<TriangleAlert");
    expect(source).toContain("Working tree clean");
    expect(source).toContain("<CircleCheck");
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
  it("wires fetch/pull/push/stash with per-action busy state, aria-busy, and clean-tree stash guard", () => {
    expect(source).toContain("void repoStore.fetch()");
    expect(source).toContain("void repoStore.pull()");
    expect(source).toContain("void repoStore.push()");
    expect(source).toContain("void repoStore.stashSave()");
    expect(source).toContain("const activeActionGroups = repoStore.activeActionGroups;");
    expect(source).toContain('let isFetching = $derived($activeActionGroups.has("fetch"));');
    expect(source).toContain('let isPulling = $derived($activeActionGroups.has("pull"));');
    expect(source).toContain('let isPushing = $derived($activeActionGroups.has("push"));');
    expect(source).toContain('let isStashing = $derived($activeActionGroups.has("stash"));');
    expect((source.match(/disabled=\{\$repoStore\.isLoading \|\| isFetching\}/g) ?? []).length).toBe(2);
    expect((source.match(/disabled=\{\$repoStore\.isLoading \|\| isPulling\}/g) ?? []).length).toBe(2);
    // Expanded Push, its Force-push menu trigger, and the collapsed rail Push.
    expect((source.match(/disabled=\{\$repoStore\.isLoading \|\| isPushing\}/g) ?? []).length).toBe(3);
    expect(source).toContain("let stashDisabled = $derived($repoStore.isLoading || isStashing || dirtyCount === 0);");
    expect(source).toContain("disabled={stashDisabled}");
    expect(source).toContain("No local changes to stash");
    expect(source).toContain('aria-label="Fetch from remote"');
    expect(source).toContain('aria-label="Pull from upstream"');
    expect(source).toContain('aria-label="Push to upstream"');
    expect(source).toContain('aria-label="Stash changes"');
  });

  it("shows fetch, pull, push, and stash as pills with busy spinners and progressive labels", () => {
    const start = source.indexOf("<!-- Quick actions -->");
    const stashBtnEnd = source.indexOf("</button>", source.indexOf('"Stash"}</span>', start));
    const row = source.slice(start, stashBtnEnd + "</button>".length);
    expect(row).toContain("gp-btn");
    expect(row).toContain("flex-1");
    expect(row).toContain("min-w-0");
    expect(row).toContain("@container/actions");
    expect(row).not.toContain("gp-icon-btn");
    // Visible words switch to progressive labels while active, and stay truncated within flex-1 pills.
    expect(row).toContain('>{isFetching ? "Fetching…" : "Fetch"}</span>');
    expect(row).toContain('>{isPulling ? "Pulling…" : "Pull"}</span>');
    expect(row).toContain('>{isPushing ? "Pushing…" : "Push"}</span>');
    expect(row).toContain('>{isStashing ? "Stashing…" : "Stash"}</span>');
    expect(row).not.toContain(">Stash changes</span>");
    expect(row).toContain('title={isFetching ? "Fetching…" : "Fetch from remote"}');
    expect(row).toContain('title={isPulling ? "Pulling…" : "Pull from upstream"}');
    expect(row).toContain('title={isPushing ? "Pushing…" : "Push to upstream"}');
    expect(row).toContain("title={stashTitle}");
    expect(row).toContain("aria-busy={isFetching}");
    expect(row).toContain("aria-busy={isPulling}");
    expect(row).toContain("aria-busy={isPushing}");
    expect(row).toContain("aria-busy={isStashing}");
    expect((row.match(/<LoaderCircle size=\{13\} class="animate-spin shrink-0" aria-hidden="true" \/>/g) ?? []).length).toBe(4);
    expect(row).toContain('aria-label="Fetch from remote"');
    expect(row).toContain('aria-label="Pull from upstream"');
    expect(row).toContain('aria-label="Push to upstream"');
    expect(row).toContain('aria-label="Stash changes"');
    expect(row).toContain("animate-spin");
    // The row's own width, not the collapsed rail, hides the words together.
    expect(row).toContain("@max-[279px]/actions:hidden");
    expect(row.match(/@max-\[279px\]\/actions:hidden/g)?.length).toBe(4);
  });

  it("offers Force push (with lease) from a split push menu behind destructive confirmation", () => {
    expect(source).toContain("Force push (with lease)");
    expect(source).toContain('data-testid="sidebar-push-menu-btn"');
    expect(source).toContain('data-testid="sidebar-force-push-item"');
    const fn = source.slice(source.indexOf("async function handleForcePush("), source.indexOf("\"Couldn't force push\""));
    expect(fn).toContain("askConfirm(");
    expect(fn).toContain("destructive: true");
    expect(fn).toContain("repoStore.push(undefined, undefined, true, target)");
  });

  it("offers a single hover discard control on unstaged rows routed through the shared helper", () => {
    // One discard control per row: the shared confirmAndDiscardFile helper
    // (src/lib/files/discardFile.ts) owns target capture, the destructive
    // confirmation and the Mavi-edit warning; see discardFile.test.ts.
    expect(source.match(/data-testid="sidebar-discard-file-btn"/g)?.length).toBe(1);
    const btn = source.slice(source.indexOf("void confirmAndDiscardFile(f.path)"), source.indexOf('data-testid="sidebar-discard-file-btn"'));
    expect(btn).toContain('title="Discard changes"');
    expect(source).not.toContain("handleDiscardFile");
  });

  it("shows busy spinners, aria-busy, and progressive tooltips on collapsed rail sync buttons", () => {
    const rail = source.slice(source.indexOf("{#snippet rail()}"), source.indexOf("{#snippet resizer()}"));
    expect(rail).toContain("disabled={$repoStore.isLoading || isFetching}");
    expect(rail).toContain("disabled={$repoStore.isLoading || isPulling}");
    expect(rail).toContain("disabled={$repoStore.isLoading || isPushing}");
    expect(rail).toContain("aria-busy={isFetching}");
    expect(rail).toContain("aria-busy={isPulling}");
    expect(rail).toContain("aria-busy={isPushing}");
    expect(rail).toContain('title={isFetching ? "Fetching…" : "Fetch from remote"}');
    expect(rail).toContain('title={isPulling ? "Pulling…" : "Pull from upstream"}');
    expect(rail).toContain('title={isPushing ? "Pushing…" : "Push to upstream (Shift-click or right-click for Force Push with Lease)"}');
    // The right-click Force Push menu stays closed while a push is in flight.
    expect(rail).toContain("if (isPushing) return;");
    expect((rail.match(/<LoaderCircle size=\{14\} class="animate-spin shrink-0" aria-hidden="true" \/>/g) ?? []).length).toBe(3);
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
    expect((source.match(/rowHeight=\{CHANGE_ROW_HEIGHT\}/g) ?? []).length).toBe(2);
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
    expect(source).toContain('aria-label="Stage file"');
    expect(source).toContain('aria-label="Unstage file"');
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
    expect(explorerPaneSource).toContain('terminalActive: $lastSurface === "terminal" && $repoStore.terminalOpen');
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
    expect(root).toMatch(/ondblclick=\{\(event\) => \{\s*if \(opensExplorerPage\(event\)\) openExplorerPage\(\);\s*\}\}/);
    expect(explorerPaneSource).toContain('import { opensExplorerPage } from "../files/explorerPageGesture"');
    // Navigation goes through the page owner every other entry point uses.
    expect(explorerPaneSource).toMatch(/function openExplorerPage\(\) \{\s*repoStore\.setActiveTab\("code", "explorer"\);/);
    // A gesture alone is mouse-only; the same move is one labelled button.
    expect(explorerPaneSource).toContain('data-testid="sidebar-explorer-open-page"');
    expect(explorerPaneSource).toContain('aria-label="Open the Explorer page"');
    expect(explorerPaneSource).toContain("onclick={openExplorerPage}");
  });
});

describe("Sidebar footer mod slot", () => {
  afterEach(() => {
    slotRegistry.clear();
    layoutStore.reset();
    panelModes.set("sidebar", "docked");
  });

  it("mounts sidebar:footer lazily via LazyMount and loadSlotHost in docked and overlay expanded modes, never in the collapsed rail", async () => {
    expect(source).toContain('import LazyMount from "./LazyMount.svelte"');
    expect(source).toContain('import { loadSlotHost } from "./lazyLoaders"');
    expect(source).toContain('props={{ slot: "sidebar:footer" }}');

    const rail = source.slice(source.indexOf("{#snippet rail()}"), source.indexOf("{#snippet resizer()}"));
    expect(rail).not.toContain("sidebar:footer");
    expect(rail).not.toContain("loadSlotHost");

    await preloadMountForTests(loadSlotHost);
    slotRegistry.replaceAll([
      {
        id: "demo:footer-btn",
        modId: "demo",
        slot: "sidebar:footer",
        node: { kind: "button", label: "Quick Sync", actionId: "repo.fetch", tone: "accent" },
      },
    ]);

    // Docked expanded mode renders sidebar:footer.
    panelModes.set("sidebar", "docked");
    layoutStore.reset();
    const dockedExpanded = render(Sidebar).body;
    expect(dockedExpanded).toContain('data-waylode-slot="sidebar:footer"');
    expect(dockedExpanded).toContain('data-waylode-slot-host="sidebar:footer"');
    expect(dockedExpanded).toContain("Quick Sync");

    // Overlay expanded mode renders sidebar:footer inside the floating panel, not the rail.
    panelModes.set("sidebar", "overlay");
    layoutStore.reset();
    const overlayExpanded = render(Sidebar).body;
    expect(overlayExpanded).toContain('data-sidebar-panel');
    expect(overlayExpanded).toContain('data-waylode-slot="sidebar:footer"');
    expect(overlayExpanded).toContain('data-waylode-slot-host="sidebar:footer"');
    expect(overlayExpanded).toContain("Quick Sync");

    // Collapsed rail hides sidebar:footer in both docked and overlay modes.
    layoutStore.toggleCollapsed();
    const overlayCollapsed = render(Sidebar).body;
    expect(overlayCollapsed).not.toContain('data-waylode-slot="sidebar:footer"');
    expect(overlayCollapsed).not.toContain("Quick Sync");

    panelModes.set("sidebar", "docked");
    const dockedCollapsed = render(Sidebar).body;
    expect(dockedCollapsed).not.toContain('data-waylode-slot="sidebar:footer"');
    expect(dockedCollapsed).not.toContain("Quick Sync");
  });
});
