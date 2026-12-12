import { describe, expect, it, vi, afterEach } from "vitest";
import {
  STORAGE_KEY_LAST_PATH,
  STORAGE_KEY_RECENT,
  STORAGE_KEY_WORKSPACE,
  STORAGE_KEY_WORKSPACE_BACKUP,
  WORKSPACE_VERSION,
  MAX_DETACHED_WINDOWS,
  loadMigrated,
  coalescePersistedWorkspace,
  loadPersistedWorkspace,
  memoryStorage,
  savePersistedWorkspace,
  workspaceToPersisted,
  isViewTab,
  migrateViewTab,
  retiredViewFor,
  RETIRED_VIEWS,
} from "./persist";
import { emptyWorkspace, openTab, setGroupColor, setTabColor, setTabGroup } from "./tabModel";

const opts = { caseInsensitive: true };

describe("persist workspace", () => {
  it("migrates last_repo + recents when v1 is missing", () => {
    const storage = memoryStorage({
      [STORAGE_KEY_LAST_PATH]: "/Users/acme/gitpulse/",
      [STORAGE_KEY_RECENT]: JSON.stringify(["/Users/acme/gitpulse", "/tmp/other", 12, ""]),
    });
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs).toHaveLength(1);
    expect(loaded.tabs[0].path).toBe("/Users/acme/gitpulse");
    expect(loaded.tabs[0].viewTab).toBe("work");
    expect(loaded.activePath).toBe("/Users/acme/gitpulse");
    expect(loaded.recents[0]).toBe("/Users/acme/gitpulse");
    expect(loaded.recents).toContain("/tmp/other");
    expect(loaded.recents).not.toContain("");
  });

  it("fails closed on corrupt JSON and still recovers recents", () => {
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: "{not-json",
      [STORAGE_KEY_RECENT]: "[]",
    });
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs).toEqual([]);
    expect(loaded.activePath).toBeNull();
  });

  it("folds a persisted repo view into Work, not Graph", () => {
    // Remotes, stash and submodules moved onto the Work screen. Unknown
    // and missing view ids also land on Work — Graph would open a surface
    // the user never chose.
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        tabs: [{ path: "/r/a", pinned: false, viewTab: "repo", searchQuery: "", selectedBranch: null }],
        activePath: "/r/a",
        recents: [],
        lastClosed: [],
      }),
    });
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs).toHaveLength(1);
    expect(loaded.tabs[0].viewTab).toBe("work");
  });

  it("lands a tab with no saved view on Work, not Graph", () => {
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        tabs: [{ path: "/r/a", pinned: false }],
        activePath: "/r/a",
        recents: [],
        lastClosed: [],
      }),
    });
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs).toHaveLength(1);
    expect(loaded.tabs[0].viewTab).toBe("work");
  });

  it("drops duplicate identities, invalid view tabs, and missing activePath", () => {
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        tabs: [
          { path: "/r/a/", pinned: true, viewTab: "nope", searchQuery: "feat:" },
          { path: "/r/a", pinned: false, viewTab: "diff" },
          { path: "\0bad", pinned: false },
          { path: "/r/b", pinned: false, viewTab: "blame", selectedBranch: "main" },
        ],
        activePath: "/r/missing",
        recents: ["/r/b", "/r/b/", "/r/a"],
        lastClosed: ["/r/z"],
      }),
    });
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs.map((tab) => tab.path)).toEqual(["/r/a", "/r/b"]);
    expect(loaded.tabs[0].pinned).toBe(true);
    expect(loaded.tabs[0].viewTab).toBe("work");
    // "blame" was a view, then a section of Code; it is a toggle on
    // Explorer's open file now, so the restored tab lands on Code's Explorer
    // — where the file it was blaming is still the selection.
    expect(loaded.tabs[1].viewTab).toBe("code");
    expect(loaded.tabs[1].viewSections?.code).toBe("explorer");
    expect(loaded.activePath).toBe("/r/a");
    expect(loaded.recents).toEqual(["/r/b", "/r/a"]);
  });

  it("round-trips workspace tabs and last-closed", () => {
    const first = openTab(emptyWorkspace(), "/r/a", opts);
    if (!first.ok) throw new Error("open");
    const second = openTab(first.workspace, "/r/b", opts);
    if (!second.ok) throw new Error("open");
    const persisted = workspaceToPersisted(second.workspace, {
      [first.id]: {
        activeTab: "history",
        viewSections: { history: "diff" },
        searchQuery: "author:ada",
        selectedBranch: "main",
      },
      [second.id]: { activeTab: "insights", searchQuery: "", selectedBranch: null },
    });
    const storage = memoryStorage();
    savePersistedWorkspace(storage, persisted);
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs.map((tab) => tab.path)).toEqual(["/r/a", "/r/b"]);
    expect(loaded.tabs[0].viewTab).toBe("history");
    // The lens survives the round trip too; a view restored without its
    // section shows the wrong pane, which reads as lost work.
    expect(loaded.tabs[0].viewSections).toEqual({ history: "diff" });
    expect(loaded.tabs[0].searchQuery).toBe("author:ada");
    expect(loaded.tabs[1].viewTab).toBe("insights");
    expect(loaded.activePath).toBe("/r/b");
    expect(JSON.parse(storage.getItem(STORAGE_KEY_RECENT) ?? "[]")).toEqual(["/r/b", "/r/a"]);
  });

  it("writes legacy keys BEFORE the workspace blob so a quota failure cannot desync them", () => {
    const persisted = workspaceToPersisted(
      (() => {
        const first = openTab(emptyWorkspace(), "/r/a", opts);
        if (!first.ok) throw new Error("open");
        return first.workspace;
      })(),
      {},
    );
    // Simulate a mid-write quota exhaustion on the authoritative blob.
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({ version: 1, tabs: [], activePath: null, recents: [], lastClosed: [] }),
    });
    const order: string[] = [];
    const baseSetItem = storage.setItem;
    storage.setItem = (key, value) => {
      if (key === STORAGE_KEY_WORKSPACE) {
        order.push(key);
        throw new Error("quota exceeded");
      }
      order.push(key);
      baseSetItem(key, value);
    };
    expect(() => savePersistedWorkspace(storage, persisted)).not.toThrow();
    // Legacy keys were attempted first; the blob write came last and failed.
    expect(order).toEqual([
      STORAGE_KEY_RECENT,
      STORAGE_KEY_LAST_PATH,
      STORAGE_KEY_WORKSPACE_BACKUP,
      STORAGE_KEY_WORKSPACE,
    ]);
    // The previous blob survives intact — the loader prefers it, so state
    // stays consistent rather than half-updated.
    expect(loadPersistedWorkspace(storage, opts).tabs).toEqual([]);
  });

  /// Regression (audit M12): the save outcome must be observable, so the
  /// store's dedup marker only advances past payloads that actually landed.
  it("reports success so a failed write can be retried", () => {
    const first = openTab(emptyWorkspace(), "/r/retry", opts);
    if (!first.ok) throw new Error("open");
    const persisted = workspaceToPersisted(first.workspace, {});

    const failing = memoryStorage();
    const baseSetItem = failing.setItem;
    failing.setItem = (key, value) => {
      if (key === STORAGE_KEY_WORKSPACE) throw new Error("quota");
      baseSetItem(key, value);
    };
    expect(savePersistedWorkspace(failing, persisted)).toBe(false);

    expect(savePersistedWorkspace(memoryStorage(), persisted)).toBe(true);
  });
});

