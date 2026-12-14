import { describe, expect, it, vi } from "vitest";
import { createViewNavigation, type ViewNavigationDeps } from "./viewNavigation";
import type { RepoSession } from "./storeTypes";

function setup(disabled: string[]) {
  const applied: unknown[] = [];
  const invoke = vi.fn().mockResolvedValue({ text: "", truncated: false });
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
    invoke: invoke as never,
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
  /** Every patch applied so far, function patches read against the session. */
  const patches = () =>
    applied.map((patch) => (typeof patch === "function" ? patch(session) : patch) as Partial<RepoSession>);
  return { nav, applied, refuse, flush, invoke, patches };
}

describe("view navigation refuses closed doors", () => {
  it("refuses a disabled Tier 2 view once, leaving state alone", () => {
    const { nav, applied, refuse, flush } = setup(["view:insights"]);
    nav.setActiveTab("insights");
    expect(applied).toEqual([]);
    expect(flush).not.toHaveBeenCalled();
    expect(refuse).toHaveBeenCalledTimes(1);
    expect(refuse).toHaveBeenCalledWith("Insights");
  });

  it("refuses a disabled Tier 2 section, naming it", () => {
    const { nav, applied, refuse } = setup(["section:insights:coverage"]);
    nav.setActiveTab("insights", "coverage");
    nav.setViewSection("insights", "coverage");
    expect(applied).toEqual([]);
    expect(refuse).toHaveBeenCalledTimes(2);
    expect(refuse).toHaveBeenCalledWith("Insights → Coverage");
  });

  it("never refuses Tier 1 History & Diff doors even when listed in legacy disabledFeatures", async () => {
    const { nav, applied, refuse, invoke } = setup(["view:history", "section:history:diff"]);
    nav.setActiveTab("history");
    nav.inspectCommitInHistory("abc");
    await nav.selectFileDiff("a.ts");
    await nav.selectCommitFileDiff("abc", "a.ts");
    await nav.selectRangeDiff("a", "b");
    await nav.selectCompareFileDiff("a", "b", "a.ts");
    expect(refuse).not.toHaveBeenCalled();
    expect(invoke).toHaveBeenCalled();
    expect(applied.length).toBeGreaterThan(0);
  });

  it("still switches to History for a file diff when it is on", async () => {
    const { nav, patches } = setup([]);
    await nav.selectFileDiff("a.ts");
    expect(patches().some((patch) => patch.activeTab === "history")).toBe(true);
  });

  it("still opens what is on", () => {
    const { nav, applied, refuse } = setup(["view:code", "section:insights:coverage"]);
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
