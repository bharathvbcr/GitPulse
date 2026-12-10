import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { openSuspectsFor } from "../codeintel/openSuspects";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore, type RepoState } from "../stores/repoStore";
import { focusModeStore } from "../stores/focusModeStore";
import { featureStore } from "../features/featureStore";
import { HIDDEN_REASON } from "../features/clamp";
import { panelModes } from "../ui/panelMode";
import { openConflicts } from "../ui/workConflicts";
import { copyText } from "../desktop/clipboard";
import { toastStore } from "../stores/toastStore";
import { buildCommands } from "./catalog";

vi.mock("../codeintel/openSuspects", () => ({ openSuspectsFor: vi.fn() }));
vi.mock("../ui/workConflicts", () => ({ openConflicts: vi.fn() }));
vi.mock("../desktop/clipboard", () => ({ copyText: vi.fn() }));

const snapshot = (patch: Partial<RepoState> = {}): RepoState => ({ ...get(repoStore), ...patch });
const ready = (patch: Partial<RepoState> = {}) =>
  snapshot({
    activeTabId: "tab-1", currentPath: "/repo", currentBranch: "main", isLoading: false, isBare: false,
    operation: { operation: "merge", probeFailed: false }, ...patch,
  } as Partial<RepoState>);

afterEach(() => vi.restoreAllMocks());

const find = (state: RepoState, id: string) => {
  const command = buildCommands(state, () => {}).find((item) => item.id === id);
  expect(command, id).toBeDefined();
  return command!;
};

