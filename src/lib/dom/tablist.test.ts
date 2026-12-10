import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { handleTablistKeydown, isTablistKey, panelId, tabId, tabProps } from "./tablist";

const read = (path: string) =>
  readFileSync(new URL(`../components/${path}`, import.meta.url), "utf8");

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
  ];

  it.each(TABLISTS)("%s handles arrow keys", (file) => {
    const source = read(file);
    expect(source).toContain('role="tablist"');
    expect(source).toContain("handleTablistKeydown");
    expect(source).toContain("onkeydown={");
  });

  it.each(TABLISTS)("%s uses a roving tabindex", (file) => {
    const source = read(file);
    expect(source).toMatch(/tabindex=\{(props\.tabindex|isActive \? 0 : -1|active \? 0 : -1)\}/);
  });

  it.each(TABLISTS)("%s points its tabs at a panel", (file) => {
    expect(read(file)).toContain("aria-controls=");
  });

  it("has a real tabpanel for each of them", () => {
    // The defect: three tablists declared `role="tab"` and `aria-controls`
    // while no element in the app carried `role="tabpanel"` at all.
    expect(read("ViewSectionPanel.svelte")).toContain('role="tabpanel"');
    expect(read("FileViewer.svelte")).toContain('role="tabpanel"');
    expect(read("TaskBoard.svelte")).toContain('role="tabpanel"');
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

  it("announces the workspace strip as a nav landmark with aria-current and roving keys", () => {
    // The Workspace bar mixes surface buttons, collapsible group headers,
    // dirty previews, stack switchers, and close buttons — nesting non-tab
    // controls inside role="tablist" violates aria-required-children.
    const source = read("RepoTabBar.svelte");
    expect(source).toMatch(/<nav\b[^>]*aria-label="Workspace"/s);
    expect(source).toContain('aria-current={spec.open ? "page" : undefined}');
    expect(source).toContain('aria-current={tab.isActive && viewingRepo ? "page" : undefined}');
    expect(source).toContain('aria-current={info.hasActiveTab && viewingRepo ? "page" : undefined}');
    expect(source).toContain("handleTablistKeydown");
    expect(source).not.toContain('role="tablist"');
    expect(source).not.toContain('role="tab"');
  });

  it("announces the terminal sessions strip as a toolbar with aria-current and split groups", () => {
    // The Terminal sessions strip hosts split-open buttons, close buttons,
    // inline rename inputs, and split-group badges alongside session buttons,
    // so it is a toolbar with grouped split pairs rather than a tablist.
    const source = read("TerminalPanel.svelte");
    expect(source).toMatch(/role="toolbar"\s+aria-label="Terminal sessions"/);
    expect(source).toContain('aria-current={isActiveTab ? "true" : undefined}');
    expect(source).toMatch(/role="group"\s+aria-label=\{segLabel\}/);
    expect(source).not.toContain('role="tablist"');
    expect(source).not.toContain('role="tab"');
  });
});
