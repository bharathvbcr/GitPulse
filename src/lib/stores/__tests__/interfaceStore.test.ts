import { describe, it, expect, beforeEach, vi } from "vitest";
import { get } from "svelte/store";
import {
  BELL_ASKS_FOR_READER_REV,
  interfaceStore,
  migrateBellAsksForReader,
} from "../interfaceStore";
import { memoryStorage } from "../../repos/persist";
import { asksForReader } from "../../terminal/sessionActivity";

describe("interfaceStore", () => {
  it("selects one global surface and preserves unrelated terminal preferences", () => {
    // Whether the dock is OPEN is per repository tab and lives on the repo
    // session, not here; the terminal preferences that remain in this store
    // must still survive a surface switch.
    interfaceStore.setTerminalFontSize(18);
    interfaceStore.setGlobalSurface("tasks");
    expect(get(interfaceStore).globalSurface).toBe("tasks");
    interfaceStore.toggleFleet();
    expect(get(interfaceStore).globalSurface).toBe("fleet");
    interfaceStore.setFleetOpen(false);
    expect(get(interfaceStore).globalSurface).toBe("repository");
    expect(get(interfaceStore).terminalFontSize).toBe(18);
  });
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("defaults to showing the language bar and harness badges, and code-only percentage mode", () => {
    const prefs = get(interfaceStore);
    expect(prefs.showLanguageBar).toBe(true);
    expect(prefs.codePercentageMode).toBe("code-only");
    expect(prefs.showHarnessBadges).toBe(true);
  });

  it("updates code percentage mode between code-only and all, and reset restores default", () => {
    interfaceStore.setCodePercentageMode("all");
    expect(get(interfaceStore).codePercentageMode).toBe("all");
    interfaceStore.setCodePercentageMode("code-only");
    expect(get(interfaceStore).codePercentageMode).toBe("code-only");
    interfaceStore.setCodePercentageMode("all");
    interfaceStore.reset();
    expect(get(interfaceStore).codePercentageMode).toBe("code-only");
  });

  it("status icon is opt-in and resets with interface preferences", () => {
    expect(get(interfaceStore).showStatusIcon).toBe(false);
    interfaceStore.setShowStatusIcon(true);
    expect(get(interfaceStore).showStatusIcon).toBe(true);
    expect(get(interfaceStore).hideDockWhenClosed).toBe(true);
    expect(get(interfaceStore).statusIconCounts).toBe(false);
    interfaceStore.setHideDockWhenClosed(false);
    interfaceStore.setStatusIconCounts(true);
    expect(get(interfaceStore).hideDockWhenClosed).toBe(false);
    expect(get(interfaceStore).statusIconCounts).toBe(true);
    interfaceStore.reset();
    expect(get(interfaceStore).showStatusIcon).toBe(false);
    expect(get(interfaceStore).hideDockWhenClosed).toBe(true);
    expect(get(interfaceStore).statusIconCounts).toBe(false);
  });

  it("leaves quick-add drafting off until it is asked for, and resets with the board view", () => {
    // It changes what Return does and spends a model call, so it is opt-in.
    // A reader who never touches the segment never meets the model at all.
    expect(get(interfaceStore).taskQuickAddAssist).toBe(false);
    interfaceStore.setTaskQuickAddAssist(true);
    expect(get(interfaceStore).taskQuickAddAssist).toBe(true);
    // It is a board-level choice, so "Reset board view" means all of it.
    interfaceStore.resetTaskView();
    expect(get(interfaceStore).taskQuickAddAssist).toBe(false);
  });

  it("hides and re-shows the language bar independently", () => {
    interfaceStore.setShowLanguageBar(false);
    expect(get(interfaceStore).showLanguageBar).toBe(false);

    interfaceStore.setShowHarnessBadges(false);
    expect(get(interfaceStore).showHarnessBadges).toBe(false);
    expect(get(interfaceStore).showLanguageBar).toBe(false);

    interfaceStore.setShowLanguageBar(true);
    expect(get(interfaceStore).showLanguageBar).toBe(true);
    expect(get(interfaceStore).showHarnessBadges).toBe(false);
  });

  it("reset restores both defaults", () => {
    interfaceStore.setShowLanguageBar(false);
    interfaceStore.setShowHarnessBadges(false);
    interfaceStore.reset();
    const prefs = get(interfaceStore);
    expect(prefs.showLanguageBar).toBe(true);
    expect(prefs.showHarnessBadges).toBe(true);
  });

  it("defaults to showing graph avatars", () => {
    expect(get(interfaceStore).showGraphAvatars).toBe(true);
  });

  it("manages collapseInactiveGroupTabs preference", () => {
    expect(get(interfaceStore).collapseInactiveGroupTabs).toBe(false);
    interfaceStore.setCollapseInactiveGroupTabs(true);
    expect(get(interfaceStore).collapseInactiveGroupTabs).toBe(true);
    interfaceStore.toggleCollapseInactiveGroupTabs();
    expect(get(interfaceStore).collapseInactiveGroupTabs).toBe(false);
    interfaceStore.toggleCollapseInactiveGroupTabs();
    expect(get(interfaceStore).collapseInactiveGroupTabs).toBe(true);
    interfaceStore.reset();
    expect(get(interfaceStore).collapseInactiveGroupTabs).toBe(false);
  });

  it("manages collapseInactiveIncludeShells preference", () => {
    expect(get(interfaceStore).collapseInactiveIncludeShells).toBe(true);
    interfaceStore.setCollapseInactiveIncludeShells(false);
    expect(get(interfaceStore).collapseInactiveIncludeShells).toBe(false);
    interfaceStore.toggleCollapseInactiveIncludeShells();
    expect(get(interfaceStore).collapseInactiveIncludeShells).toBe(true);
    interfaceStore.toggleCollapseInactiveIncludeShells();
    expect(get(interfaceStore).collapseInactiveIncludeShells).toBe(false);
    interfaceStore.reset();
    expect(get(interfaceStore).collapseInactiveIncludeShells).toBe(true);
  });

  it("toggles graph avatars via setter and toggle, preserving other prefs", () => {
    interfaceStore.setShowLanguageBar(false);
    interfaceStore.setShowGraphAvatars(false);
    let prefs = get(interfaceStore);
    expect(prefs.showGraphAvatars).toBe(false);
    expect(prefs.showLanguageBar).toBe(false);

    interfaceStore.toggleGraphAvatars();
    prefs = get(interfaceStore);
    expect(prefs.showGraphAvatars).toBe(true);
    expect(prefs.showLanguageBar).toBe(false);

    interfaceStore.toggleGraphAvatars();
    expect(get(interfaceStore).showGraphAvatars).toBe(false);
  });

  it("reset restores the avatar default too", () => {
    interfaceStore.setShowGraphAvatars(false);
    interfaceStore.reset();
    expect(get(interfaceStore).showGraphAvatars).toBe(true);
  });

  it("shows GitHub profile pictures by default and persists the opt-out", () => {
    expect(get(interfaceStore).showGithubAvatars).toBe(true);
    interfaceStore.setShowGithubAvatars(false);
    expect(get(interfaceStore).showGithubAvatars).toBe(false);
    interfaceStore.reset();
    expect(get(interfaceStore).showGithubAvatars).toBe(true);
  });

  it("customizes graph width without changing the other interface prefs", () => {
    interfaceStore.setShowLanguageBar(false);
    interfaceStore.setGraphWidthMode("wide");
    expect(get(interfaceStore)).toMatchObject({
      showLanguageBar: false,
      showGraphAvatars: true,
      graphWidthMode: "wide",
    });

    interfaceStore.setGraphWidthMode("full");
    expect(get(interfaceStore).graphWidthMode).toBe("full");
  });

  it("reset restores the balanced graph width", () => {
    interfaceStore.setGraphWidthMode("full");
    interfaceStore.reset();
    expect(get(interfaceStore).graphWidthMode).toBe("balanced");
  });

  it("manages font zoom scale and clamps properly", () => {
    expect(get(interfaceStore).uiFontScale).toBe(1.0);
    interfaceStore.zoomIn();
    expect(get(interfaceStore).uiFontScale).toBe(1.05);

    interfaceStore.zoomOut();
    expect(get(interfaceStore).uiFontScale).toBe(1.0);

    interfaceStore.setFontScale(1.3);
    expect(get(interfaceStore).uiFontScale).toBe(1.3);

    interfaceStore.resetZoom();
    expect(get(interfaceStore).uiFontScale).toBe(1.0);
  });

  it("manages coach mark dismissals", () => {
    expect(get(interfaceStore).seenCoachMarks).toEqual({});
    interfaceStore.dismissCoachMark("palette");
    expect(get(interfaceStore).seenCoachMarks["palette"]).toBe(true);

    interfaceStore.resetCoachMarks();
    expect(get(interfaceStore).seenCoachMarks).toEqual({});
  });

  it("leaves the release check opt-in by default", () => {
    interfaceStore.reset();
    const prefs = get(interfaceStore);
    expect(prefs.checkForUpdates).toBe(false);
    expect(prefs.lastUpdateCheckAt).toBe(0);
    expect(prefs.dismissedUpdateVersion).toBe("");
  });

  it("leaves automatic coverage generation opt-in by default", () => {
    // This one runs the repository's own test suites and writes artifacts
    // into the working tree; it must never be on unless the user said so.
    interfaceStore.reset();
    expect(get(interfaceStore).autoRunCoverage).toBe(false);
  });

  it("checks GitHub alerts on launch by default", () => {
    interfaceStore.reset();
    expect(get(interfaceStore).autoScanGithubAlerts).toBe(true);
    interfaceStore.setAutoScanGithubAlerts(false);
    expect(get(interfaceStore).autoScanGithubAlerts).toBe(false);
    interfaceStore.reset();
    expect(get(interfaceStore).autoScanGithubAlerts).toBe(true);
  });

  it("starts with the Fleet dashboard closed", () => {
    interfaceStore.reset();
    expect(get(interfaceStore).globalSurface).toBe("repository");
  });

  it("opens, closes and toggles the Fleet dashboard", () => {
    interfaceStore.reset();
    interfaceStore.setFleetOpen(true);
    expect(get(interfaceStore).globalSurface).toBe("fleet");
    interfaceStore.toggleFleet();
    expect(get(interfaceStore).globalSurface).toBe("repository");
    interfaceStore.toggleFleet();
    expect(get(interfaceStore).globalSurface).toBe("fleet");
    interfaceStore.setFleetOpen(false);
    expect(get(interfaceStore).globalSurface).toBe("repository");
  });

  it("opens and closes the Agents surface, and remembers its filter", () => {
    interfaceStore.reset();
    interfaceStore.setAgentsOpen(true);
    expect(get(interfaceStore).globalSurface).toBe("agents");
    interfaceStore.setAgentsFilter("attention");
    interfaceStore.toggleAgentsColumn("changes");
    expect(get(interfaceStore).agentsFilter).toBe("attention");
    expect(get(interfaceStore).agentsHiddenColumns).toEqual(["changes"]);
    interfaceStore.showAllAgentsColumns();
    expect(get(interfaceStore).agentsHiddenColumns).toEqual([]);
    interfaceStore.setAgentsOpen(false);
    expect(get(interfaceStore).globalSurface).toBe("repository");
  });

  it("opens and closes the Tasks surface without toggling", () => {
    interfaceStore.reset();
    interfaceStore.setTasksOpen(true);
    expect(get(interfaceStore).globalSurface).toBe("tasks");
    interfaceStore.setTasksOpen(true);
    expect(get(interfaceStore).globalSurface).toBe("tasks");
    interfaceStore.setTasksOpen(false);
    expect(get(interfaceStore).globalSurface).toBe("repository");
  });

  it("persists the Fleet surface across a reload", async () => {
    // Fleet lives here rather than in the workspace blob precisely so it can
    // be remembered without bumping that schema version — which would make an
    // older build fall back to its legacy keys and lose the user's tabs.
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({ fleetOpen: true }),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const reloaded = (await import("../interfaceStore")).interfaceStore;
      expect(get(reloaded).globalSurface).toBe("fleet");
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("opens Fleet Pulse by default, and remembers being closed", () => {
    // The panel is the answer to "what changed", so it opens; a reader who
    // shuts it has said they want the grid, and must not get it back tomorrow.
    expect(get(interfaceStore).fleetPulseOpen).toBe(true);
    interfaceStore.toggleFleetPulse();
    expect(get(interfaceStore).fleetPulseOpen).toBe(false);
  });

  it("shows every column until one is hidden", () => {
    expect(get(interfaceStore).fleetHiddenColumns).toEqual([]);
    interfaceStore.toggleFleetColumn("storage");
    expect(get(interfaceStore).fleetHiddenColumns).toEqual(["storage"]);
    interfaceStore.toggleFleetColumn("health");
    expect(get(interfaceStore).fleetHiddenColumns).toEqual(["storage", "health"]);
    interfaceStore.toggleFleetColumn("storage");
    expect(get(interfaceStore).fleetHiddenColumns).toEqual(["health"]);
  });

  it("brings everything back in one action", () => {
    // Hiding columns one at a time and having to unhide them one at a time is
    // how a reader ends up with a grid missing a column they forgot about.
    for (const key of ["storage", "health", "coverage"]) interfaceStore.toggleFleetColumn(key);
    interfaceStore.showAllFleetColumns();
    expect(get(interfaceStore).fleetHiddenColumns).toEqual([]);
  });

  it("toggles density without touching anything else", () => {
    interfaceStore.toggleFleetColumn("storage");
    interfaceStore.toggleFleetCompact();
    expect(get(interfaceStore).fleetCompact).toBe(true);
    expect(get(interfaceStore).fleetHiddenColumns).toEqual(["storage"]);
    interfaceStore.toggleFleetCompact();
    expect(get(interfaceStore).fleetCompact).toBe(false);
  });

  it("refuses an unbounded or non-string column list from storage", async () => {
    // A corrupt blob must not be able to grow the hidden set without limit, or
    // put non-strings where the grid will look keys up.
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({
          fleetHiddenColumns: [
            ...Array.from({ length: 500 }, (_, i) => `col-${i}`),
            42,
            null,
            "",
            "storage",
            "storage",
          ],
        }),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const reloaded = (await import("../interfaceStore")).interfaceStore;
      const hidden = get(reloaded).fleetHiddenColumns;
      expect(hidden.length).toBeLessThanOrEqual(32);
      expect(hidden.every((key) => typeof key === "string" && key !== "")).toBe(true);
      expect(new Set(hidden).size).toBe(hidden.length);
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("honours an explicit stored false for GitHub launch scans", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const load = async (stored: unknown) => {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({ autoScanGithubAlerts: stored }),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      return get((await import("../interfaceStore")).interfaceStore).autoScanGithubAlerts;
    };
    try {
      expect(await load(false)).toBe(false);
      expect(await load(true)).toBe(true);
      // Missing or corrupt values follow the default (on), not coverage's
      // fail-closed-off rule: turning this off is opt-out, not opt-in.
      expect(await load(undefined)).toBe(true);
      expect(await load("no")).toBe(true);
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else delete (globalThis as { window?: unknown }).window;
      vi.resetModules();
    }
  });

  it("leaves a terminal bell opt-in by default, and the setter drives asksForReader", () => {
    expect(get(interfaceStore).bellAsksForReader).toBe(false);
    expect(get(interfaceStore).bellAsksForReaderRev).toBe(BELL_ASKS_FOR_READER_REV);
    expect(asksForReader("signalled")).toBe(false);
    expect(asksForReader("needs-you")).toBe(true);
    expect(asksForReader("error")).toBe(true);
    try {
      interfaceStore.setBellAsksForReader(true);
      expect(get(interfaceStore).bellAsksForReader).toBe(true);
      expect(asksForReader("signalled")).toBe(true);
      interfaceStore.setBellAsksForReader(false);
      expect(get(interfaceStore).bellAsksForReader).toBe(false);
      expect(asksForReader("signalled")).toBe(false);
      interfaceStore.setBellAsksForReader(true);
      interfaceStore.reset();
      expect(get(interfaceStore).bellAsksForReader).toBe(false);
      expect(get(interfaceStore).bellAsksForReaderRev).toBe(BELL_ASKS_FOR_READER_REV);
      expect(asksForReader("signalled")).toBe(false);
    } finally {
      interfaceStore.reset();
    }
  });

  it("reconciles migrateBellAsksForReader against the opt-in revision", () => {
    for (const rev of [undefined, 0, "1", Number.NaN, -1, null]) {
      expect(migrateBellAsksForReader(true, rev), `rev: ${String(rev)}`).toBe(false);
    }
    expect(migrateBellAsksForReader(true, BELL_ASKS_FOR_READER_REV)).toBe(true);
    expect(migrateBellAsksForReader(true, BELL_ASKS_FOR_READER_REV + 1)).toBe(true);
    for (const bad of [false, "true", 1, "yes", "no", 0, {}, [], null, undefined]) {
      expect(migrateBellAsksForReader(bad, undefined), `bad@undef: ${JSON.stringify(bad)}`).toBe(false);
      expect(migrateBellAsksForReader(bad, BELL_ASKS_FOR_READER_REV), `bad@cur: ${JSON.stringify(bad)}`).toBe(false);
    }
  });

  it("reconciles pre-revision stored true once at load and preserves deliberate opt-ins", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const load = async (stored: Record<string, unknown>) => {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify(stored),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const fresh = await import("../interfaceStore");
      const activity = await import("../../terminal/sessionActivity");
      // The flag must already be set when the store is created, before any
      // subscriber or setter runs.
      return {
        pref: get(fresh.interfaceStore).bellAsksForReader,
        asks: activity.asksForReader("signalled"),
        store: fresh.interfaceStore,
        storage,
      };
    };
    try {
      // Old default persisted without the opt-in revision moves to false once.
      const preRev = await load({ bellAsksForReader: true });
      expect([preRev.pref, preRev.asks]).toEqual([false, false]);

      // Turning the opt-in on writes BELL_ASKS_FOR_READER_REV and survives reload.
      preRev.store.setBellAsksForReader(true);
      preRev.store.flush();
      expect(JSON.parse(preRev.storage.getItem("gitpulse_interface_prefs") ?? "{}")).toMatchObject({
        bellAsksForReader: true,
        bellAsksForReaderRev: BELL_ASKS_FOR_READER_REV,
      });

      const optedIn = await load({
        bellAsksForReader: true,
        bellAsksForReaderRev: BELL_ASKS_FOR_READER_REV,
      });
      expect([optedIn.pref, optedIn.asks]).toEqual([true, true]);

      const optedOut = await load({
        bellAsksForReader: false,
        bellAsksForReaderRev: BELL_ASKS_FOR_READER_REV,
      });
      expect([optedOut.pref, optedOut.asks]).toEqual([false, false]);

      for (const stored of [
        {},
        { bellAsksForReader: "true", bellAsksForReaderRev: BELL_ASKS_FOR_READER_REV },
        { bellAsksForReader: 1, bellAsksForReaderRev: BELL_ASKS_FOR_READER_REV },
        { bellAsksForReader: "no" },
        { bellAsksForReader: 0 },
      ]) {
        const res = await load(stored);
        expect([res.pref, res.asks], JSON.stringify(stored)).toEqual([false, false]);
      }
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("toggles automatic coverage generation", () => {
    interfaceStore.setAutoRunCoverage(true);
    expect(get(interfaceStore).autoRunCoverage).toBe(true);
    interfaceStore.setAutoRunCoverage(false);
    expect(get(interfaceStore).autoRunCoverage).toBe(false);
  });

  it("refuses to opt a user in from a corrupt stored value", async () => {
    // Anything other than an explicit `true` leaves it off: a partially
    // written blob must not start test suites on the next launch. Prefs are
    // read once when the store is created, so each case needs a fresh module
    // reading a fresh blob. The suite runs without a DOM, so `window` is
    // stubbed with the in-memory storage the app already uses in tests.
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const load = async (stored: unknown) => {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({ autoRunCoverage: stored }),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      return get((await import("../interfaceStore")).interfaceStore).autoRunCoverage;
    };
    try {
      for (const stored of ["true", 1, "yes", {}, [], null]) {
        expect(await load(stored), `stored: ${JSON.stringify(stored)}`).toBe(false);
      }
      // The control: an explicit `true` does opt in, so the cases above are
      // not passing merely because the reader ignores the field.
      expect(await load(true)).toBe(true);
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else delete (globalThis as { window?: unknown }).window;
      vi.resetModules();
    }
  });

  it("toggles the release check and records completed checks", () => {
    interfaceStore.setCheckForUpdates(true);
    expect(get(interfaceStore).checkForUpdates).toBe(true);

    interfaceStore.markUpdateChecked(1_700_000_000_000);
    expect(get(interfaceStore).lastUpdateCheckAt).toBe(1_700_000_000_000);
  });

  it("clears a dismissal when the check is turned off", () => {
    // Re-enabling later must report honestly rather than stay silent about a
    // version dismissed under settings the user has since changed.
    interfaceStore.setCheckForUpdates(true);
    interfaceStore.dismissUpdateVersion("1.2.3");
    expect(get(interfaceStore).dismissedUpdateVersion).toBe("1.2.3");

    interfaceStore.setCheckForUpdates(false);
    expect(get(interfaceStore).dismissedUpdateVersion).toBe("");
  });

  it("keeps a dismissal across an unrelated toggle-on", () => {
    interfaceStore.setCheckForUpdates(true);
    interfaceStore.dismissUpdateVersion("1.2.3");
    interfaceStore.setCheckForUpdates(true);
    expect(get(interfaceStore).dismissedUpdateVersion).toBe("1.2.3");
  });
});

describe("interfaceStore chrome preferences", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("starts with every piece of chrome present", () => {
    // Defaults must not quietly hide anything: a fresh install shows the
    // whole frame, and decluttering is something the user chooses.
    const prefs = get(interfaceStore);
    expect(prefs.hiddenViews).toEqual([]);
    expect(prefs.statusBarMode).toBe("full");
    expect(prefs.autoHideRepoTabs).toBe(false);
    expect(prefs.diagnosticsButton).toBe("always");
  });

  it("sets each chrome preference without disturbing the others", () => {
    interfaceStore.setStatusBarMode("hidden");
    interfaceStore.setAutoHideRepoTabs(true);
    interfaceStore.setDiagnosticsButton("issues");
    const prefs = get(interfaceStore);
    expect(prefs.statusBarMode).toBe("hidden");
    expect(prefs.autoHideRepoTabs).toBe(true);
    expect(prefs.diagnosticsButton).toBe("issues");
    // Untouched neighbours from other sections stay put.
    expect(prefs.showLanguageBar).toBe(true);
    expect(prefs.uiFontScale).toBe(1.0);
  });

  it("hides and re-shows individual views without duplicating entries", () => {
    interfaceStore.setViewHidden("code", true);
    interfaceStore.setViewHidden("code", true);
    interfaceStore.setViewHidden("insights", true);
    expect(get(interfaceStore).hiddenViews).toEqual(["code", "insights"]);

    interfaceStore.setViewHidden("code", false);
    expect(get(interfaceStore).hiddenViews).toEqual(["insights"]);

    // Un-hiding something that was never hidden is a no-op, not an error.
    interfaceStore.setViewHidden("work", false);
    expect(get(interfaceStore).hiddenViews).toEqual(["insights"]);

    interfaceStore.showAllViews();
    expect(get(interfaceStore).hiddenViews).toEqual([]);
  });

  it("reset restores the chrome defaults and cannot poison them", () => {
    interfaceStore.setViewHidden("code", true);
    interfaceStore.setStatusBarMode("minimal");
    interfaceStore.reset();
    expect(get(interfaceStore).hiddenViews).toEqual([]);
    expect(get(interfaceStore).statusBarMode).toBe("full");

    // A second cycle proves the first reset handed out its own array rather
    // than the module-level default everyone would then share.
    interfaceStore.setViewHidden("insights", true);
    interfaceStore.reset();
    expect(get(interfaceStore).hiddenViews).toEqual([]);
  });

  it("falls back rather than trusting a corrupt chrome blob", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const load = async (stored: Record<string, unknown>) => {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify(stored),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      return get((await import("../interfaceStore")).interfaceStore);
    };
    try {
      const bad = await load({
        statusBarMode: "off",
        diagnosticsButton: "errors",
        hiddenViews: ["code", "blame", "not-a-view", 7, null],
        showHeaderActionLabels: "no",
        autoHideRepoTabs: 1,
        showWalkthroughButton: true,
      });
      expect(bad.statusBarMode).toBe("full");
      expect(bad.diagnosticsButton).toBe("always");
      // "blame" is a retired view id: it survives in old preference blobs and
      // must be dropped like any other non-view, or the preference would name
      // something the header can never list.
      expect(bad.hiddenViews).toEqual(["code"]);
      expect(bad.autoHideRepoTabs).toBe(false);
      // showWalkthroughButton is retired along with the header's Walkthrough
      // pill. Every upgraded profile still carries it, so the reader must drop
      // it rather than carry a preference no control can change back.
      expect(bad).not.toHaveProperty("showWalkthroughButton");
      // showHeaderActionLabels is the boolean this preference was stored as
      // before the header was rebuilt. A malformed one says nothing, so it
      // falls back to Automatic, and the old key is never carried forward.
      expect(bad.headerLabels).toBe("auto");
      expect(bad).not.toHaveProperty("showHeaderActionLabels");

      // The control: valid values do survive, so the cases above are not
      // passing because the reader ignores these fields.
      const good = await load({
        statusBarMode: "minimal",
        diagnosticsButton: "issues",
        hiddenViews: ["insights"],
        autoHideRepoTabs: true,
      });
      expect(good.statusBarMode).toBe("minimal");
      expect(good.diagnosticsButton).toBe("issues");
      expect(good.hiddenViews).toEqual(["insights"]);
      expect(good.autoHideRepoTabs).toBe(true);
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else delete (globalThis as { window?: unknown }).window;
      vi.resetModules();
    }
  });

  it("brings the header label choice back from the key it was stored under", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const load = async (stored: Record<string, unknown>) => {
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: memoryStorage({ gitpulse_interface_prefs: JSON.stringify(stored) }) },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      return get((await import("../interfaceStore")).interfaceStore);
    };
    try {
      // `false` was a deliberate "no words": it comes back as Icons only.
      expect((await load({ showHeaderActionLabels: false })).headerLabels).toBe("icons");
      // `true` was the shipped default, which Automatic already is.
      expect((await load({ showHeaderActionLabels: true })).headerLabels).toBe("auto");
      // A profile written after the migration carries the new key, and it wins
      // over a stale old one that is still lying in the same blob.
      expect((await load({ headerLabels: "icons" })).headerLabels).toBe("icons");
      expect((await load({ headerLabels: "auto", showHeaderActionLabels: false })).headerLabels).toBe("auto");
      // Neither key, or a value no control can produce: the default.
      expect((await load({})).headerLabels).toBe("auto");
      expect((await load({ headerLabels: "words" })).headerLabels).toBe("auto");
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else delete (globalThis as { window?: unknown }).window;
      vi.resetModules();
    }
  });
});

describe("interfaceStore header labels", () => {
  it("stamps the document for Icons only and clears it for Automatic and on reset", async () => {
    const attributes = new Map<string, string>();
    const root = {
      setAttribute: (name: string, value: string) => void attributes.set(name, value),
      removeAttribute: (name: string) => void attributes.delete(name),
      style: { setProperty: () => {}, removeProperty: () => {} },
      classList: { toggle: () => false, add: () => {}, remove: () => {}, contains: () => false },
    };
    const restore = Object.getOwnPropertyDescriptor(globalThis, "document");
    Object.defineProperty(globalThis, "document", {
      value: { documentElement: root },
      configurable: true,
      writable: true,
    });
    try {
      vi.resetModules();
      const { interfaceStore: store } = await import("../interfaceStore");
      expect(get(store).headerLabels).toBe("auto");
      expect(attributes.has("data-header-labels")).toBe(false);
      store.setHeaderLabels("icons");
      expect(get(store).headerLabels).toBe("icons");
      expect(attributes.get("data-header-labels")).toBe("icons");
      store.setHeaderLabels("auto");
      expect(attributes.has("data-header-labels")).toBe(false);
      store.setHeaderLabels("icons");
      store.reset();
      expect(attributes.has("data-header-labels")).toBe(false);
    } finally {
      if (restore) Object.defineProperty(globalThis, "document", restore);
      else delete (globalThis as { document?: unknown }).document;
      vi.resetModules();
    }
  });
});

describe("interfaceStore display preferences", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("ships the accent, motion, timestamp, diff and tab defaults", () => {
    // Every one of these is additive: a fresh install must render exactly
    // what it rendered before the settings existed.
    expect(get(interfaceStore)).toMatchObject({
      accent: "blue",
      reduceMotion: false,
      timestampStyle: "relative",
      diffLayout: "unified",
      diffWordWrap: false,
      diffSyntaxHighlight: true,
      diffIgnoreWhitespace: false,
      tabWidth: 8,
    });
  });

  it("sets each one without disturbing its neighbours", () => {
    interfaceStore.setAccent("teal");
    interfaceStore.setReduceMotion(true);
    interfaceStore.setTimestampStyle("absolute");
    interfaceStore.setDiffLayout("split");
    interfaceStore.setDiffWordWrap(true);
    interfaceStore.setDiffSyntaxHighlight(false);
    interfaceStore.setDiffIgnoreWhitespace(true);
    interfaceStore.setTabWidth(4);

    expect(get(interfaceStore)).toMatchObject({
      accent: "teal",
      reduceMotion: true,
      timestampStyle: "absolute",
      diffLayout: "split",
      diffWordWrap: true,
      diffSyntaxHighlight: false,
      diffIgnoreWhitespace: true,
      tabWidth: 4,
      // Untouched by any of the above.
      showLanguageBar: true,
      graphWidthMode: "balanced",
    });
  });

  it("restores every one of them on reset", () => {
    // "Restore defaults" has to mean the whole page, not the panel that
    // happened to be open when the button was added.
    interfaceStore.setAccent("rose");
    interfaceStore.setReduceMotion(true);
    interfaceStore.setTimestampStyle("absolute");
    interfaceStore.setDiffLayout("split");
    interfaceStore.setDiffWordWrap(true);
    interfaceStore.setDiffSyntaxHighlight(false);
    interfaceStore.setDiffIgnoreWhitespace(true);
    interfaceStore.setTabWidth(2);
    interfaceStore.reset();

    expect(get(interfaceStore)).toMatchObject({
      accent: "blue",
      reduceMotion: false,
      timestampStyle: "relative",
      diffLayout: "unified",
      diffWordWrap: false,
      diffSyntaxHighlight: true,
      diffIgnoreWhitespace: false,
      tabWidth: 8,
    });
  });

  it("falls back rather than trusting a corrupt display blob", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const load = async (stored: Record<string, unknown>) => {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify(stored),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      return get((await import("../interfaceStore")).interfaceStore);
    };
    try {
      const bad = await load({
        accent: "chartreuse",
        reduceMotion: "yes",
        timestampStyle: "iso",
        diffLayout: "side-by-side",
        diffWordWrap: 1,
        diffSyntaxHighlight: null,
        diffIgnoreWhitespace: "true",
        tabWidth: 37,
      });
      expect(bad).toMatchObject({
        accent: "blue",
        reduceMotion: false,
        timestampStyle: "relative",
        diffLayout: "unified",
        diffWordWrap: false,
        diffSyntaxHighlight: true,
        diffIgnoreWhitespace: false,
        tabWidth: 8,
      });

      // The control: valid values do survive, so the cases above are not
      // passing because the reader ignores these fields.
      const good = await load({
        accent: "violet",
        reduceMotion: true,
        timestampStyle: "absolute",
        diffLayout: "split",
        diffWordWrap: true,
        diffSyntaxHighlight: false,
        diffIgnoreWhitespace: true,
        tabWidth: 2,
      });
      expect(good).toMatchObject({
        accent: "violet",
        reduceMotion: true,
        timestampStyle: "absolute",
        diffLayout: "split",
        diffWordWrap: true,
        diffSyntaxHighlight: false,
        diffIgnoreWhitespace: true,
        tabWidth: 2,
      });
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else delete (globalThis as { window?: unknown }).window;
      vi.resetModules();
    }
  });
});

