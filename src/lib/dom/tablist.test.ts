import { readFileSync } from "node:fs";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import RepoTabBar from "../components/RepoTabBar.svelte";
import { handleTablistKeydown, isTablistKey, panelId, tabId, tabProps } from "./tablist";

const read = (path: string) =>
  readFileSync(new URL(`../components/${path}`, import.meta.url), "utf8");

const readApp = () =>
  readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");

/** Extract all <button ...> and <input ...> opening tags inside an HTML fragment. */
function findInteractiveTags(html: string): { buttons: string[]; inputs: string[] } {
  const buttons = [...html.matchAll(/<button\b[^>]*>/g)].map((m) => m[0]);
  const inputs = [...html.matchAll(/<input\b[^>]*>/g)].map((m) => m[0]);
  return { buttons, inputs };
}

describe("tabProps", () => {
  it("keeps only the selected tab in the tab order", () => {
    // Every tab being tabbable is what makes a ten-tab strip cost ten presses
    // to step past; the arrow keys are how you move within a tablist.
    expect(tabProps("history", "graph", true).tabindex).toBe(0);
    expect(tabProps("history", "diff", false).tabindex).toBe(-1);
  });

  it("points each tab at the panel that exists for it", () => {
    const props = tabProps("history", "graph", true);
    expect(props["aria-controls"]).toBe(panelId("history", "graph"));
    expect(props.id).toBe(tabId("history", "graph"));
  });
});

describe("handleTablistKeydown", () => {
  it("moves with the horizontal arrows and wraps", () => {
    expect(handleTablistKeydown("ArrowRight", 0, 3)?.index).toBe(1);
    expect(handleTablistKeydown("ArrowRight", 2, 3)?.index).toBe(0);
    expect(handleTablistKeydown("ArrowLeft", 0, 3)?.index).toBe(2);
  });

  it("answers Home and End outright", () => {
    expect(handleTablistKeydown("Home", 2, 3)?.index).toBe(0);
    expect(handleTablistKeydown("End", 0, 3)?.index).toBe(2);
  });

  it("declines keys it does not own so the caller still sees them", () => {
    // A tablist that swallowed ArrowUp would break scrolling in the pane.
    for (const key of ["ArrowUp", "ArrowDown", "Enter", "a", "Tab"]) {
      expect(handleTablistKeydown(key, 0, 3), key).toBeNull();
      expect(isTablistKey(key)).toBe(false);
    }
  });

  it("declines when there are no tabs", () => {
    expect(handleTablistKeydown("ArrowRight", 0, 0)).toBeNull();
  });
});