describe("palette commands that hand off to the stores and views", () => {
  it("opens the suspects view for the whole symptom, and for the open file when one is selected", async () => {
    await find(ready(), "history:suspects").action();
    expect(openSuspectsFor).toHaveBeenLastCalledWith();

    const withFile = ready({ selectedFilePath: "src/a.ts" });
    const command = find(withFile, "history:suspects-file");
    expect(command.disabledReason).toBeUndefined();
    expect(command.description).toContain("src/a.ts");
    await command.action();
    expect(openSuspectsFor).toHaveBeenLastCalledWith("src/a.ts");
  });

  it("refuses the file suspects command until a file is open", () => {
    const command = find(ready({ selectedFilePath: null }), "history:suspects-file");
    expect(command.disabledReason).toBe("Open a file in Explorer first");
    expect(command.description).toContain("Open a file in Explorer first");
  });

  it("opens the conflict editor on the repository surface while an operation is parked", async () => {
    const surface = vi.spyOn(interfaceStore, "setGlobalSurface").mockImplementation(() => {});
    const command = find(ready(), "work:conflicts");
    expect(command.disabledReason).toBeUndefined();
    await command.action();
    expect(surface).toHaveBeenCalledWith("repository");
    expect(openConflicts).toHaveBeenCalledTimes(1);
  });

  it("opens the agents plane", async () => {
    const open = vi.spyOn(interfaceStore, "setAgentsOpen").mockImplementation(() => {});
    await find(ready(), "agents").action();
    expect(open).toHaveBeenCalledWith(true);
  });

  it("pulls with rebase against the repository the palette was built for", async () => {
    const pull = vi.spyOn(repoStore, "pull").mockResolvedValue(undefined as never);
    await find(ready(), "pull-rebase").action();
    expect(pull).toHaveBeenCalledWith(undefined, undefined, true, { tabId: "tab-1", path: "/repo" });
  });

  it("drives each repository-group command through the store", async () => {
    const calls = {
      group: vi.spyOn(repoStore, "groupByParentFolder").mockImplementation(() => {}),
      collapseAll: vi.spyOn(repoStore, "collapseAllGroups").mockImplementation(() => {}),
      collapseInactive: vi.spyOn(repoStore, "collapseInactiveGroups").mockImplementation(() => {}),
      expand: vi.spyOn(repoStore, "expandAllGroups").mockImplementation(() => {}),
      ungroup: vi.spyOn(repoStore, "ungroupTabs").mockImplementation(() => {}),
    };
    const state = ready();
    await find(state, "group_by_parent_folder").action();
    await find(state, "collapse_all_groups").action();
    await find(state, "collapse_inactive_groups").action();
    await find(state, "expand_all_groups").action();
    await find(state, "ungroup_all").action();
    for (const [name, spy] of Object.entries(calls)) expect(spy, name).toHaveBeenCalledTimes(1);
  });

  it("flips collapsing of inactive group tabs from its current setting, and toggles the shell rule", async () => {
    const setCollapse = vi.spyOn(interfaceStore, "setCollapseInactiveGroupTabs").mockImplementation(() => {});
    const toggleShells = vi.spyOn(interfaceStore, "toggleCollapseInactiveIncludeShells").mockImplementation(() => {});
    const current = get(interfaceStore).collapseInactiveGroupTabs;
    await find(ready(), "collapse_inactive_group_tabs").action();
    expect(setCollapse).toHaveBeenCalledWith(!current);
    await find(ready(), "collapse_inactive_include_shells").action();
    expect(toggleShells).toHaveBeenCalledTimes(1);
  });

  it("marks a terminal flicker through the lazily loaded diagnostics and says where the report went", async () => {
    const toast = vi.spyOn(toastStore, "add").mockImplementation(() => 0 as never);
    vi.mocked(copyText).mockResolvedValueOnce(true);
    await find(ready(), "terminal_flicker").action();
    expect(copyText).toHaveBeenCalledWith(expect.stringMatching(/flicker/i));
    expect(toast).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "success" }));

    vi.mocked(copyText).mockResolvedValueOnce(false);
    await find(ready(), "terminal_flicker").action();
    expect(toast).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "warning" }));
  });

  it("executes all 6 layout and focus commands from the Command Palette", async () => {
    interfaceStore.reset();
    focusModeStore.exit();
    panelModes.set("sidebar", "docked");
    panelModes.set("dock", "docked");

    const state = ready();
    await find(state, "focus.toggle").action();
    expect(get(focusModeStore).active).toBe(true);
    await find(state, "focus.toggle").action();
    expect(get(focusModeStore).active).toBe(false);

    await find(state, "layout.sidebarSide").action();
    expect(get(interfaceStore).sidebarSide).toBe("right");

    await find(state, "layout.dockPosition").action();
    expect(get(interfaceStore).terminalDockPosition).toBe("right");

    interfaceStore.setDensity("compact");
    await find(state, "layout.density").action();
    expect(get(interfaceStore).density).toBe("comfortable");

    await find(state, "layout.panelMode.sidebar").action();
    expect(get(panelModes).sidebar).toBe("overlay");

    await find(state, "layout.panelMode.dock").action();
    expect(get(panelModes).dock).toBe("overlay");
  });

  it("gates dock layout palette commands when hide:terminal is active", () => {
    const sub = vi.spyOn(featureStore, "subscribe").mockImplementation((run) => {
      run({ disabled: ["hide:terminal"], unknown: [], unreadable: false, error: null, loaded: true });
      return () => {};
    });
    try {
      const commands = buildCommands(ready(), () => {});
      expect(commands.find((c) => c.id === "layout.dockPosition")?.disabledReason).toBe(HIDDEN_REASON);
      expect(commands.find((c) => c.id === "layout.panelMode.dock")?.disabledReason).toBe(HIDDEN_REASON);
      expect(commands.find((c) => c.id === "focus.toggle")?.disabledReason).toBeUndefined();
      expect(commands.find((c) => c.id === "layout.sidebarSide")?.disabledReason).toBeUndefined();
    } finally {
      sub.mockRestore();
    }
  });

  it("applies built-in workspace presets by saving disabledFeatures before patching interfaceStore", async () => {
    interfaceStore.reset();
    const order: string[] = [];
    const save = vi.spyOn(featureStore, "save").mockImplementation(async () => {
      order.push("featureStore.save");
      return true;
    });
    const patch = vi.spyOn(interfaceStore, "applySettingsPatch").mockImplementation((p) => {
      order.push("interfaceStore.applySettingsPatch");
      // Call through isn't needed for order check, but let's verify patch payload too.
      expect(p.sidebarSide).toBe("left");
      expect(p.terminalDockPosition).toBe("bottom");
      expect(p.density).toBe("compact");
      expect(p.diffLayout).toBe("unified");
    });
    const toast = vi.spyOn(toastStore, "add").mockImplementation(() => 0 as never);

    const result = await find(ready(), "preset:minimal").action();
    expect(result).toEqual({ ok: true });
    expect(order).toEqual(["featureStore.save", "interfaceStore.applySettingsPatch"]);
    expect(save).toHaveBeenCalledWith(expect.arrayContaining(["view:mavi", "view:insights"]));
    expect(patch).toHaveBeenCalledTimes(1);
    expect(toast).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "success" }));
  });

  it("aborts preset application and reports feedback when Rust refuses featureStore.save", async () => {
    const save = vi.spyOn(featureStore, "save").mockResolvedValue(false);
    const patch = vi.spyOn(interfaceStore, "applySettingsPatch");
    const toast = vi.spyOn(toastStore, "add").mockImplementation(() => 0 as never);

    const result = await find(ready(), "preset:pure-git").action();
    expect(save).toHaveBeenCalledTimes(1);
    expect(patch).not.toHaveBeenCalled();
    expect(result).toEqual(expect.objectContaining({ ok: false, error: expect.stringContaining("Pure Git") }));
    expect(toast).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "error" }));
  });
});