it("persists bounded terminal preferences through the existing store", () => {
  interfaceStore.reset();
  interfaceStore.setTerminalFontSize(1000);
  interfaceStore.setTerminalLauncher("codex");
  expect(get(interfaceStore).terminalFontSize).toBe(24);
  expect(get(interfaceStore).terminalLauncher).toBe("codex");
  interfaceStore.setTerminalFontSize(Number.NaN);
  expect(get(interfaceStore).terminalFontSize).toBe(12);
  interfaceStore.reset();
  expect(get(interfaceStore).terminalLauncher).toBe("shell");
});

it("keeps terminal scrollback within bounds, with a smaller default for agents", () => {
  interfaceStore.reset();
  // The Primary-edition defaults (c2a76e1ce): 10,000 rows for shells, 4,000 for
  // agents, as Settings → Appearance says ("agents default to 4,000").
  expect(get(interfaceStore).terminalScrollback).toBe(10_000);
  expect(get(interfaceStore).terminalAgentScrollback).toBe(4000);
  interfaceStore.setTerminalScrollback(1e9);
  interfaceStore.setTerminalAgentScrollback(-3);
  expect(get(interfaceStore).terminalScrollback).toBe(50_000);
  expect(get(interfaceStore).terminalAgentScrollback).toBe(100);
  interfaceStore.setTerminalScrollback(Number.NaN);
  expect(get(interfaceStore).terminalScrollback).toBe(10_000);
  interfaceStore.reset();
});

