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

  it("refuses the diff links that would jump into History, before reading anything", async () => {
    const { nav, applied, refuse, invoke } = setup(["view:history"]);
    await nav.selectCommitFileDiff("abc", "a.ts");
    await nav.selectRangeDiff("a", "b");
    await nav.selectCompareFileDiff("a", "b", "a.ts");
    expect(invoke).not.toHaveBeenCalled();
    expect(applied).toEqual([]);
    expect(refuse).toHaveBeenCalledTimes(3);
    expect(refuse).toHaveBeenCalledWith("History");
  });

  it("refuses them when only History → Diff is off, naming the section", async () => {
    const { nav, refuse, invoke } = setup(["section:history:diff"]);
    await nav.selectCommitFileDiff("abc", "a.ts");
    expect(invoke).not.toHaveBeenCalled();
    expect(refuse).toHaveBeenCalledWith("History → Diff");
  });

  it("refuses a file diff (the sidebar's file list) with the notice when History → Diff is off", async () => {
    const { nav, refuse, invoke, applied } = setup(["section:history:diff"]);
    await nav.selectFileDiff("a.ts");
    // Every caller shows the diff in History, so reading it would show nothing.
    expect(invoke).not.toHaveBeenCalled();
    expect(applied).toEqual([]);
    expect(refuse).toHaveBeenCalledWith("History → Diff");
  });

  it("still switches to History for a file diff when it is on", async () => {
    const { nav, patches } = setup([]);
    await nav.selectFileDiff("a.ts");
    expect(patches().some((patch) => patch.activeTab === "history")).toBe(true);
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

function setupStateful(disabled: string[] = []) {
  let session = {
    id: "s1",
    generation: 1,
    path: "/tmp/r",
    viewSections: {} as Record<string, string>,
    viewFocusTarget: null as RepoSession["viewFocusTarget"],
    activeTab: "work",
  } as unknown as RepoSession;
  const refuse = vi.fn();
  const flush = vi.fn();
  const nav = createViewNavigation({
    invoke: vi.fn() as never,
    options: { caseInsensitive: false },
    activeSession: () => session,
    applyToSession: (_id, _gen, patch) => {
      const next = typeof patch === "function" ? patch(session) : patch;
      session = { ...session, ...next };
      return true;
    },
    getOpenEpoch: () => 0,
    bumpOpenEpoch: () => 1,
    openRepo: vi.fn() as never,
    flushPersist: flush,
    disabledFeatures: () => disabled,
    refuseDoor: refuse,
  } satisfies ViewNavigationDeps);
  return { nav, getSession: () => session, refuse, flush };
}

describe("viewNavigation sub-section focus target", () => {
  it("stores viewFocusTarget when setActiveTab is called with opts.focus", () => {
    const { nav, getSession } = setupStateful();
    nav.setActiveTab("insights", "health", { focus: "host-load" });
    expect(getSession().activeTab).toBe("insights");
    expect(getSession().viewSections.insights).toBe("health");
    expect(getSession().viewFocusTarget).toEqual({
      tab: "insights",
      section: "health",
      target: "host-load",
    });
  });

  it("atomically reads and clears viewFocusTarget via consumeViewFocus", () => {
    const { nav, getSession, flush } = setupStateful();
    nav.setActiveTab("insights", "health", { focus: "terminal-incidents" });
    flush.mockClear();

    // Non-matching tab or section leaves the pending target untouched.
    expect(nav.consumeViewFocus("insights", "pulse")).toBeNull();
    expect(nav.consumeViewFocus("work", "health")).toBeNull();
    expect(getSession().viewFocusTarget).toEqual({
      tab: "insights",
      section: "health",
      target: "terminal-incidents",
    });

    // Matching tab and section atomically consumes and clears without persisting.
    expect(nav.consumeViewFocus("insights", "health")).toBe("terminal-incidents");
    expect(getSession().viewFocusTarget).toBeNull();
    expect(flush).not.toHaveBeenCalled();

    // Subsequent consume returns null.
    expect(nav.consumeViewFocus("insights", "health")).toBeNull();
  });

  it("clears any unconsumed viewFocusTarget on setActiveTab or setViewSection without focus", () => {
    const { nav, getSession } = setupStateful();
    nav.setActiveTab("insights", "health", { focus: "dependabot" });
    expect(getSession().viewFocusTarget?.target).toBe("dependabot");

    nav.setActiveTab("work");
    expect(getSession().viewFocusTarget).toBeNull();

    nav.setActiveTab("insights", "health", { focus: "code-scanning" });
    expect(getSession().viewFocusTarget?.target).toBe("code-scanning");

    // Even switching to the same section clears a pending focus target.
    nav.setViewSection("insights", "health");
    expect(getSession().viewFocusTarget).toBeNull();

    nav.setActiveTab("insights", "health", { focus: "host-load" });
    nav.setViewSection("insights", "pulse");
    expect(getSession().viewSections.insights).toBe("pulse");
    expect(getSession().viewFocusTarget).toBeNull();
  });

  it("leaves viewFocusTarget untouched when doorClosed blocks the transition", () => {
    const { nav, getSession, refuse, flush } = setupStateful(["section:insights:health"]);
    nav.setActiveTab("insights", "health", { focus: "host-load" });
    expect(refuse).toHaveBeenCalledWith("Insights → Health");
    expect(flush).not.toHaveBeenCalled();
    expect(getSession().activeTab).toBe("work");
    expect(getSession().viewFocusTarget).toBeNull();
  });
});
