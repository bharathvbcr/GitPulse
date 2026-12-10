import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import PulseHeatmap from "./pulse/PulseHeatmap.svelte";
import PulsePunchCard from "./pulse/PulsePunchCard.svelte";
import RepoTabBar from "./RepoTabBar.svelte";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";

const here = dirname(fileURLToPath(import.meta.url));
const source = (path: string) => readFileSync(join(here, path), "utf8");

describe("modal accessible-name contract", () => {
  it.each([
    ["CloneModal.svelte", "clone-modal-title"],
    ["RebaseModal.svelte", "rebase-modal-title"],
    ["CommandPalette.svelte", "command-palette-title"],
    ["SettingsModal.svelte", "settings-modal-title"],
    ["QuickEnhanceSheet.svelte", "quick-enhance-title"],
    ["BranchCleanupModal.svelte", "deadbranch-title"],
  ])("gives %s a title referenced by its dialog", (file, titleId) => {
    const text = source(file);
    expect(text).toContain(`aria-labelledby="${titleId}"`);
    expect(text).toContain(`id="${titleId}"`);
  });
});

describe("segmented-control semantics", () => {
  it("announces diff layout as a pressed-button group", () => {
    const text = source("DiffViewer.svelte");
    expect(text).toContain('class="gp-segmented" role="group" aria-label="Diff layout"');
    expect(text).toContain('aria-pressed={viewMode === "unified"}');
    expect(text).toContain('aria-pressed={viewMode === "split"}');
  });

  it("announces health filters as a pressed-button group", () => {
    const text = source("HealthPanel.svelte");
    expect(text).toContain('class="gp-segmented" role="group" aria-label="Vulnerability scope"');
    expect(text).toContain('aria-pressed={filter === "all"}');
    expect(text).toContain('aria-pressed={filter === "direct"}');
  });

  it("announces Markdown modes as a pressed-button group", () => {
    // Manvi's pane switcher was the other group here; its cards now live on
    // Overview, Remote and Settings, so it has no modes left to announce.
    const markdev = source("files/MarkDevViewer.svelte");
    expect(markdev).toContain('class="gp-segmented" role="group" aria-label="Markdown view"');
    expect(markdev).toContain('aria-pressed={viewMode === "rendered"}');
    expect(markdev).toContain('aria-pressed={viewMode === "split"}');
    expect(markdev).toContain('aria-pressed={viewMode === "raw"}');
  });

  it("announces dock sections as a pressed-button group", () => {
    // The Dock's section switcher (Shell / Agents / Console, then the Explorer
    // toggle) replaced the two-mode switcher. Still a pressed-button group,
    // never a tablist: the session strip below it is already the tablist.
    const text = source("DockHeader.svelte");
    expect(text).toContain('role="group" aria-label="Dock section"');
    expect(text).toContain('<div class="gp-segmented shrink-0">');
    expect(text).toContain("aria-pressed={pressed(entry.id)}");
    expect(text).toContain('return id === "files" ? explorerOpen : section === id;');
    expect(text).not.toContain('role="tablist"');
    expect(source("TerminalPanel.svelte")).not.toContain('role="tablist" aria-label="Dock section"');
  });

  it("announces image comparison modes as a pressed-button group", () => {
    const text = source("ImageDiffViewer.svelte");
    expect(text).toContain('class="gp-segmented" role="group" aria-label="Image comparison mode"');
    expect(text).toContain('aria-pressed={mode === "2up"}');
    expect(text).toContain('aria-pressed={mode === "swipe"}');
    expect(text).toContain('aria-pressed={mode === "onion"}');
    expect(text).toContain('aria-label="Swipe comparison divider"');
    expect(text).toContain('aria-label="After-image opacity"');
    expect(text).toContain('alt={`Before version of ${filePath}`}');
    expect(text).toContain('alt={`After version of ${filePath}`}');
  });
});