it("treats GPU terminal rendering as on by default, switchable, and falls back to on for a corrupt value", async () => {
  interfaceStore.reset();
  expect(get(interfaceStore).terminalGpu).toBe(true);
  interfaceStore.setTerminalGpu(false);
  expect(get(interfaceStore).terminalGpu).toBe(false);
  interfaceStore.reset();
  expect(get(interfaceStore).terminalGpu).toBe(true);

  const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
  const storage = memoryStorage({ gitpulse_interface_prefs: JSON.stringify({ terminalGpu: false }) });
  try {
    Object.defineProperty(globalThis, "window", { value: { localStorage: storage }, configurable: true, writable: true });
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalGpu).toBe(false);
    storage.setItem("gitpulse_interface_prefs", JSON.stringify({ terminalGpu: "no" }));
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalGpu).toBe(true);
  } finally {
    if (restore) Object.defineProperty(globalThis, "window", restore);
    else Reflect.deleteProperty(globalThis, "window");
    vi.resetModules();
  }
});

it("treats smooth mouse-wheel scrolling as on by default, switchable, and falls back to on for a corrupt value", async () => {
  interfaceStore.reset();
  expect(get(interfaceStore).terminalSmoothWheel).toBe(true);
  interfaceStore.setTerminalSmoothWheel(false);
  expect(get(interfaceStore).terminalSmoothWheel).toBe(false);
  interfaceStore.reset();
  expect(get(interfaceStore).terminalSmoothWheel).toBe(true);

  const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
  const storage = memoryStorage({ gitpulse_interface_prefs: JSON.stringify({ terminalSmoothWheel: false }) });
  try {
    Object.defineProperty(globalThis, "window", { value: { localStorage: storage }, configurable: true, writable: true });
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalSmoothWheel).toBe(false);
    storage.setItem("gitpulse_interface_prefs", JSON.stringify({ terminalSmoothWheel: "no" }));
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalSmoothWheel).toBe(true);
  } finally {
    if (restore) Object.defineProperty(globalThis, "window", restore);
    else Reflect.deleteProperty(globalThis, "window");
    vi.resetModules();
  }
});

