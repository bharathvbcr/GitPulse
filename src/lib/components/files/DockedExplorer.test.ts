import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { get } from "svelte/store";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import DockedExplorer from "./DockedExplorer.svelte";
import { claimExplorer, dockedExplorerVisible, explorerHome } from "../../files/explorerHome";
import { createSidebarNavStore } from "../../sidebar/layoutStore";
import { createTerminalExplorerSidebarStore } from "../../terminal/explorerSidebar";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "DockedExplorer.svelte"), "utf8");

function memoryStorage() {
  const map = new Map<string, string>();
  return {
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => void map.set(key, value),
    removeItem: (key: string) => void map.delete(key),
  };
}

const noop = () => {};

describe("DockedExplorer: the one header and tree both docks use", () => {
  it("names its controls after the dock it is in, so each host keeps its test ids", () => {
    const sidebar = render(DockedExplorer, { props: { surface: "sidebar", repoPath: null, onOpen: noop, onOpenExplorerPage: noop } }).body;
    const terminal = render(DockedExplorer, { props: { surface: "terminal", repoPath: null, onOpen: noop, onOpenExplorerPage: noop } }).body;
    for (const id of ["auto", "code", "tab", "split"]) {
      expect(sidebar).toContain(`data-testid="sidebar-explorer-target-${id}"`);
      expect(terminal).toContain(`data-testid="terminal-explorer-target-${id}"`);
    }
    expect(sidebar).toContain('data-testid="sidebar-explorer-pane"');
    expect(sidebar).toContain('data-testid="sidebar-explorer-open-page"');
    expect(terminal).toContain('data-testid="terminal-explorer-open-page"');
  });

  it("puts the targets in one order everywhere and drops Code where there is no Code view", () => {
    const withCode = render(DockedExplorer, { props: { surface: "terminal", repoPath: null, onOpen: noop } }).body;
    const order = ["auto", "code", "tab", "split"].map((id) => withCode.indexOf(`terminal-explorer-target-${id}"`));
    expect(order.every((at) => at > -1)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
    const noCode = render(DockedExplorer, { props: { surface: "terminal", repoPath: null, showCodeTarget: false, onOpen: noop } }).body;
    expect(noCode).not.toContain("terminal-explorer-target-code");
    expect(noCode).toContain("terminal-explorer-target-split");
  });

  it("offers the Explorer page as a labelled button only where a host can open it", () => {
    const without = render(DockedExplorer, { props: { surface: "sidebar", repoPath: null, onOpen: noop } }).body;
    expect(without).not.toContain("sidebar-explorer-open-page");
    const button = source.slice(source.indexOf('data-testid="{prefix}-open-page"'));
    expect(button.slice(0, button.indexOf("</button>"))).toContain('aria-label="Open the Explorer page"');
  });

  it("routes a double-click on empty space through the shared decision, and reads modifier keys once per click", () => {
    expect(source).toContain('import { opensExplorerPage } from "../../files/explorerPageGesture"');
    expect(source).toMatch(/ondblclick=\{\(event\) => \{\s*if \(onOpenExplorerPage && opensExplorerPage\(event\)\) onOpenExplorerPage\(\);\s*\}\}/);
    expect(source).toMatch(/const mods = lastMods;\s*lastMods = \{ altKey: false, metaOrCtrlKey: false \};/);
  });

  it("draws the targets as the house segmented control whose labels fold to icons when narrow", () => {
    expect(source).toContain('class="gp-segmented @container flex-1 min-w-0"');
    expect(source).toContain('class="gp-seg-btn flex-1 min-w-0 inline-flex justify-center items-center gap-1"');
    expect(source).toContain('<span class="truncate @max-[15rem]:sr-only">{target.label}</span>');
  });
});

describe("explorerHome: one docked Explorer on screen at a time", () => {
  it("hides the terminal's column while the sidebar shows the Explorer, unless the terminal holds it", () => {
    expect(dockedExplorerVisible({ wanted: false, sidebarShowsExplorer: false, home: "terminal" })).toBe(false);
    expect(dockedExplorerVisible({ wanted: true, sidebarShowsExplorer: false, home: null })).toBe(true);
    expect(dockedExplorerVisible({ wanted: true, sidebarShowsExplorer: true, home: null })).toBe(false);
    expect(dockedExplorerVisible({ wanted: true, sidebarShowsExplorer: true, home: "sidebar" })).toBe(false);
    expect(dockedExplorerVisible({ wanted: true, sidebarShowsExplorer: true, home: "terminal" })).toBe(true);
  });

  it("is claimed by the reader's own moves: opening the terminal column, or choosing the sidebar's Explorer view", () => {
    const column = createTerminalExplorerSidebarStore(memoryStorage());
    const nav = createSidebarNavStore();

    claimExplorer("sidebar");
    column.setOpen(true);
    expect(get(explorerHome)).toBe("terminal");

    nav.setView("files");
    expect(get(explorerHome)).toBe("sidebar");

    // Closing the column or leaving for Git hands nothing over.
    column.setOpen(false);
    nav.setView("git");
    expect(get(explorerHome)).toBe("sidebar");

    column.toggle();
    expect(get(column).open).toBe(true);
    expect(get(explorerHome)).toBe("terminal");
    column.toggle();
    expect(get(explorerHome)).toBe("terminal");
  });

  it("gives the Explorer up in each host when the other claims it", () => {
    const sidebar = readFileSync(join(here, "../Sidebar.svelte"), "utf8");
    expect(sidebar).toMatch(/if \(\$explorerHome !== "terminal"\) return;\s*if \(untrack\(\(\) => sidebarView\) === "files"\) sidebarNavStore\.setView\("git"\);/);
    const panel = readFileSync(join(here, "../TerminalPanel.svelte"), "utf8");
    expect(panel).toMatch(/if \(\$explorerHome !== "sidebar"\) return;\s*untrack\(\(\) => \{\s*if \(section === "files"\) setSection\("shell"\);\s*if \(explorerPreferenceOpen\) terminalExplorerSidebar\.setOpen\(false\);/);
    expect(panel).toContain('if (next === "files") claimExplorer("terminal");');
    expect(panel).toContain("sidebarShowsExplorer: $sidebarExplorerDocked,");
  });
});
