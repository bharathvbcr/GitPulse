import { describe, expect, it, vi } from "vitest";
import { createViewNavigation, type ViewNavigationDeps } from "./viewNavigation";
import type { RepoSession } from "./storeTypes";

function setup(disabled: string[]) {
  const applied: unknown[] = [];
  const refuse = vi.fn();
  const flush = vi.fn();
  const session = {
    id: "s1",
    generation: 1,
    path: "/tmp/r",
    viewSections: {},
    activeTab: "work",
  } as unknown as RepoSession;
  const nav = createViewNavigation({
    invoke: vi.fn() as never,
    options: { caseInsensitive: false },
    activeSession: () => session,
    applyToSession: (_id, _gen, patch) => {
      applied.push(patch);
      return true;
    },
    getOpenEpoch: () => 0,
    bumpOpenEpoch: () => 1,
    openRepo: vi.fn() as never,
    flushPersist: flush,
    disabledFeatures: () => disabled,
    refuseDoor: refuse,
  } satisfies ViewNavigationDeps);
  return { nav, applied, refuse, flush };
}

describe("view navigation refuses closed doors", () => {
  it("refuses a disabled view once, leaving state alone", () => {
    const { nav, applied, refuse, flush } = setup(["view:history"]);
    nav.setActiveTab("history");
    expect(applied).toEqual([]);
    expect(flush).not.toHaveBeenCalled();
    expect(refuse).toHaveBeenCalledTimes(1);
    expect(refuse).toHaveBeenCalledWith("History");
  });

  it("refuses a disabled section, naming it", () => {
    const { nav, applied, refuse } = setup(["section:insights:coverage"]);
    nav.setActiveTab("insights", "coverage");
    nav.setViewSection("insights", "coverage");
    expect(applied).toEqual([]);
    expect(refuse).toHaveBeenCalledTimes(2);
    expect(refuse).toHaveBeenCalledWith("Insights → Coverage");
  });

  it("refuses the links that jump into History", () => {
    const { nav, applied, refuse } = setup(["view:history"]);
    nav.inspectCommitInHistory("abc");
    void nav.previewUncommitted("/tmp/r");
    expect(applied).toEqual([]);
    expect(refuse).toHaveBeenCalledTimes(2);
  });

  it("still opens what is on", () => {
    const { nav, applied, refuse } = setup(["view:mavi", "section:insights:coverage"]);
    nav.setActiveTab("insights", "health");
    expect(refuse).not.toHaveBeenCalled();
    expect(applied).toHaveLength(1);
  });

  it("opens an enabled view when its remembered section is off, leaving the pick to the clamp", () => {
    const { nav, applied, refuse } = setup(["section:insights:coverage"]);
    nav.setActiveTab("insights");
    expect(refuse).not.toHaveBeenCalled();
    expect(applied).toHaveLength(1);
  });
});