describe("every tablist in the app implements the pattern it announces", () => {
  const TABLISTS: Array<[string, string]> = [
    ["ViewSectionTabs.svelte", "section switcher"],
    ["FileViewer.svelte", "open-file strip"],
    ["TaskBoard.svelte", "open-task strip"],
    ["RepoTabBar.svelte", "workspace strip"],
    ["TerminalPanel.svelte", "terminal sessions strip"],
  ];

  it.each(TABLISTS)("%s handles arrow keys", (file) => {
    const source = read(file);
    expect(source).toContain('role="tablist"');
    expect(source).toContain("handleTablistKeydown");
    expect(source).toContain("onkeydown={");
  });

  it.each(TABLISTS)("%s uses a roving tabindex", (file) => {
    const source = read(file);
    expect(source).toMatch(
      /(tabindex=\{(props\.tabindex|isActive \? 0 : -1|active \? 0 : -1)\}|=\s*tabProps\()/,
    );
  });

  it.each(TABLISTS)("%s points its tabs at a panel", (file) => {
    const source = read(file);
    expect(source.includes("aria-controls=") || source.includes("tabProps(")).toBe(true);
  });

  it("has a real tabpanel for each of them", () => {
    // The defect: tablists declared `role="tab"` and `aria-controls`
    // while no element in the app carried `role="tabpanel"` for them.
    expect(read("ViewSectionPanel.svelte")).toContain('role="tabpanel"');
    expect(read("FileViewer.svelte")).toContain('role="tabpanel"');
    expect(read("TaskBoard.svelte")).toContain('role="tabpanel"');
    expect(readApp()).toContain('role="tabpanel"');
    expect(read("TerminalPanel.svelte")).toContain('role="tabpanel"');
  });

  it("keeps RepoTabBar's Workspace tablist strictly to role='tab' buttons with zero non-tab buttons or inputs", () => {
    const source = read("RepoTabBar.svelte");
    // Every interactive button inside the snippets rendered in role="tablist"
    // must carry role="tab" (via tabProps); no non-tab <button> or <input>.
    for (const startMarker of [
      "{#snippet surfaceTab(",
      "{#snippet stackHead(",
      "{#snippet repoTab(",
    ]) {
      const start = source.indexOf(startMarker);
      const end = source.indexOf("{/snippet}", start);
      expect(start, startMarker).toBeGreaterThan(-1);
      expect(end, startMarker).toBeGreaterThan(start);
      const block = source.slice(start, end);
      expect(block).toContain("tabProps(");
      expect(block).not.toMatch(/<input\b/);
      const buttons = [...block.matchAll(/<button\b[\s\S]*?>/g)].map((m) => m[0]);
      expect(buttons.length).toBeGreaterThan(0);
      for (const btn of buttons) {
        expect(btn).toMatch(/\{\.\.\.\w+\}|tabProps\(/);
      }
    }

    // Sibling toolbar lives outside role="tablist".
    expect(source).toContain('role="toolbar"');
    expect(source).toContain('aria-label="Workspace tab actions"');

    // SSR verification: rendered Workspace tablist contains only role="tab" buttons and no inputs.
    const { body } = render(RepoTabBar);
    const tablistStart = body.indexOf('role="tablist"');
    const toolbarStart = body.indexOf('data-workspace-tab-actions');
    const dragZoneStart = body.indexOf('data-drag-zone');
    const tablistEnd = toolbarStart > tablistStart ? toolbarStart : dragZoneStart;
    expect(tablistStart).toBeGreaterThan(-1);
    expect(tablistEnd).toBeGreaterThan(tablistStart);
    const tablistHtml = body.slice(tablistStart, tablistEnd);
    const { buttons, inputs } = findInteractiveTags(tablistHtml);
    expect(inputs).toEqual([]);
    expect(buttons.length).toBeGreaterThan(0);
    for (const btn of buttons) {
      expect(btn).toContain('role="tab"');
      expect(btn).toContain("aria-controls=");
    }
  });

  it("keeps TerminalPanel's terminal sessions tablist strictly to role='tab' buttons and portals rename inputs outside", () => {
    const source = read("TerminalPanel.svelte");
    const tablistStart = source.indexOf('role="tablist"');
    const toolbarStart = source.indexOf('data-testid="terminal-tab-actions-toolbar"');
    expect(tablistStart).toBeGreaterThan(-1);
    expect(toolbarStart).toBeGreaterThan(tablistStart);

    // Inline tablist markup has zero <input> or non-tab <button> elements.
    const tablistBlock = source.slice(tablistStart, toolbarStart);
    expect(tablistBlock).not.toMatch(/<input\b/);
    expect(tablistBlock).not.toMatch(/<button\b/);

    // The session tab snippet rendered inside role="tablist" has only a single role="tab" button and no inputs.
    const snippetStart = source.indexOf("{#snippet tabItem(");
    const snippetEnd = source.indexOf("{/snippet}", snippetStart);
    expect(snippetStart).toBeGreaterThan(-1);
    expect(snippetEnd).toBeGreaterThan(snippetStart);
    const snippetBlock = source.slice(snippetStart, snippetEnd);
    expect(snippetBlock).toContain("tabProps(");
    expect(snippetBlock).not.toMatch(/<input\b/);
    const buttons = [...snippetBlock.matchAll(/<button\b[\s\S]*?>/g)].map((m) => m[0]);
    expect(buttons.length).toBe(1);
    expect(buttons[0]).toMatch(/\{\.\.\.\w+\}|tabProps\(/);

    // Sibling toolbar and portaled rename inputs live outside role="tablist" with accessible labels.
    const toolbarOpen = source.lastIndexOf("<div", toolbarStart);
    expect(toolbarOpen).toBeGreaterThan(tablistStart);
    expect(source.slice(toolbarOpen)).toContain('role="toolbar"');
    expect(source.slice(toolbarOpen)).toContain('data-terminal-inline-rename-popover');
    expect(source.slice(toolbarOpen)).toContain('aria-label="Rename terminal tab"');
    expect(source.slice(toolbarOpen)).toContain('aria-label="Rename terminal pair"');
  });

  it("names the section tablist by its display label, not its raw id", () => {
    // The old accessible name announced "work sections".
    const source = read("ViewSectionTabs.svelte");
    expect(source).toContain('aria-label="{groupLabel} sections"');
    expect(source).toContain("VIEW_REGISTRY[view].label");
  });

  it("announces the view switcher as navigation, and implements its keys", () => {
    // The views are destinations, each with sections of its own, so the
    // switcher is a nav whose current view carries aria-current. Only the
    // active view's sections are tabs: theirs are the only panels that exist.
    // A nested tablist inside a tablist would announce neither correctly.
    const source = read("ViewTabBar.svelte");
    // The nav landmark is row 2 of the header (ViewBar); the switcher inside
    // it is the group that carries aria-current.
    expect(read("ViewBar.svelte")).toContain('aria-label="Views"');
    expect(read("ViewBar.svelte")).toMatch(/<nav\b[^>]*\n?[^>]*aria-label="Views"/);
    expect(source).toContain('aria-current={active ? "page" : undefined}');
    expect(source).not.toContain('role="tablist"');
    expect(source).toContain("handleTablistKeydown");
    expect(source).toContain("onkeydown={onKeydown}");
    expect(source).toContain('event.key === "ArrowDown"');
  });
});