it("keeps the agent prompt box off by default, switchable, and off for a corrupt value", async () => {
  interfaceStore.reset();
  expect(get(interfaceStore).terminalAgentComposer).toBe(false);
  interfaceStore.setTerminalAgentComposer(true);
  expect(get(interfaceStore).terminalAgentComposer).toBe(true);
  interfaceStore.reset();
  expect(get(interfaceStore).terminalAgentComposer).toBe(false);

  const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
  const storage = memoryStorage({ gitpulse_interface_prefs: JSON.stringify({ terminalAgentComposer: true }) });
  try {
    Object.defineProperty(globalThis, "window", { value: { localStorage: storage }, configurable: true, writable: true });
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalAgentComposer).toBe(true);
    storage.setItem("gitpulse_interface_prefs", JSON.stringify({ terminalAgentComposer: "yes" }));
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalAgentComposer).toBe(false);
  } finally {
    if (restore) Object.defineProperty(globalThis, "window", restore);
    else Reflect.deleteProperty(globalThis, "window");
    vi.resetModules();
  }
});

it("treats select to copy as on by default, switchable, and falls back to on for a corrupt value", async () => {
  interfaceStore.reset();
  expect(get(interfaceStore).terminalCopyOnSelect).toBe(true);
  interfaceStore.setTerminalCopyOnSelect(false);
  expect(get(interfaceStore).terminalCopyOnSelect).toBe(false);
  interfaceStore.reset();
  expect(get(interfaceStore).terminalCopyOnSelect).toBe(true);

  const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
  const storage = memoryStorage({ gitpulse_interface_prefs: JSON.stringify({ terminalCopyOnSelect: false }) });
  try {
    Object.defineProperty(globalThis, "window", { value: { localStorage: storage }, configurable: true, writable: true });
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalCopyOnSelect).toBe(false);
    storage.setItem("gitpulse_interface_prefs", JSON.stringify({ terminalCopyOnSelect: "no" }));
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalCopyOnSelect).toBe(true);
  } finally {
    if (restore) Object.defineProperty(globalThis, "window", restore);
    else Reflect.deleteProperty(globalThis, "window");
    vi.resetModules();
  }
});