describe("persist workspace migrations", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  const v1Blob = {
    version: 1,
    tabs: [{ path: "/r/a", pinned: true, viewTab: "diff", searchQuery: "feat:", selectedBranch: "main" }],
    activePath: "/r/a",
    recents: ["/r/a"],
    lastClosed: [],
  };

  it("passes a current-version blob through migration unchanged (validated, not trusted)", () => {
    const migrated = loadMigrated(structuredClone(v1Blob), opts);
    expect(migrated).toEqual(loadPersistedWorkspace(memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify(v1Blob),
    }), opts));
    // The fixture's `viewTab` is a retired id, so "unchanged" means the blob
    // is not rewritten by a migration step — not that a retired view survives
    // validation, which is exactly what sanitizing is for.
    expect(migrated?.tabs[0]).toMatchObject({
      path: "/r/a",
      pinned: true,
      viewTab: "history",
      viewSections: { history: "diff" },
    });
    expect(migrated?.version).toBe(WORKSPACE_VERSION);
  });

  it("applies registered migrations sequentially, feeding each step's output to the next", () => {
    // Two chained upgrade steps (v1->v2->v3) each rewrite the tab path; only
    // running BOTH in order can yield the final path.
    const migrations: Record<number, (blob: Record<string, unknown>) => Record<string, unknown>> = {
      1: (blob) => ({
        ...blob,
        version: 2,
        tabs: [{ ...(blob.tabs as Array<Record<string, unknown>>)[0], path: "/r/step-one" }],
      }),
      2: (blob) => ({
        ...blob,
        version: 3,
        tabs: [{ ...(blob.tabs as Array<Record<string, unknown>>)[0], path: "/r/step-two" }],
      }),
    };
    const migrated = loadMigrated({ ...v1Blob }, opts, migrations, 3);
    expect(migrated?.tabs.map((tab) => tab.path)).toEqual(["/r/step-two"]);
    expect(migrated?.activePath).toBe("/r/step-two");
  });

  it("rejects a blob whose version has no registered migration below target", () => {
    // A blob claiming version 0 with no step registered for it cannot be
    // upgraded; it must fall back rather than skip ahead.
    expect(loadMigrated({ ...v1Blob, version: 0 }, opts)).toBeNull();
    // A missing step mid-chain aborts too.
    expect(loadMigrated({ ...v1Blob }, opts, {}, 2)).toBeNull();
  });

  it("falls back to legacy recovery for a FUTURE version and warns exactly once", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({ ...v1Blob, version: 99 }),
      [STORAGE_KEY_RECENT]: JSON.stringify(["/r/legacy"]),
    });

    // Future blobs are never migrated down or wiped silently: the loader
    // ignores the blob but recovers what the legacy keys still hold.
    expect(loadPersistedWorkspace(storage, opts).tabs).toEqual([]);
    expect(loadPersistedWorkspace(storage, opts).recents).toEqual(["/r/legacy"]);
    expect(warn).toHaveBeenCalledTimes(1);
    expect(String(warn.mock.calls[0]?.[0])).toContain("99");
  });

  it("falls back silently for unreadable versions without touching the warn path", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({ ...v1Blob, version: "garbage" }),
    });
    expect(loadPersistedWorkspace(storage, opts).tabs).toEqual([]);
    expect(warn).not.toHaveBeenCalled();
  });

  it("treats a v1 blob with no tabs array like absent state (legacy recovery)", () => {
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({ version: 1, note: "half-written" }),
      [STORAGE_KEY_LAST_PATH]: "/r/recovered",
    });
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs.map((tab) => tab.path)).toEqual(["/r/recovered"]);
    expect(loaded.activePath).toBe("/r/recovered");
  });
});