describe("composite widget WAI-ARIA ownership", () => {
  it("renders ScrollCue as a sibling outside composite role containers in VirtualList and ScrollCue", () => {
    const vl = source("VirtualList.svelte");
    const cueBlock = vl.slice(vl.indexOf("{#if scrollCue}"), vl.indexOf("{:else}", vl.indexOf("{#if scrollCue}")));
    const scrollerEnd = cueBlock.indexOf("</div>", cueBlock.indexOf("role={scrollerRole}"));
    const cuePos = cueBlock.indexOf("<ScrollCue target={scroller}");
    expect(scrollerEnd).toBeGreaterThan(-1);
    expect(cuePos).toBeGreaterThan(scrollerEnd);
    expect(vl).toContain('role={scrollerRole ? "none" : undefined}');

    const cue = source("ScrollCue.svelte");
    expect(cue).toContain("[data-scroll-cue-host]");
  });

  it("keeps only role=tab buttons inside RepoTabBar role=tablist and places ScrollCue and auxiliary actions outside", async () => {
    const text = source("RepoTabBar.svelte");
    const tablistStart = text.indexOf('role="tablist"');
    const toolbarStart = text.indexOf('role="toolbar" aria-label="Workspace tab actions"');
    const cuePos = text.indexOf('<ScrollCue target={scroller} axis="x" diffuse />');
    expect(tablistStart).toBeGreaterThan(-1);
    expect(toolbarStart).toBeGreaterThan(tablistStart);
    expect(cuePos).toBeGreaterThan(tablistStart);
    expect(cuePos).toBeLessThan(toolbarStart);

    // Tab shells use role="none"
    const surfaceSnippet = text.slice(text.indexOf("{#snippet surfaceTab"), text.indexOf("{#snippet groupHead"));
    const repoSnippet = text.slice(text.indexOf("{#snippet repoTab"), text.indexOf("{#snippet stackHead"));
    const stackSnippet = text.slice(text.indexOf("{#snippet stackHead"), text.indexOf("data-repo-strip"));
    expect(surfaceSnippet).toContain('role="none"');
    expect(surfaceSnippet).not.toContain("tab-close");
    expect(repoSnippet).toContain('role="none"');
    expect(repoSnippet).not.toContain("data-tab-close");
    expect(repoSnippet).not.toContain("previewUncommitted");
    expect(stackSnippet).toContain('role="none"');
    expect(stackSnippet).not.toContain("data-stack-switch");
    expect(stackSnippet).not.toContain("previewUncommitted");

    // Rendered DOM: every <button> inside role="tablist" has role="tab", and ScrollCue/toolbar sit outside.
    interfaceStore.setFleetOpen(false);
    await repoStore.openRepo("/repo/aria-contract-check", { allowBroken: true, activate: true });
    try {
      const { body } = render(RepoTabBar);
      const tlIdx = body.indexOf('role="tablist"');
      const tbIdx = body.indexOf('role="toolbar"');
      expect(tlIdx).toBeGreaterThan(-1);
      expect(tbIdx).toBeGreaterThan(tlIdx);
      const tablistHtml = body.slice(tlIdx, tbIdx);
      const buttonsInTablist = [...tablistHtml.matchAll(/<button\b[^>]*>/g)].map((m) => m[0]);
      expect(buttonsInTablist.length).toBeGreaterThan(0);
      for (const btn of buttonsInTablist) {
        expect(btn).toContain('role="tab"');
      }
      expect(tablistHtml).not.toContain("gp-scroll-cue-btn");
      expect(body.slice(tbIdx)).toContain("data-tab-close");
    } finally {
      await repoStore.closeActiveTab();
    }
  });

  it("keeps only role=tab buttons inside TerminalPanel role=tablist and moves auxiliary/rename controls to adjacent toolbar", () => {
    const text = source("TerminalPanel.svelte");
    const tabItemStart = text.indexOf("{#snippet tabItem(");
    const tablistStart = text.indexOf('role="tablist"', tabItemStart);
    const tablistEnd = text.indexOf("<ScrollCue target={tabScroller}", tablistStart);
    const toolbarStart = text.indexOf('role="toolbar" aria-label="Terminal session actions"', tablistEnd);

    expect(tabItemStart).toBeGreaterThan(-1);
    expect(tablistStart).toBeGreaterThan(tabItemStart);
    expect(tablistEnd).toBeGreaterThan(tablistStart);
    expect(toolbarStart).toBeGreaterThan(tablistEnd);

    const tabItemSnippet = text.slice(tabItemStart, tablistStart);
    const tablistBlock = text.slice(tablistStart, tablistEnd);
    const toolbarBlock = text.slice(toolbarStart, toolbarStart + 4500);

    // Tab shells and group containers use role="none"
    expect(tabItemSnippet).toContain('role="none"');
    expect(tablistBlock).toContain('role="none"\n            data-testid="terminal-tab-group"');

    // No auxiliary buttons or inline-rename inputs inside tabItem or tablist
    for (const forbidden of [
      'data-testid="terminal-tab-open-in-split"',
      'data-testid="terminal-inline-rename-input"',
      'data-testid="terminal-group-rename-input"',
      'data-testid="terminal-tab-group-unsplit"',
      "requestClose(tab.id)",
    ]) {
      expect(tabItemSnippet).not.toContain(forbidden);
      expect(tablistBlock).not.toContain(forbidden);
    }

    // Every <button> inside tabItem and tablist has role="tab"
    for (const section of [tabItemSnippet, tablistBlock]) {
      const buttons = [...section.matchAll(/<button\b[\s\S]*?>/g)].map((m) => m[0]);
      for (const btn of buttons) {
        expect(btn).toContain('role="tab"');
      }
    }

    // Relocated controls live in the adjacent role="toolbar"
    expect(toolbarBlock).toContain('data-testid="terminal-inline-rename-input"');
    expect(toolbarBlock).toContain('data-testid="terminal-group-rename-input"');
    expect(toolbarBlock).toContain('data-testid="terminal-tab-open-in-split"');
    expect(toolbarBlock).toContain('data-testid="terminal-tab-group-unsplit"');
    expect(toolbarBlock).toContain("requestClose(activeTab.id)");
  });

  it("uses a semantic section without role=tree for BranchList while keeping native button rows", () => {
    const text = source("BranchList.svelte");
    expect(text).toMatch(/<section[\s\S]*?aria-label="Branches"/);
    expect(text).not.toContain('role="tree"');
    expect(text).toContain("aria-expanded={!closed}");
    expect(text).toContain('aria-current={branch.is_current ? "true" : undefined}');
  });

  it("isolates role=tree in FileTreePanel so loading, error retry, empty state, and ScrollCue sit outside the tree", () => {
    const text = source("files/FileTreePanel.svelte");
    const viewportStart = text.indexOf("<!-- Main Tree Viewport -->");
    const virtualListStart = text.indexOf("<VirtualList", viewportStart);
    const beforeTree = text.slice(viewportStart, virtualListStart);
    const virtualListTag = text.slice(virtualListStart, text.indexOf(">", virtualListStart) + 1);

    expect(beforeTree).not.toContain('role="tree"');
    expect(beforeTree).toContain("Skeleton");
    expect(beforeTree).toContain("Try again");
    expect(beforeTree).toContain("<EmptyState");

    expect(virtualListTag).toContain('scrollerRole="tree"');
    expect(virtualListTag).toContain('scrollerAriaLabel="Workspace files"');
    expect(virtualListTag).toContain("scrollCue");
    expect(text).toContain('role="treeitem"');
  });

  it("gives PulseHeatmap valid grid/row/gridcell structure, descriptive aria-labels, roving tabindex, and arrow navigation", () => {
    const text = source("pulse/PulseHeatmap.svelte");
    expect(text).toContain("ArrowRight");
    expect(text).toContain("ArrowLeft");
    expect(text).toContain("ArrowDown");
    expect(text).toContain("ArrowUp");

    const { body } = render(PulseHeatmap, {
      props: { commits: [], now: Date.UTC(2026, 5, 15, 12, 0, 0) },
    });
    expect(body).toContain('role="grid"');
    expect(body).toContain('aria-label="Contribution calendar"');
    expect(body.match(/role="row"/g)).toHaveLength(7);

    const cells = [...body.matchAll(/<div\b[^>]*role="gridcell"[^>]*>/g)].map((m) => m[0]);
    expect(cells.length).toBeGreaterThan(360);
    expect(cells.filter((c) => c.includes('tabindex="0"'))).toHaveLength(1);
    expect(cells.filter((c) => c.includes('tabindex="-1"'))).toHaveLength(cells.length - 1);
    for (const cell of cells) {
      expect(cell).toMatch(/aria-label="[^"]+"/);
    }
  });

  it("gives PulsePunchCard valid grid/row/gridcell structure, descriptive aria-labels, roving tabindex, and arrow navigation", () => {
    const text = source("pulse/PulsePunchCard.svelte");
    expect(text).toContain("ArrowRight");
    expect(text).toContain("ArrowLeft");
    expect(text).toContain("ArrowDown");
    expect(text).toContain("ArrowUp");

    const { body } = render(PulsePunchCard, { props: { commits: [] } });
    expect(body).toContain('role="grid"');
    expect(body).toContain('aria-label="Commit punch card"');
    expect(body.match(/role="row"/g)).toHaveLength(7);
    expect(body.match(/role="rowheader"/g)).toHaveLength(7);

    const cells = [...body.matchAll(/<div\b[^>]*role="gridcell"[^>]*>/g)].map((m) => m[0]);
    expect(cells).toHaveLength(168);
    expect(cells.filter((c) => c.includes('tabindex="0"'))).toHaveLength(1);
    expect(cells.filter((c) => c.includes('tabindex="-1"'))).toHaveLength(167);
    for (const cell of cells) {
      expect(cell).toMatch(/aria-label="(Sun|Mon|Tue|Wed|Thu|Fri|Sat) at \d+(am|pm): \d+ commits?"/);
    }
  });
});