it("treats Option as Meta as on by default, switchable, and falls back to on for a corrupt value", async () => {
  interfaceStore.reset();
  expect(get(interfaceStore).terminalOptionAsMeta).toBe(true);
  interfaceStore.setTerminalOptionAsMeta(false);
  expect(get(interfaceStore).terminalOptionAsMeta).toBe(false);
  interfaceStore.reset();
  expect(get(interfaceStore).terminalOptionAsMeta).toBe(true);

  const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
  const storage = memoryStorage({ gitpulse_interface_prefs: JSON.stringify({ terminalOptionAsMeta: false }) });
  try {
    Object.defineProperty(globalThis, "window", { value: { localStorage: storage }, configurable: true, writable: true });
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalOptionAsMeta).toBe(false);
    storage.setItem("gitpulse_interface_prefs", JSON.stringify({ terminalOptionAsMeta: "no" }));
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).terminalOptionAsMeta).toBe(true);
  } finally {
    if (restore) Object.defineProperty(globalThis, "window", restore);
    else Reflect.deleteProperty(globalThis, "window");
    vi.resetModules();
  }
});

it("reads stored terminal scrollback clamped, and ignores a corrupt one", async () => {
  const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
  const storage = memoryStorage({
    gitpulse_interface_prefs: JSON.stringify({ terminalScrollback: 2000, terminalAgentScrollback: 99_999_999 }),
  });
  try {
    Object.defineProperty(globalThis, "window", { value: { localStorage: storage }, configurable: true, writable: true });
    vi.resetModules();
    const loaded = (await import("../interfaceStore")).interfaceStore;
    expect(get(loaded)).toMatchObject({ terminalScrollback: 2000, terminalAgentScrollback: 50_000 });
    storage.setItem("gitpulse_interface_prefs", JSON.stringify({ terminalScrollback: "lots", terminalAgentScrollback: null }));
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore)).toMatchObject({
      terminalScrollback: 10_000,
      terminalAgentScrollback: 4000,
    });
  } finally {
    if (restore) Object.defineProperty(globalThis, "window", restore);
    else Reflect.deleteProperty(globalThis, "window");
    vi.resetModules();
  }
});