describe("retired views", () => {
  it("lands every retired id on the surface that now shows its content", () => {
    // Not a loop for its own sake: each entry asserts that a restored session
    // finds the content it was left on, rather than the start screen.
    expect(migrateViewTab("repo")).toBe("work");
    expect(migrateViewTab("terminal")).toBe("work");
  });

  it("names the terminal as a dock, so the surface reopens and not just the view", () => {
    // Mapping `terminal` to Work alone would restore a session that had the
    // terminal open onto a Work screen with no terminal on it — the
    // retirement would read to the user as a deletion.
    expect(retiredViewFor("terminal")).toEqual({ tab: "work", dock: "terminal" });
    expect(retiredViewFor("repo")?.dock).toBeUndefined();
  });

  it("routes every retirement to a view this build actually registers", () => {
    // A retirement pointing at another retired id would strand the session
    // one hop short of anywhere real.
    for (const [id, retired] of Object.entries(RETIRED_VIEWS)) {
      expect(isViewTab(retired.tab), `${id} retires to an unregistered view`).toBe(true);
      expect(isViewTab(id), `${id} is both retired and registered`).toBe(false);
    }
  });

  it("treats an unknown or hostile id as unretired rather than guessing", () => {
    expect(retiredViewFor("nonsense")).toBeNull();
    expect(retiredViewFor(null)).toBeNull();
    expect(retiredViewFor(42)).toBeNull();
    // Prototype keys are not retirements: `Object.hasOwn` is what stops
    // "toString" resolving to a function and being read as a view record.
    expect(retiredViewFor("toString")).toBeNull();
    expect(retiredViewFor("constructor")).toBeNull();
    // Anything unknown still lands somewhere real.
    expect(migrateViewTab("nonsense")).toBe("work");
    expect(migrateViewTab(undefined)).toBe("work");
  });

  it("leaves a still-registered view untouched", () => {
    expect(migrateViewTab("history")).toBe("history");
    expect(migrateViewTab("insights")).toBe("insights");
  });

  it("restores a persisted terminal session onto Work rather than dropping the tab", () => {
    // End to end through the real loader: a workspace written by a build that
    // still had the Terminal view must come back with its repository intact.
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: WORKSPACE_VERSION,
        tabs: [{ path: "/r/one", pinned: false, viewTab: "terminal", searchQuery: "" }],
        activePath: "/r/one",
        recents: [],
        lastClosed: [],
      }),
    });
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs).toHaveLength(1);
    expect(loaded.tabs[0].path).toBe("/r/one");
    expect(loaded.tabs[0].viewTab).toBe("work");
  });

  it("round-trips tab groups and collapsed group states through persistence", () => {
    const ws = {
      tabs: [
        { id: "/r/one", path: "/r/one", pinned: false, group: "devtools" },
        { id: "/r/two", path: "/r/two", pinned: false, group: "devtools" },
        { id: "/r/three", path: "/r/three", pinned: false, group: null },
      ],
      activeId: "/r/one",
      recents: ["/r/one"],
      lastClosed: [],
      collapsedGroups: ["devtools"],
    };
    const persisted = workspaceToPersisted(ws, {});
    expect(persisted.tabs[0].group).toBe("devtools");
    expect(persisted.tabs[1].group).toBe("devtools");
    expect(persisted.tabs[2].group).toBeUndefined();
    expect(persisted.collapsedGroups).toEqual(["devtools"]);

    const storage = memoryStorage();
    savePersistedWorkspace(storage, persisted);
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs[0].group).toBe("devtools");
    expect(loaded.tabs[1].group).toBe("devtools");
    expect(loaded.tabs[2].group).toBeUndefined();
    expect(loaded.collapsedGroups).toEqual(["devtools"]);
  });

  it("round-trips tab colors and group colors and drops values outside the palette", () => {
    let ws = emptyWorkspace();
    const first = openTab(ws, "/r/one", opts);
    if (!first.ok) throw new Error("open");
    const second = openTab(first.workspace, "/r/two", opts, { activate: false });
    if (!second.ok) throw new Error("open");
    ws = setTabGroup(second.workspace, first.id, "devtools");
    ws = setTabGroup(ws, second.id, "devtools");
    ws = setTabColor(ws, first.id, "blue");
    ws = setGroupColor(ws, "devtools", "teal");

    const storage = memoryStorage();
    savePersistedWorkspace(storage, workspaceToPersisted(ws, {}, 2), [], opts);
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs.map((tab) => tab.color ?? null)).toEqual(["blue", null]);
    expect(loaded.groupColors).toEqual([{ group: "devtools", color: "teal" }]);

    const hostile = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        epoch: 1,
        tabs: [
          { path: "/r/one", pinned: false, group: "__proto__", color: "blue;background:url(javascript:alert(1))", viewTab: "work", searchQuery: "" },
          { path: "/r/two", pinned: false, group: "__proto__", color: "PINK", viewTab: "work", searchQuery: "" },
        ],
        activePath: "/r/one",
        recents: [],
        lastClosed: [],
        groupColors: {
          __proto__: { polluted: 1 },
        },
      }),
    });
    const sanitized = loadPersistedWorkspace(hostile, opts);
    expect(sanitized.tabs.map((tab) => tab.color ?? null)).toEqual([null, "pink"]);
    expect(sanitized.tabs.every((tab) => tab.group === "__proto__")).toBe(true);
    expect(sanitized.groupColors).toEqual([]);
    expect(({} as Record<string, unknown>).polluted).toBeUndefined();
  });

  it("keeps colors a same-epoch snapshot forgot and lets a newer epoch clear them", () => {
    let ws = emptyWorkspace();
    const first = openTab(ws, "/r/one", opts);
    if (!first.ok) throw new Error("open");
    const second = openTab(first.workspace, "/r/two", opts, { activate: false });
    if (!second.ok) throw new Error("open");
    ws = setTabGroup(second.workspace, first.id, "devtools");
    ws = setTabGroup(ws, second.id, "devtools");
    ws = setTabColor(ws, first.id, "blue");
    ws = setGroupColor(ws, "devtools", "teal");
    const saved = workspaceToPersisted(ws, {}, 4);

    const forgotten = workspaceToPersisted(
      { ...ws, tabs: ws.tabs.map((tab) => ({ ...tab, color: null })), groupColors: [] },
      {},
      4,
    );
    const kept = coalescePersistedWorkspace(saved, forgotten, opts);
    expect(kept.tabs.map((tab) => tab.color ?? null)).toEqual(["blue", null]);
    expect(kept.groupColors).toEqual([{ group: "devtools", color: "teal" }]);

    const cleared = coalescePersistedWorkspace(saved, { ...forgotten, epoch: 5 }, opts);
    expect(cleared.tabs.every((tab) => tab.color == null)).toBe(true);
    expect(cleared.groupColors).toEqual([]);
  });

  it("never overwrites a workspace blob written by a newer schema version", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const futureRaw = JSON.stringify({
      version: 99,
      epoch: 10,
      tabs: [{ path: "/r/future", pinned: true, viewTab: "work", searchQuery: "", selectedBranch: null }],
      activePath: "/r/future",
      recents: ["/r/future"],
      lastClosed: [],
      futureOnlyField: { keep: true },
    });
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: futureRaw,
      [STORAGE_KEY_RECENT]: JSON.stringify(["/r/legacy"]),
    });

    const first = openTab(emptyWorkspace(), "/r/downgraded", opts);
    if (!first.ok) throw new Error("open");
    const ok = savePersistedWorkspace(storage, workspaceToPersisted(first.workspace, {}, 1), [], opts);

    expect(ok).toBe(true);
    expect(storage.getItem(STORAGE_KEY_WORKSPACE)).toBe(futureRaw);
    expect(storage.getItem(STORAGE_KEY_WORKSPACE_BACKUP)).toBeNull();
    expect(storage.getItem(STORAGE_KEY_LAST_PATH)).toBe("/r/downgraded");
    expect(JSON.parse(storage.getItem(STORAGE_KEY_RECENT) ?? "[]")).toEqual(["/r/downgraded"]);
    warn.mockRestore();
  });

  it("round-trips detachedWindows without bumping WORKSPACE_VERSION", () => {
    const first = openTab(emptyWorkspace(), "/r/a", opts);
    if (!first.ok) throw new Error("open");
    const persisted = workspaceToPersisted(first.workspace, {}, 1, [
      {
        id: "waylode-popout-diff-1",
        kind: "diff",
        repoPath: "/r/a/",
        bounds: { x: 120.4, y: 80.6, width: 1180, height: 820, maximized: false },
      },
      {
        id: "waylode-popout-terminal-2",
        kind: "terminal",
        repoPath: null,
      },
    ]);
    expect(persisted.version).toBe(WORKSPACE_VERSION);
    expect(WORKSPACE_VERSION).toBe(1);

    const storage = memoryStorage();
    expect(savePersistedWorkspace(storage, persisted, [], opts)).toBe(true);
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.version).toBe(1);
    expect(loaded.detachedWindows).toEqual([
      {
        id: "waylode-popout-diff-1",
        kind: "diff",
        repoPath: "/r/a",
        bounds: { x: 120, y: 81, width: 1180, height: 820, maximized: false },
      },
      {
        id: "waylode-popout-terminal-2",
        kind: "terminal",
        repoPath: null,
      },
    ]);
  });

  it("sanitizes, deduplicates, caps detachedWindows, and rejects non-finite or undersized bounds", () => {
    const tooMany = Array.from({ length: MAX_DETACHED_WINDOWS + 5 }, (_, idx) => ({
      id: `waylode-popout-diff-${idx}`,
      kind: "diff",
      repoPath: `/r/repo-${idx}`,
    }));
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: JSON.stringify({
        version: 1,
        tabs: [{ path: "/r/a", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null }],
        activePath: "/r/a",
        recents: [],
        lastClosed: [],
        detachedWindows: [
          null,
          { id: "", kind: "diff", repoPath: "/r/a" },
          { id: "bad id with spaces", kind: "diff", repoPath: "/r/a" },
          { id: "waylode-popout-unknown-1", kind: "browser", repoPath: "/r/a" },
          { id: "waylode-popout-badpath-1", kind: "diff", repoPath: "\0bad" },
          {
            id: "waylode-popout-diff-0",
            kind: "diff",
            repoPath: "/r/first",
            bounds: { x: 10, y: 20, width: 100, height: 80, maximized: false },
          },
          {
            id: "waylode-popout-diff-0",
            kind: "terminal",
            repoPath: "/r/duplicate",
          },
          {
            id: "waylode-popout-terminal-nan",
            kind: "terminal",
            repoPath: "/r/second",
            bounds: { x: "NaN", y: 0, width: 960, height: 620, maximized: false },
          },
          ...tooMany,
        ],
      }),
    });

    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs).toHaveLength(1);
    expect(loaded.detachedWindows).toHaveLength(MAX_DETACHED_WINDOWS);
    // First valid entry for `waylode-popout-diff-0` wins; undersized bounds were dropped.
    expect(loaded.detachedWindows?.[0]).toEqual({
      id: "waylode-popout-diff-0",
      kind: "diff",
      repoPath: "/r/first",
    });
    // Non-finite bounds were dropped while preserving the window entry.
    expect(loaded.detachedWindows?.[1]).toEqual({
      id: "waylode-popout-terminal-nan",
      kind: "terminal",
      repoPath: "/r/second",
    });
  });

  it("falls back to workspace backup when primary JSON is corrupt while preserving detachedWindows", () => {
    const storage = memoryStorage({
      [STORAGE_KEY_WORKSPACE]: "{corrupt-json",
      [STORAGE_KEY_WORKSPACE_BACKUP]: JSON.stringify({
        version: 1,
        tabs: [{ path: "/r/a", pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null }],
        activePath: "/r/a",
        recents: ["/r/a"],
        lastClosed: [],
        detachedWindows: [
          {
            id: "waylode-popout-diff-bak",
            kind: "diff",
            repoPath: "/r/a",
            bounds: { x: 50, y: 60, width: 1180, height: 820, maximized: false },
          },
        ],
      }),
    });
    const loaded = loadPersistedWorkspace(storage, opts);
    expect(loaded.tabs.map((t) => t.path)).toEqual(["/r/a"]);
    expect(loaded.detachedWindows).toEqual([
      {
        id: "waylode-popout-diff-bak",
        kind: "diff",
        repoPath: "/r/a",
        bounds: { x: 50, y: 60, width: 1180, height: 820, maximized: false },
      },
    ]);
  });

  it("preserves detachedWindows on same-epoch snapshot and clears them when epoch advances", () => {
    const first = openTab(emptyWorkspace(), "/r/a", opts);
    if (!first.ok) throw new Error("open");
    const existing = workspaceToPersisted(first.workspace, {}, 3, [
      { id: "waylode-popout-diff-1", kind: "diff", repoPath: "/r/a" },
    ]);
    const sameEpochWithoutDetached = workspaceToPersisted(first.workspace, {}, 3);
    const preserved = coalescePersistedWorkspace(existing, sameEpochWithoutDetached, opts);
    expect(preserved.detachedWindows).toEqual([
      { id: "waylode-popout-diff-1", kind: "diff", repoPath: "/r/a" },
    ]);

    const nextEpochClosed = workspaceToPersisted(first.workspace, {}, 4, []);
    const cleared = coalescePersistedWorkspace(existing, nextEpochClosed, opts);
    expect(cleared.detachedWindows).toBeUndefined();
  });
});
