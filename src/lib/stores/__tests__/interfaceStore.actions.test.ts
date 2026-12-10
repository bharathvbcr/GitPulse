import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { interfaceStore } from "../interfaceStore";
import { agentPrefsStore } from "../agentPrefsStore";
import { taskPrefsStore } from "../taskPrefsStore";
import type { TaskViewSnapshot } from "../../ui/taskBoardViews";

const snapshot = (over: Partial<TaskViewSnapshot> = {}): TaskViewSnapshot => ({
  layout: "list",
  density: "compact",
  swimlane: "none",
  order: "priority",
  hiddenColumns: ["done"],
  cardFields: ["repo", "owner"],
  facet: { priority: "all", kind: "all", owner: "all", label: "all", severity: "all", due: "all", repository: "all" },
  search: "",
  ...over,
});

beforeEach(() => interfaceStore.reset());

describe("agents plane preferences", () => {
  it("hides a column on the first toggle, shows it on the second, and shows every column in one action", () => {
    agentPrefsStore.toggleAgentsColumn("changes");
    agentPrefsStore.toggleAgentsColumn("branch");
    expect(get(agentPrefsStore).agentsHiddenColumns).toEqual(["changes", "branch"]);
    agentPrefsStore.toggleAgentsColumn("changes");
    expect(get(agentPrefsStore).agentsHiddenColumns).toEqual(["branch"]);
    agentPrefsStore.showAllAgentsColumns();
    expect(get(agentPrefsStore).agentsHiddenColumns).toEqual([]);
  });

  it("flips compact rows and remembers the filter", () => {
    const before = get(agentPrefsStore).agentsCompact;
    agentPrefsStore.toggleAgentsCompact();
    expect(get(agentPrefsStore).agentsCompact).toBe(!before);
    agentPrefsStore.setAgentsFilter("attention");
    expect(get(agentPrefsStore).agentsFilter).toBe("attention");
  });
});

describe("task board preferences", () => {
  it("hides one repository's tasks and brings every repository back", () => {
    taskPrefsStore.toggleTaskRepositoryHidden("repo-a");
    taskPrefsStore.toggleTaskRepositoryHidden("repo-b");
    expect(get(taskPrefsStore).taskHiddenRepositories).toEqual(["repo-a", "repo-b"]);
    taskPrefsStore.toggleTaskRepositoryHidden("repo-a");
    expect(get(taskPrefsStore).taskHiddenRepositories).toEqual(["repo-b"]);
    taskPrefsStore.showAllTaskRepositories();
    expect(get(taskPrefsStore).taskHiddenRepositories).toEqual([]);
  });

  it("sanitizes card fields on the way in, whether set whole or toggled", () => {
    taskPrefsStore.setTaskCardFields(["repo", "due"]);
    expect(get(taskPrefsStore).taskCardFields).toEqual(["repo", "due"]);
    taskPrefsStore.toggleTaskCardField("labels");
    expect(get(taskPrefsStore).taskCardFields).toContain("labels");
    taskPrefsStore.toggleTaskCardField("labels");
    expect(get(taskPrefsStore).taskCardFields).not.toContain("labels");
  });

  it("accepts a known swimlane or order and falls back to the default for anything else", () => {
    taskPrefsStore.setTaskSwimlane("owner" as never);
    const lane = get(taskPrefsStore).taskSwimlane;
    taskPrefsStore.setTaskSwimlane("nonsense" as never);
    expect(get(taskPrefsStore).taskSwimlane).toBe("none");
    taskPrefsStore.setTaskSwimlane(lane);

    const defaultOrder = (interfaceStore.reset(), get(taskPrefsStore).taskOrder);
    taskPrefsStore.setTaskOrder("nonsense" as never);
    expect(get(taskPrefsStore).taskOrder).toBe(defaultOrder);
  });

  it("keeps a work-in-progress limit per board and removes it with null", () => {
    taskPrefsStore.setTaskWipLimit("global", "in_progress", 3);
    expect(get(taskPrefsStore).taskBoards.global.wip.in_progress).toBe(3);
    taskPrefsStore.setTaskWipLimit("global", "in_progress", null);
    expect(get(taskPrefsStore).taskBoards.global?.wip.in_progress).toBeUndefined();
  });

  it("saves a view under a name, replaces it by that name, applies it, and deletes it", () => {
    let n = 0;
    const newId = () => `view-${(n += 1)}`;
    const saved = taskPrefsStore.saveTaskView("global", "Mine", snapshot(), newId);
    expect(saved.ok).toBe(true);
    expect(get(taskPrefsStore).taskBoards.global.views.map((v) => v.name)).toEqual(["Mine"]);

    const replaced = taskPrefsStore.saveTaskView("global", "mine", snapshot({ density: "comfortable" }), newId);
    expect(replaced.ok && replaced.replaced).toBe(true);
    expect(get(taskPrefsStore).taskBoards.global.views).toHaveLength(1);

    const refused = taskPrefsStore.saveTaskView("not a board", "X", snapshot(), newId);
    expect(refused.ok).toBe(false);
    expect(get(taskPrefsStore).taskBoards.global.views).toHaveLength(1);

    const view = get(taskPrefsStore).taskBoards.global.views[0];
    taskPrefsStore.applyTaskView({ ...view, layout: "list", density: "compact", hiddenColumns: ["done"], cardFields: ["repo"] });
    expect(get(taskPrefsStore)).toMatchObject({ taskLayout: "list", taskDensity: "compact", taskHiddenColumns: ["done"], taskCardFields: ["repo"] });

    taskPrefsStore.deleteTaskView("global", view.id);
    expect(get(taskPrefsStore).taskBoards.global?.views ?? []).toEqual([]);
  });
});

describe("appearance and graph preferences", () => {
  it("holds the wallpaper intensity inside its range and treats a non-number as full strength", () => {
    interfaceStore.setWallpaperIntensity(5);
    expect(get(interfaceStore).wallpaperIntensity).toBe(1);
    interfaceStore.setWallpaperIntensity(-3);
    expect(get(interfaceStore).wallpaperIntensity).toBe(0.1);
    interfaceStore.setWallpaperIntensity(Number.NaN);
    expect(get(interfaceStore).wallpaperIntensity).toBe(1);
    interfaceStore.setWallpaperIntensity(0.4);
    expect(get(interfaceStore).wallpaperIntensity).toBe(0.4);
  });

  it("remembers the graph's ref scope and the terminal screen-reader mode", () => {
    interfaceStore.setGraphRefScope("all");
    interfaceStore.setTerminalScreenReader(true);
    expect(get(interfaceStore)).toMatchObject({ graphRefScope: "all", terminalScreenReader: true });
  });
});
