import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { memoryStorage } from "../../repos/persist";
import { THEME_SCHEMA_ID, validateTheme, type GitPulseTheme } from "../../ui/appearance/themeSchema";
import { emptyFacet } from "../../workbench/taskOrganize";

function makeTheme(name: string): GitPulseTheme {
  const checked = validateTheme({
    schema: THEME_SCHEMA_ID,
    name,
    appearance: "dark",
    colors: { base: "#101418", accent: "#4cc9ff" },
  });
  if (!checked.ok) throw new Error("invalid fixture theme");
  return checked.theme;
}

describe("interfaceStore coordinated domain slices persistence", () => {
  let storage: ReturnType<typeof memoryStorage>;
  let storageListeners: Array<(ev: { key: string | null; newValue: string | null }) => void>;

  beforeEach(() => {
    vi.resetModules();
    storage = memoryStorage();
    storageListeners = [];
    vi.stubGlobal("window", {
      localStorage: storage,
      addEventListener: (
        type: string,
        fn: (ev: { key: string | null; newValue: string | null }) => void,
      ) => {
        if (type === "storage") storageListeners.push(fn);
      },
      removeEventListener: () => {},
    });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  async function loadStores() {
    const prefsStorage = await import("../interfacePrefsStorage");
    const { interfaceStore } = await import("../interfaceStore");
    const { taskPrefsStore } = await import("../taskPrefsStore");
    const { agentPrefsStore } = await import("../agentPrefsStore");
    const { appearanceThemesStore } = await import("../appearanceThemesStore");
    return {
      prefsStorage,
      interfaceStore,
      taskPrefsStore,
      agentPrefsStore,
      appearanceThemesStore,
    };
  }

  it("hydrates an existing single-key gitpulse_interface_prefs payload across all domain slices without data loss", async () => {
    const savedTheme = makeTheme("Midnight");
    const legacyPayload = {
      schemaVersion: 1,
      accent: "teal",
      density: "compact",
      taskLayout: "list",
      taskDensity: "compact",
      taskOrder: "board",
      taskHiddenColumns: ["done"],
      taskNavigatorCollapsed: true,
      taskRepositorySort: "open",
      agentsCompact: true,
      agentsFilter: "attention",
      agentsGroupByRepo: "flat",
      agentsHiddenColumns: ["changes"],
      savedThemes: [savedTheme],
      futureUnknownKey: { preserved: true },
    };
    storage.setItem("gitpulse_interface_prefs", JSON.stringify(legacyPayload));

    const { interfaceStore, taskPrefsStore, agentPrefsStore, appearanceThemesStore } =
      await loadStores();

    expect(get(interfaceStore).accent).toBe("teal");
    expect(get(interfaceStore).density).toBe("compact");

    const task = get(taskPrefsStore);
    expect(task.taskLayout).toBe("list");
    expect(task.taskDensity).toBe("compact");
    expect(task.taskOrder).toBe("board");
    expect(task.taskHiddenColumns).toEqual(["done"]);
    expect(task.taskNavigatorCollapsed).toBe(true);
    expect(task.taskRepositorySort).toBe("open");

    const agents = get(agentPrefsStore);
    expect(agents.agentsCompact).toBe(true);
    expect(agents.agentsFilter).toBe("attention");
    expect(agents.agentsGroupByRepo).toBe("flat");
    expect(agents.agentsHiddenColumns).toEqual(["changes"]);

    expect(get(appearanceThemesStore).savedThemes.map((t) => t.name)).toEqual(["Midnight"]);
  });

  it("coordinates concurrent writes across slices without clobbering sibling keys or schemaVersion", async () => {
    const {
      prefsStorage,
      interfaceStore,
      taskPrefsStore,
      agentPrefsStore,
      appearanceThemesStore,
    } = await loadStores();

    interfaceStore.setAccent("amber");
    taskPrefsStore.setTaskLayout("list");
    taskPrefsStore.setTaskOrder("board");
    agentPrefsStore.toggleAgentsCompact();
    agentPrefsStore.setAgentsFilter("live");
    appearanceThemesStore.saveTheme(makeTheme("Slate"));

    prefsStorage.flushRawPrefs();

    const stored = JSON.parse(
      storage.getItem(prefsStorage.STORAGE_KEY) ?? "{}",
    ) as Record<string, unknown>;
    expect(stored.schemaVersion).toBe(prefsStorage.INTERFACE_PREFS_SCHEMA_VERSION);
    expect(stored.accent).toBe("amber");
    expect(stored.taskLayout).toBe("list");
    expect(stored.taskOrder).toBe("board");
    expect(stored.agentsCompact).toBe(true);
    expect(stored.agentsFilter).toBe("live");
    expect(Array.isArray(stored.savedThemes)).toBe(true);
    expect((stored.savedThemes as GitPulseTheme[]).map((t) => t.name)).toEqual(["Slate"]);
  });

  it("preserves unknown future keys when any slice writes", async () => {
    storage.setItem(
      "gitpulse_interface_prefs",
      JSON.stringify({
        schemaVersion: 1,
        futureExperimentalFlag: "keep-me",
      }),
    );

    const { prefsStorage, agentPrefsStore } = await loadStores();

    agentPrefsStore.setAgentsFilter("gaps");
    prefsStorage.flushRawPrefs();

    const stored = JSON.parse(
      storage.getItem(prefsStorage.STORAGE_KEY) ?? "{}",
    ) as Record<string, unknown>;
    expect(stored.futureExperimentalFlag).toBe("keep-me");
    expect(stored.agentsFilter).toBe("gaps");
  });

  it("restoreUserDefaults resets transient slice prefs while preserving savedThemes and taskBoards", async () => {
    const {
      prefsStorage,
      interfaceStore,
      taskPrefsStore,
      agentPrefsStore,
      appearanceThemesStore,
    } = await loadStores();

    appearanceThemesStore.saveTheme(makeTheme("KeepTheme"));
    const saved = taskPrefsStore.saveTaskView(
      "global",
      "My View",
      {
        layout: "list",
        density: "compact",
        swimlane: "owner",
        order: "board",
        hiddenColumns: ["done"],
        cardFields: ["owner"],
        facet: emptyFacet(),
        search: "",
      },
      () => "view-1",
    );
    expect(saved.ok).toBe(true);
    taskPrefsStore.setTaskLayout("list");
    agentPrefsStore.toggleAgentsCompact();
    agentPrefsStore.setAgentsFilter("attention");
    interfaceStore.setAccent("rose");

    interfaceStore.restoreUserDefaults();
    prefsStorage.flushRawPrefs();

    expect(get(interfaceStore).accent).toBe("blue");
    expect(get(agentPrefsStore).agentsCompact).toBe(false);
    expect(get(agentPrefsStore).agentsFilter).toBe("all");
    expect(get(taskPrefsStore).taskLayout).toBe("board");
    expect(get(taskPrefsStore).taskBoards.global?.views.map((v) => v.name)).toEqual(["My View"]);
    expect(get(appearanceThemesStore).savedThemes.map((t) => t.name)).toEqual(["KeepTheme"]);
  });

  it("reset clears all slices and storage and cross-tab storage events update all slices", async () => {
    const {
      prefsStorage,
      interfaceStore,
      taskPrefsStore,
      agentPrefsStore,
      appearanceThemesStore,
    } = await loadStores();

    appearanceThemesStore.saveTheme(makeTheme("DropMe"));
    taskPrefsStore.setTaskLayout("list");
    agentPrefsStore.toggleAgentsCompact();

    interfaceStore.reset();

    expect(get(appearanceThemesStore).savedThemes).toEqual([]);
    expect(get(taskPrefsStore).taskLayout).toBe("board");
    expect(get(agentPrefsStore).agentsCompact).toBe(false);

    const externalPayload = JSON.stringify({
      schemaVersion: prefsStorage.INTERFACE_PREFS_SCHEMA_VERSION,
      accent: "teal",
      taskLayout: "list",
      agentsCompact: true,
    });
    storage.setItem(prefsStorage.STORAGE_KEY, externalPayload);
    for (const listener of storageListeners) {
      listener({ key: prefsStorage.STORAGE_KEY, newValue: externalPayload });
    }
    expect(get(interfaceStore).accent).toBe("teal");
    expect(get(taskPrefsStore).taskLayout).toBe("list");
    expect(get(agentPrefsStore).agentsCompact).toBe(true);
  });
});
