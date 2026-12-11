import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import {
  CLOSABLE_TAB_SELECTOR,
  focusToolbarAfterClose,
  focusToolbarItemAt,
  handleTablistKeydown,
  handleToolbarKeydown,
  isTablistKey,
  panelId,
  tabId,
  tabProps,
} from "./tablist";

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

describe("handleToolbarKeydown", () => {
  it("moves horizontally with ArrowLeft, ArrowRight, Home, and End", () => {
    expect(handleToolbarKeydown("ArrowRight", 0, 3)).toEqual({ kind: "move", index: 1 });
    expect(handleToolbarKeydown("ArrowRight", 2, 3)).toEqual({ kind: "move", index: 0 });
    expect(handleToolbarKeydown("ArrowLeft", 0, 3)).toEqual({ kind: "move", index: 2 });
    expect(handleToolbarKeydown("Home", 2, 3)).toEqual({ kind: "move", index: 0 });
    expect(handleToolbarKeydown("End", 0, 3)).toEqual({ kind: "move", index: 2 });
  });

  it("returns close action on Delete and Backspace unless closable is false", () => {
    expect(handleToolbarKeydown("Delete", 1, 3)).toEqual({ kind: "close", index: 1 });
    expect(handleToolbarKeydown("Backspace", 2, 3)).toEqual({ kind: "close", index: 2 });
    expect(handleToolbarKeydown("Delete", 1, 3, { closable: false })).toBeNull();
    expect(handleToolbarKeydown("Backspace", 1, 3, { closable: false })).toBeNull();
    expect(handleToolbarKeydown("Delete", -1, 3)).toBeNull();
    expect(handleToolbarKeydown("Delete", 3, 3)).toBeNull();
  });

  it("ignores keys it does not own", () => {
    for (const key of ["ArrowUp", "ArrowDown", "Enter", " ", "Tab", "a"]) {
      expect(handleToolbarKeydown(key, 0, 3), key).toBeNull();
    }
  });
});

describe("focusToolbarItemAt and focusToolbarAfterClose", () => {
  const makeFakeEl = (name: string) => ({ name, focus: vi.fn() }) as unknown as HTMLElement;
  const makeContainer = (items: HTMLElement[]) =>
    ({
      focus: vi.fn(),
      querySelectorAll: vi.fn((selector: string) => (selector === CLOSABLE_TAB_SELECTOR ? items : [])),
    }) as unknown as HTMLElement;

  it("focuses the requested trigger index", () => {
    const items = [makeFakeEl("a"), makeFakeEl("b"), makeFakeEl("c")];
    const container = makeContainer(items);
    expect(focusToolbarItemAt(container, 1)).toBe(items[1]);
    expect(items[1].focus).toHaveBeenCalledTimes(1);
  });

  it("recovers focus to the next remaining tab after closing, or the last tab when closing the end", () => {
    const afterMiddleClose = [makeFakeEl("a"), makeFakeEl("c")];
    const container1 = makeContainer(afterMiddleClose);
    expect(focusToolbarAfterClose(container1, 1)).toBe(afterMiddleClose[1]);
    expect(afterMiddleClose[1].focus).toHaveBeenCalledTimes(1);

    const afterLastClose = [makeFakeEl("a"), makeFakeEl("b")];
    const container2 = makeContainer(afterLastClose);
    expect(focusToolbarAfterClose(container2, 2)).toBe(afterLastClose[1]);
    expect(afterLastClose[1].focus).toHaveBeenCalledTimes(1);
  });

  it("falls back to container or explicit fallback when the last tab closes", () => {
    const container = makeContainer([]);
    const fallback = makeFakeEl("fallback");
    expect(focusToolbarAfterClose(container, 0, CLOSABLE_TAB_SELECTOR, fallback)).toBe(fallback);
    expect(fallback.focus).toHaveBeenCalledTimes(1);

    expect(focusToolbarAfterClose(container, 0)).toBe(container);
    expect(container.focus).toHaveBeenCalledTimes(1);
  });
});

describe("every tablist in the app implements the pattern it announces", () => {
  const TABLISTS: Array<[string, string]> = [
    ["ViewSectionTabs.svelte", "section switcher"],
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

  it("has a real tabpanel for the section switcher", () => {
    expect(read("ViewSectionPanel.svelte")).toContain('role="tabpanel"');
  });

  it("migrates closable tab strips onto ClosableTabBar with toolbar semantics", () => {
    for (const file of ["RepoTabBar.svelte", "TerminalPanel.svelte", "FileViewer.svelte", "TaskBoard.svelte"]) {
      const source = read(file).replace(/<!--[\s\S]*?-->/g, "");
      expect(source, file).toContain("<ClosableTabBar");
      expect(source, file).toContain("<ClosableTabItem");
      expect(source, file).not.toContain('role="tablist"');
      expect(source, file).not.toContain('role="tab"');
    }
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