it("persists the commit pane height clamped on set, and validates it on read", async () => {
  const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
  const storage = memoryStorage({ gitpulse_interface_prefs: JSON.stringify({ commitPaneHeight: 99_999 }) });
  try {
    Object.defineProperty(globalThis, "window", { value: { localStorage: storage }, configurable: true, writable: true });
    vi.resetModules();
    const first = (await import("../interfaceStore")).interfaceStore;
    expect(get(first).commitPaneHeight).toBe(1600);
    first.setCommitPaneHeight(10);
    expect(get(first).commitPaneHeight).toBe(140);
    first.setCommitPaneHeight(Number.NaN);
    expect(get(first).commitPaneHeight).toBe(256);
    first.setCommitPaneHeight(320.4);
    first.flush();
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).commitPaneHeight).toBe(320);
    storage.setItem("gitpulse_interface_prefs", JSON.stringify({ commitPaneHeight: "tall" }));
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore).commitPaneHeight).toBe(256);
  } finally {
    if (restore) Object.defineProperty(globalThis, "window", restore);
    else Reflect.deleteProperty(globalThis, "window");
    vi.resetModules();
  }
});

it("reloads terminal preferences and rejects corrupt stored values", async () => {
  const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
  const storage = memoryStorage({ gitpulse_interface_prefs: JSON.stringify({ terminalFontSize: 20, terminalLauncher: "manvi" }) });
  try {
    Object.defineProperty(globalThis, "window", { value: {localStorage:storage}, configurable:true, writable:true });
    vi.resetModules();
    const first = (await import("../interfaceStore")).interfaceStore;
    expect(get(first)).toMatchObject({ terminalFontSize:20, terminalLauncher:"manvi" });
    first.setTerminalFontSize(18); first.setTerminalLauncher("codex");
    // Saves are deferred; leaving the page flushes them, as this does.
    first.flush();
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore)).toMatchObject({ terminalFontSize:18, terminalLauncher:"codex" });
    storage.setItem("gitpulse_interface_prefs", JSON.stringify({terminalFontSize:"large", terminalLauncher:"unknown"}));
    vi.resetModules();
    expect(get((await import("../interfaceStore")).interfaceStore)).toMatchObject({terminalFontSize:12, terminalLauncher:"shell"});
  } finally {
    if (restore) Object.defineProperty(globalThis, "window", restore);
    else Reflect.deleteProperty(globalThis, "window");
    vi.resetModules();
  }
});

