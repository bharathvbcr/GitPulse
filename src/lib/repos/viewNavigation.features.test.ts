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
    await nav.selectCompareDiff("a", "b", "three_dot");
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

describe("setAmending pre-fills HEAD commit message", () => {
  it("fetches HEAD commit body via cmd_get_commit_bodies when turning amend on with an empty draft", async () => {
    const headOid = "a".repeat(40);
    let draft = "";
    const invoke = vi.fn().mockResolvedValue([{ id: headOid, body: "Detailed commit body\n" }]);
    const session = {
      id: "s1",
      generation: 1,
      path: "/tmp/r",
      isAmending: false,
      branches: [{ name: "main", is_current: true, tip_commit_id: headOid, last_summary: "feat: headline" }],
      viewSections: {},
      activeTab: "work",
    } as unknown as RepoSession;
    const nav = createViewNavigation({
      invoke: invoke as never,
      options: { caseInsensitive: false },
      activeSession: () => session,
      applyToSession: (_id, _gen, patch) => {
        Object.assign(session, typeof patch === "function" ? patch(session) : patch);
        return true;
      },
      getOpenEpoch: () => 0,
      bumpOpenEpoch: () => 1,
      openRepo: vi.fn() as never,
      flushPersist: vi.fn(),
      commitDrafts: {
        read: () => draft,
        set: (value: string) => {
          draft = value;
        },
      },
    } satisfies ViewNavigationDeps);

    nav.setAmending(true);
    await Promise.resolve();
    await Promise.resolve();

    expect(invoke).toHaveBeenCalledWith("cmd_get_commit_bodies", {
      repoPath: "/tmp/r",
      commitIds: [headOid],
    });
    expect(draft).toBe("feat: headline\n\nDetailed commit body");
  });

  it("does not overwrite a non-empty commit draft when turning amend on", async () => {
    const headOid = "b".repeat(40);
    let draft = "already typed message";
    const invoke = vi.fn();
    const session = {
      id: "s1",
      generation: 1,
      path: "/tmp/r",
      isAmending: false,
      branches: [{ name: "main", is_current: true, tip_commit_id: headOid, last_summary: "old" }],
      viewSections: {},
      activeTab: "work",
    } as unknown as RepoSession;
    const nav = createViewNavigation({
      invoke: invoke as never,
      options: { caseInsensitive: false },
      activeSession: () => session,
      applyToSession: (_id, _gen, patch) => {
        Object.assign(session, typeof patch === "function" ? patch(session) : patch);
        return true;
      },
      getOpenEpoch: () => 0,
      bumpOpenEpoch: () => 1,
      openRepo: vi.fn() as never,
      flushPersist: vi.fn(),
      commitDrafts: {
        read: () => draft,
        set: (value: string) => {
          draft = value;
        },
      },
    } satisfies ViewNavigationDeps);

    nav.setAmending(true);
    await Promise.resolve();

    expect(invoke).not.toHaveBeenCalled();
    expect(draft).toBe("already typed message");
  });
});