describe("tasks board view preferences", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("opens on the board with every column and chip until told otherwise", () => {
    const prefs = get(interfaceStore);
    expect(prefs.taskLayout).toBe("board");
    expect(prefs.taskDensity).toBe("comfortable");
    expect(prefs.taskHiddenColumns).toEqual([]);
    expect(prefs.taskCardFields).toEqual(["repo", "type", "owner", "due", "labels"]);
    expect(prefs.taskShowArchivedWorkspaces).toBe(true);
  });

  it("remembers layout and density independently", () => {
    interfaceStore.setTaskLayout("list");
    interfaceStore.setTaskDensity("compact");
    expect(get(interfaceStore).taskLayout).toBe("list");
    expect(get(interfaceStore).taskDensity).toBe("compact");
    interfaceStore.setTaskLayout("board");
    expect(get(interfaceStore).taskDensity).toBe("compact");
  });

  it("hides columns one at a time and brings them all back in one action", () => {
    interfaceStore.toggleTaskColumn("done");
    interfaceStore.toggleTaskColumn("backlog");
    expect(get(interfaceStore).taskHiddenColumns).toEqual(["backlog", "done"]);
    interfaceStore.toggleTaskColumn("backlog");
    expect(get(interfaceStore).taskHiddenColumns).toEqual(["done"]);
    interfaceStore.showAllTaskColumns();
    expect(get(interfaceStore).taskHiddenColumns).toEqual([]);
  });

  it("refuses the toggle that would leave the board with no columns", () => {
    for (const status of ["backlog", "ready", "in_progress", "review"] as const) {
      interfaceStore.toggleTaskColumn(status);
    }
    const five = ["backlog", "ready", "in_progress", "review"];
    expect(get(interfaceStore).taskHiddenColumns).toEqual(five);
    // Refused, and nothing else disturbed. This asserted `[]` before, which is
    // the storage repair leaking into a click: the reader unchecks one column
    // and the other five reappear.
    interfaceStore.toggleTaskColumn("done");
    expect(get(interfaceStore).taskHiddenColumns).toEqual(five);
    // The escape hatch is the one the menu offers by name.
    interfaceStore.showAllTaskColumns();
    expect(get(interfaceStore).taskHiddenColumns).toEqual([]);
  });

  it("normalizes card field choices and allows an explicitly empty card", () => {
    interfaceStore.toggleTaskCardField("labels");
    expect(get(interfaceStore).taskCardFields).toEqual(["repo", "type", "owner", "due"]);
    interfaceStore.setTaskCardFields(["labels", "repo", "labels"]);
    expect(get(interfaceStore).taskCardFields).toEqual(["repo", "labels"]);
    interfaceStore.setTaskCardFields([]);
    expect(get(interfaceStore).taskCardFields).toEqual([]);
    interfaceStore.toggleTaskCardField("owner");
    expect(get(interfaceStore).taskCardFields).toEqual(["owner"]);
  });

  it("orders the Tasks board by priority until the reader picks board order, and resets to priority", () => {
    expect(get(interfaceStore).taskOrder).toBe("priority");
    interfaceStore.setTaskOrder("board");
    expect(get(interfaceStore).taskOrder).toBe("board");
    interfaceStore.resetTaskView();
    expect(get(interfaceStore).taskOrder).toBe("priority");
  });

  it("resets only the board view, leaving unrelated preferences alone", () => {
    interfaceStore.setTerminalFontSize(18);
    interfaceStore.setTaskLayout("list");
    interfaceStore.setTaskDensity("compact");
    interfaceStore.toggleTaskColumn("done");
    interfaceStore.toggleTaskCardField("due");
    interfaceStore.setTaskShowArchivedWorkspaces(false);
    interfaceStore.resetTaskView();
    expect(get(interfaceStore)).toMatchObject({
      taskLayout: "board",
      taskDensity: "comfortable",
      taskHiddenColumns: [],
      taskCardFields: ["repo", "type", "owner", "due", "labels"],
      taskShowArchivedWorkspaces: true,
      terminalFontSize: 18,
    });
  });

  it("keeps the scope navigator docked until the reader collapses it, and a view reset docks it again", () => {
    expect(get(interfaceStore).taskNavigatorCollapsed).toBe(false);
    interfaceStore.setTaskNavigatorCollapsed(true);
    expect(get(interfaceStore).taskNavigatorCollapsed).toBe(true);
    interfaceStore.resetTaskView();
    expect(get(interfaceStore).taskNavigatorCollapsed).toBe(false);
  });

  it("remembers a collapsed scope navigator across a reload and ignores a stored value that is not a boolean", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const load = async (stored: unknown) => {
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: memoryStorage({ gitpulse_interface_prefs: JSON.stringify({ taskNavigatorCollapsed: stored }) }) },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      return get((await import("../interfaceStore")).interfaceStore).taskNavigatorCollapsed;
    };
    try {
      expect(await load(true)).toBe(true);
      expect(await load("yes")).toBe(false);
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("hides repositories one at a time and shows them all again in one action", () => {
    expect(get(interfaceStore).taskHiddenRepositories).toEqual([]);
    interfaceStore.toggleTaskRepositoryHidden("repo-1");
    interfaceStore.toggleTaskRepositoryHidden("repo-0");
    expect(get(interfaceStore).taskHiddenRepositories).toEqual(["repo-1", "repo-0"]);
    interfaceStore.toggleTaskRepositoryHidden("repo-1");
    expect(get(interfaceStore).taskHiddenRepositories).toEqual(["repo-0"]);
    interfaceStore.showAllTaskRepositories();
    expect(get(interfaceStore).taskHiddenRepositories).toEqual([]);
  });

  it("keeps hidden repositories through a board view reset, which is about layout", () => {
    interfaceStore.toggleTaskRepositoryHidden("repo-0");
    interfaceStore.resetTaskView();
    expect(get(interfaceStore).taskHiddenRepositories).toEqual(["repo-0"]);
  });

  it("reads stored hidden repositories through the sanitizer", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({ taskHiddenRepositories: [" repo-0 ", 7, "", "repo-0", "repo-1"] }),
      });
      Object.defineProperty(globalThis, "window", { value: { localStorage: storage }, configurable: true, writable: true });
      vi.resetModules();
      expect(get((await import("../interfaceStore")).interfaceStore).taskHiddenRepositories).toEqual(["repo-0", "repo-1"]);
      storage.setItem("gitpulse_interface_prefs", JSON.stringify({ taskHiddenRepositories: "repo-0" }));
      vi.resetModules();
      expect(get((await import("../interfaceStore")).interfaceStore).taskHiddenRepositories).toEqual([]);
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("defaults repository sort to name-asc, persists choices, sanitizes invalid values, and resets on view reset", async () => {
    expect(get(interfaceStore).taskRepositorySort).toBe("name-asc");
    interfaceStore.setTaskRepositorySort("open");
    expect(get(interfaceStore).taskRepositorySort).toBe("open");
    interfaceStore.setTaskRepositorySort("recent");
    expect(get(interfaceStore).taskRepositorySort).toBe("recent");
    interfaceStore.setTaskRepositorySort("name-desc");
    expect(get(interfaceStore).taskRepositorySort).toBe("name-desc");
    interfaceStore.setTaskRepositorySort("invalid" as unknown as "name-asc");
    expect(get(interfaceStore).taskRepositorySort).toBe("name-asc");

    interfaceStore.setTaskRepositorySort("open");
    interfaceStore.resetTaskView();
    expect(get(interfaceStore).taskRepositorySort).toBe("name-asc");

    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const loadSort = async (stored: unknown) => {
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: memoryStorage({ gitpulse_interface_prefs: JSON.stringify({ taskRepositorySort: stored }) }) },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      return get((await import("../interfaceStore")).interfaceStore).taskRepositorySort;
    };
    try {
      expect(await loadSort("name-asc")).toBe("name-asc");
      expect(await loadSort("name-desc")).toBe("name-desc");
      expect(await loadSort("open")).toBe("open");
      expect(await loadSort("recent")).toBe("recent");
      expect(await loadSort("invalid")).toBe("name-asc");
      expect(await loadSort(123)).toBe("name-asc");
      expect(await loadSort(null)).toBe("name-asc");
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("loads stored board preferences that name the retired inbox column", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({ taskHiddenColumns: ["inbox", "done"] }),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const reloaded = (await import("../interfaceStore")).interfaceStore;
      expect(get(reloaded).taskHiddenColumns).toEqual(["done"]);
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("refuses stored board preferences that would empty the board or blank a card", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({
          taskLayout: "timeline",
          taskDensity: "cozy",
          taskHiddenColumns: ["inbox", "backlog", "ready", "in_progress", "review", "done"],
          taskCardFields: ["estimate", 7, null],
        }),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const reloaded = (await import("../interfaceStore")).interfaceStore;
      expect(get(reloaded)).toMatchObject({
        taskLayout: "board",
        taskDensity: "comfortable",
        taskHiddenColumns: [],
        taskCardFields: ["repo", "type", "owner", "due", "labels"],
      });
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("round-trips a valid stored board preference through a reload", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({});
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const first = (await import("../interfaceStore")).interfaceStore;
      first.setTaskLayout("list");
      first.setTaskDensity("compact");
      first.toggleTaskColumn("done");
      first.setTaskCardFields(["owner", "due"]);
      // Saves are deferred; leaving the page flushes them, as this does.
      first.flush();
      vi.resetModules();
      expect(get((await import("../interfaceStore")).interfaceStore)).toMatchObject({
        taskLayout: "list",
        taskDensity: "compact",
        taskHiddenColumns: ["done"],
        taskCardFields: ["owner", "due"],
      });
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });
});

describe("remembered agent handoff", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("starts on a terminal Claude Code handoff that asks for permissions", () => {
    expect(get(interfaceStore).taskHandoff).toEqual({
      provider: "claude",
      kind: "external_terminal",
      permission: "ask",
    });
  });

  it("remembers a valid handoff", () => {
    interfaceStore.setTaskHandoff({ provider: "codex", kind: "managed", permission: "edit" });
    expect(get(interfaceStore).taskHandoff).toEqual({
      provider: "codex",
      kind: "managed",
      permission: "edit",
    });
  });

  it("refuses to remember bypass, even when a caller passes it directly", () => {
    interfaceStore.setTaskHandoff({ provider: "codex", kind: "managed", permission: "bypass" });
    expect(get(interfaceStore).taskHandoff.permission).toBe("ask");
  });

  it("refuses to remember a managed connection the provider does not offer", () => {
    interfaceStore.setTaskHandoff({ provider: "grok", kind: "managed", permission: "edit" });
    expect(get(interfaceStore).taskHandoff).toEqual({
      provider: "grok",
      kind: "external_terminal",
      permission: "edit",
    });
  });

  it("remembers a managed connection for providers that offer one", () => {
    interfaceStore.setTaskHandoff({ provider: "claude", kind: "managed", permission: "edit" });
    expect(get(interfaceStore).taskHandoff).toEqual({
      provider: "claude",
      kind: "managed",
      permission: "edit",
    });
    interfaceStore.setTaskHandoff({ provider: "agy", kind: "managed", permission: "edit" });
    expect(get(interfaceStore).taskHandoff).toEqual({
      provider: "agy",
      kind: "managed",
      permission: "edit",
    });
  });

  it("remembers Grok and Antigravity as terminal handoffs", () => {
    interfaceStore.setTaskHandoff({ provider: "grok", kind: "managed", permission: "inspect" });
    expect(get(interfaceStore).taskHandoff).toEqual({
      provider: "grok",
      kind: "external_terminal",
      permission: "inspect",
    });
    interfaceStore.setTaskHandoff({ provider: "agy", kind: "external_terminal", permission: "edit" });
    expect(get(interfaceStore).taskHandoff).toEqual({
      provider: "agy",
      kind: "external_terminal",
      permission: "edit",
    });
  });

  it("never restores bypass from storage written by another build", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({
          taskHandoff: { provider: "codex", kind: "managed", permission: "bypass" },
        }),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const reloaded = (await import("../interfaceStore")).interfaceStore;
      expect(get(reloaded).taskHandoff).toEqual({
        provider: "codex",
        kind: "managed",
        permission: "ask",
      });
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("resets with the rest of the board view", () => {
    interfaceStore.setTaskHandoff({ provider: "codex", kind: "managed", permission: "inspect" });
    interfaceStore.resetTaskView();
    expect(get(interfaceStore).taskHandoff).toEqual({
      provider: "claude",
      kind: "external_terminal",
      permission: "ask",
    });
  });
});

describe("interfaceStore schema versioning and forward compatibility", () => {
  it("stamps schemaVersion, preserves unknown future keys, rejects array seenCoachMarks, and resets lastUpdateCheckAt on beta toggle", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({
          schemaVersion: 2,
          futureSetting: { enabled: true },
          showWalkthroughButton: true,
          seenCoachMarks: ["not-a-record"],
          includeBetaUpdates: false,
          lastUpdateCheckAt: 1_700_000_000_000,
          dismissedUpdateVersion: "1.6.0",
        }),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const mod = await import("../interfaceStore");
      const store = mod.interfaceStore;
      const initial = get(store);

      expect(initial.schemaVersion).toBe(mod.INTERFACE_PREFS_SCHEMA_VERSION);
      expect(initial.seenCoachMarks).toEqual({});
      expect(initial).not.toHaveProperty("futureSetting");

      // Toggling includeBetaUpdates clears both dismissal and lastUpdateCheckAt.
      store.setIncludeBetaUpdates(true);
      store.flush();
      const afterToggle = get(store);
      expect(afterToggle.includeBetaUpdates).toBe(true);
      expect(afterToggle.dismissedUpdateVersion).toBe("");
      expect(afterToggle.lastUpdateCheckAt).toBe(0);

      // Unknown future keys and higher schemaVersion survive the save, while
      // retired keys are not carried back.
      const saved = JSON.parse(storage.getItem("gitpulse_interface_prefs") ?? "{}") as Record<
        string,
        unknown
      >;
      expect(saved.schemaVersion).toBe(2);
      expect(saved.futureSetting).toEqual({ enabled: true });
      expect(saved).not.toHaveProperty("showWalkthroughButton");
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });
});

describe("interfaceStore automation bridge", () => {
  function withStorage(initial: Record<string, unknown>) {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const storage = memoryStorage({
      gitpulse_interface_prefs: JSON.stringify(initial),
    });
    Object.defineProperty(globalThis, "window", {
      value: { localStorage: storage },
      configurable: true,
      writable: true,
    });
    return {
      storage,
      restore: () => {
        if (restore) Object.defineProperty(globalThis, "window", restore);
        else Reflect.deleteProperty(globalThis, "window");
      },
    };
  }

  it("migrates non-default localStorage toggles once into cmd_automation_save and retires legacy keys", async () => {
    const env = withStorage({
      autoScanGithubAlerts: false,
      autoRunCoverage: true,
      checkForUpdates: true,
      lastUpdateCheckAt: 1_700_000_000_000,
      dismissedUpdateVersion: "2.0.0",
      includeBetaUpdates: true,
    });
    try {
      const { createInterfaceStore } = await import("../interfaceStore");
      const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
      const invoke = vi.fn(async <T,>(cmd: string, args?: Record<string, unknown>): Promise<T> => {
        calls.push({ cmd, args });
        if (cmd === "cmd_automation_get") {
          return {
            autoScanGithubAlerts: true,
            autoRunCoverage: false,
            checkForUpdates: false,
            present: false,
            unreadable: false,
            error: null,
          } as T;
        }
        if (cmd === "cmd_automation_save") {
          return {
            autoScanGithubAlerts: Boolean(args?.autoScanGithubAlerts),
            autoRunCoverage: Boolean(args?.autoRunCoverage),
            checkForUpdates: Boolean(args?.checkForUpdates),
            present: true,
            unreadable: false,
            error: null,
          } as T;
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      });

      const store = createInterfaceStore({ invoke });
      expect(get(store).automationLoaded).toBe(false);

      await store.loadAutomation();

      expect(calls).toEqual([
        { cmd: "cmd_automation_get", args: undefined },
        {
          cmd: "cmd_automation_save",
          args: {
            autoScanGithubAlerts: false,
            autoRunCoverage: true,
            checkForUpdates: true,
          },
        },
      ]);
      const state = get(store);
      expect(state.automationLoaded).toBe(true);
      expect(state.automationUnreadable).toBe(false);
      expect(state.autoScanGithubAlerts).toBe(false);
      expect(state.autoRunCoverage).toBe(true);
      expect(state.checkForUpdates).toBe(true);

      // Retired keys are removed from localStorage, while sibling update metadata stays.
      const persisted = JSON.parse(
        env.storage.getItem("gitpulse_interface_prefs") ?? "{}",
      ) as Record<string, unknown>;
      expect(persisted).not.toHaveProperty("autoScanGithubAlerts");
      expect(persisted).not.toHaveProperty("autoRunCoverage");
      expect(persisted).not.toHaveProperty("checkForUpdates");
      expect(persisted).not.toHaveProperty("automationLoaded");
      expect(persisted).not.toHaveProperty("automationUnreadable");
      expect(persisted).not.toHaveProperty("automationError");
      expect(persisted.lastUpdateCheckAt).toBe(1_700_000_000_000);
      expect(persisted.dismissedUpdateVersion).toBe("2.0.0");
      expect(persisted.includeBetaUpdates).toBe(true);

      // A second loadAutomation() does not re-run migration.
      calls.length = 0;
      await store.loadAutomation();
      expect(calls).toEqual([{ cmd: "cmd_automation_get", args: undefined }]);
    } finally {
      env.restore();
    }
  });

  it("refuses to migrate or save when tools.json automation block is unreadable", async () => {
    const env = withStorage({
      autoScanGithubAlerts: false,
      autoRunCoverage: true,
      checkForUpdates: true,
    });
    try {
      const { createInterfaceStore } = await import("../interfaceStore");
      const invoke = vi.fn(async <T,>(cmd: string): Promise<T> => {
        if (cmd === "cmd_automation_get") {
          return {
            autoScanGithubAlerts: true,
            autoRunCoverage: false,
            checkForUpdates: false,
            present: true,
            unreadable: true,
            error: "unreadable automation block",
          } as T;
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      });

      const store = createInterfaceStore({ invoke });
      await store.loadAutomation();

      expect(invoke).toHaveBeenCalledTimes(1);
      expect(invoke).toHaveBeenCalledWith("cmd_automation_get");
      expect(get(store)).toMatchObject({
        automationLoaded: true,
        automationUnreadable: true,
        automationError: "unreadable automation block",
        autoScanGithubAlerts: true,
        autoRunCoverage: false,
        checkForUpdates: false,
      });

      // Setters refuse writes while unreadable.
      store.setAutoScanGithubAlerts(false);
      store.setAutoRunCoverage(true);
      store.setCheckForUpdates(true);
      await Promise.resolve();
      expect(invoke).toHaveBeenCalledTimes(1);
      expect(get(store)).toMatchObject({
        autoScanGithubAlerts: true,
        autoRunCoverage: false,
        checkForUpdates: false,
      });
    } finally {
      env.restore();
    }
  });

  it("backs reactive setters with cmd_automation_save and strips retired keys on localStorage save", async () => {
    const env = withStorage({
      autoScanGithubAlerts: false,
      autoRunCoverage: true,
      checkForUpdates: true,
    });
    try {
      const { createInterfaceStore } = await import("../interfaceStore");
      const savedPayloads: Array<Record<string, unknown>> = [];
      const invoke = vi.fn(async <T,>(cmd: string, args?: Record<string, unknown>): Promise<T> => {
        if (cmd === "cmd_automation_get") {
          return {
            autoScanGithubAlerts: true,
            autoRunCoverage: false,
            checkForUpdates: false,
            present: true,
            unreadable: false,
            error: null,
          } as T;
        }
        if (cmd === "cmd_automation_save") {
          savedPayloads.push(args ?? {});
          return {
            autoScanGithubAlerts: Boolean(args?.autoScanGithubAlerts),
            autoRunCoverage: Boolean(args?.autoRunCoverage),
            checkForUpdates: Boolean(args?.checkForUpdates),
            present: true,
            unreadable: false,
            error: null,
          } as T;
        }
        throw new Error(`unexpected cmd: ${cmd}`);
      });

      const store = createInterfaceStore({ invoke });
      await store.loadAutomation();
      // present: true means tools.json already owns the settings; no migration save.
      expect(savedPayloads).toEqual([]);

      store.setAutoRunCoverage(true);
      store.setAutoScanGithubAlerts(false);
      store.setCheckForUpdates(true);
      store.flush();
      // Wait for serialized IPC queue to drain.
      await new Promise((resolve) => setTimeout(resolve, 0));

      expect(savedPayloads).toEqual([
        { autoScanGithubAlerts: true, autoRunCoverage: true, checkForUpdates: false },
        { autoScanGithubAlerts: false, autoRunCoverage: true, checkForUpdates: false },
        { autoScanGithubAlerts: false, autoRunCoverage: true, checkForUpdates: true },
      ]);
      expect(get(store)).toMatchObject({
        autoScanGithubAlerts: false,
        autoRunCoverage: true,
        checkForUpdates: true,
      });

      const persisted = JSON.parse(
        env.storage.getItem("gitpulse_interface_prefs") ?? "{}",
      ) as Record<string, unknown>;
      expect(persisted).not.toHaveProperty("autoScanGithubAlerts");
      expect(persisted).not.toHaveProperty("autoRunCoverage");
      expect(persisted).not.toHaveProperty("checkForUpdates");
    } finally {
      env.restore();
    }
  });
});

