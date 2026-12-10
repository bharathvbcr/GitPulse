import { writable } from "svelte/store";
import {
  DEFAULT_TASK_CARD_FIELDS,
  isBoardLayout,
  isTaskDensity,
  sanitizeCardFields,
  sanitizeHiddenStatuses,
  toggleHiddenStatus,
  type BoardLayout,
  type TaskCardField,
  type TaskDensity,
} from "../ui/taskView";
import type { TaskStatus } from "../workbench/vocabulary";
import {
  sanitizeHiddenRepositories,
  toggleHiddenRepository,
} from "../workbench/taskHiddenRepositories";
import {
  DEFAULT_TASK_REPOSITORY_SORT,
  isTaskRepositorySort,
  type TaskRepositorySort,
} from "../workbench/taskRepositories";
import {
  deleteView,
  isSwimlane,
  isTaskOrder,
  sanitizeBoards,
  saveView,
  setWipLimit,
  type BoardPrefs,
  type SaveViewResult,
  type SavedTaskView,
  type Swimlane,
  type TaskOrder,
  type TaskViewSnapshot,
} from "../ui/taskBoardViews";
import {
  defaultHandoff,
  reconcileHandoff,
  sanitizeHandoff,
  type HandoffSettings,
} from "../workbench/taskHandoff";
import {
  flushRawPrefs,
  patchRawPrefs,
  prefBool,
  readRawPrefs,
  seedSlicePrefs,
  subscribePrefsLifecycle,
} from "./interfacePrefsStorage";

export interface TaskPrefs {
  taskLayout: BoardLayout;
  taskDensity: TaskDensity;
  taskHiddenColumns: TaskStatus[];
  taskHiddenRepositories: string[];
  taskCardFields: TaskCardField[];
  taskSwimlane: Swimlane;
  taskOrder: TaskOrder;
  taskBoards: Record<string, BoardPrefs>;
  taskShowArchivedWorkspaces: boolean;
  taskNavigatorCollapsed: boolean;
  taskRepositorySort: TaskRepositorySort;
  taskQuickAddAssist: boolean;
  taskHandoff: HandoffSettings;
}

function freshTaskDefaults(): TaskPrefs {
  return {
    taskLayout: "board",
    taskDensity: "comfortable",
    taskHiddenColumns: [],
    taskHiddenRepositories: [],
    taskCardFields: [...DEFAULT_TASK_CARD_FIELDS],
    taskSwimlane: "none",
    taskOrder: "priority",
    taskBoards: {},
    taskShowArchivedWorkspaces: true,
    taskNavigatorCollapsed: false,
    taskRepositorySort: DEFAULT_TASK_REPOSITORY_SORT,
    taskQuickAddAssist: false,
    taskHandoff: defaultHandoff(),
  };
}

function sanitizeTaskPrefs(raw: Record<string, unknown>): TaskPrefs {
  const defaults = freshTaskDefaults();
  return {
    taskLayout: isBoardLayout(raw.taskLayout) ? raw.taskLayout : defaults.taskLayout,
    taskDensity: isTaskDensity(raw.taskDensity) ? raw.taskDensity : defaults.taskDensity,
    taskHiddenColumns: sanitizeHiddenStatuses(raw.taskHiddenColumns),
    taskHiddenRepositories: sanitizeHiddenRepositories(raw.taskHiddenRepositories),
    taskCardFields: sanitizeCardFields(raw.taskCardFields),
    taskSwimlane: isSwimlane(raw.taskSwimlane) ? raw.taskSwimlane : defaults.taskSwimlane,
    taskOrder: isTaskOrder(raw.taskOrder) ? raw.taskOrder : defaults.taskOrder,
    taskBoards: sanitizeBoards(raw.taskBoards),
    taskShowArchivedWorkspaces: prefBool(
      raw.taskShowArchivedWorkspaces,
      defaults.taskShowArchivedWorkspaces,
    ),
    taskNavigatorCollapsed: prefBool(
      raw.taskNavigatorCollapsed,
      defaults.taskNavigatorCollapsed,
    ),
    taskRepositorySort: isTaskRepositorySort(raw.taskRepositorySort)
      ? raw.taskRepositorySort
      : defaults.taskRepositorySort,
    taskQuickAddAssist: prefBool(raw.taskQuickAddAssist, defaults.taskQuickAddAssist),
    taskHandoff: sanitizeHandoff(raw.taskHandoff),
  };
}

function createTaskPrefsStore() {
  let current = sanitizeTaskPrefs(readRawPrefs().raw);
  seedSlicePrefs(current as unknown as Record<string, unknown>);
  const { subscribe, set } = writable<TaskPrefs>(current);

  subscribePrefsLifecycle((event) => {
    if (event.type === "storage") {
      current = sanitizeTaskPrefs(event.raw);
      seedSlicePrefs(current as unknown as Record<string, unknown>);
      set(current);
    } else if (event.type === "reset") {
      current = freshTaskDefaults();
      seedSlicePrefs(current as unknown as Record<string, unknown>);
      set(current);
    } else if (event.type === "restoreUserDefaults") {
      current = {
        ...freshTaskDefaults(),
        taskBoards: sanitizeBoards(event.raw.taskBoards),
      };
      seedSlicePrefs(current as unknown as Record<string, unknown>);
      set(current);
    }
  });

  function patch(
    changes: Partial<TaskPrefs> | ((prefs: TaskPrefs) => Partial<TaskPrefs>),
  ) {
    const partial = typeof changes === "function" ? changes(current) : changes;
    const keys = Object.keys(partial) as (keyof TaskPrefs)[];
    if (keys.every((key) => Object.is(current[key], partial[key]))) return;
    current = { ...current, ...partial };
    set(current);
    patchRawPrefs(partial as Record<string, unknown>);
  }

  return {
    subscribe,
    flush: () => flushRawPrefs(),
    setTaskLayout: (taskLayout: BoardLayout) => patch({ taskLayout }),
    setTaskDensity: (taskDensity: TaskDensity) => patch({ taskDensity }),
    /** Adds or removes one status column; never hides the last visible one. */
    toggleTaskColumn: (status: TaskStatus) =>
      patch((prefs) => ({
        taskHiddenColumns: toggleHiddenStatus(prefs.taskHiddenColumns, status),
      })),
    showAllTaskColumns: () => patch({ taskHiddenColumns: [] }),
    /** Hides one repository's tasks from the global and workspace boards, or shows them again. */
    toggleTaskRepositoryHidden: (repositoryId: string) =>
      patch((prefs) => ({
        taskHiddenRepositories: toggleHiddenRepository(
          prefs.taskHiddenRepositories,
          repositoryId,
        ),
      })),
    showAllTaskRepositories: () => patch({ taskHiddenRepositories: [] }),
    setTaskCardFields: (fields: readonly TaskCardField[]) =>
      patch({ taskCardFields: sanitizeCardFields([...fields]) }),
    toggleTaskCardField: (field: TaskCardField) =>
      patch((prefs) => ({
        taskCardFields: sanitizeCardFields(
          prefs.taskCardFields.includes(field)
            ? prefs.taskCardFields.filter((entry) => entry !== field)
            : [...prefs.taskCardFields, field],
        ),
      })),
    setTaskSwimlane: (lane: Swimlane) =>
      patch({ taskSwimlane: isSwimlane(lane) ? lane : "none" }),
    setTaskOrder: (order: TaskOrder) =>
      patch({ taskOrder: isTaskOrder(order) ? order : "priority" }),
    /** A column's work-in-progress limit on one board; null removes it. */
    setTaskWipLimit: (board: string, status: TaskStatus, limit: number | null) =>
      patch((prefs) => ({
        taskBoards: setWipLimit(prefs.taskBoards, board, status, limit),
      })),
    saveTaskView: (
      board: string,
      name: string,
      snapshot: TaskViewSnapshot,
      newId: () => string,
    ): SaveViewResult => {
      let result: SaveViewResult = { ok: false, reason: "The view was not saved." };
      patch((prefs) => {
        result = saveView(prefs.taskBoards, board, name, snapshot, newId);
        return result.ok ? { taskBoards: result.boards } : {};
      });
      return result;
    },
    deleteTaskView: (board: string, id: string) =>
      patch((prefs) => ({ taskBoards: deleteView(prefs.taskBoards, board, id) })),
    /** Put a saved view's layout preferences back; the board restores its own filters. */
    applyTaskView: (view: SavedTaskView) =>
      patch({
        taskLayout: view.layout,
        taskDensity: view.density,
        taskSwimlane: view.swimlane,
        taskOrder: view.order,
        taskHiddenColumns: [...view.hiddenColumns],
        taskCardFields: [...view.cardFields],
      }),
    setTaskShowArchivedWorkspaces: (show: boolean) =>
      patch({ taskShowArchivedWorkspaces: show }),
    setTaskNavigatorCollapsed: (collapsed: boolean) =>
      patch({ taskNavigatorCollapsed: collapsed }),
    setTaskRepositorySort: (sort: TaskRepositorySort) =>
      patch({
        taskRepositorySort: isTaskRepositorySort(sort)
          ? sort
          : DEFAULT_TASK_REPOSITORY_SORT,
      }),
    setTaskQuickAddAssist: (assist: boolean) => patch({ taskQuickAddAssist: assist }),
    setTaskHandoff: (settings: HandoffSettings) =>
      patch({ taskHandoff: sanitizeHandoff(reconcileHandoff(settings)) }),
    /** Restores every Tasks board view preference without touching saved views or hidden repos. */
    resetTaskView: () => {
      const defaults = freshTaskDefaults();
      patch({
        taskLayout: defaults.taskLayout,
        taskDensity: defaults.taskDensity,
        taskHiddenColumns: [],
        taskCardFields: [...DEFAULT_TASK_CARD_FIELDS],
        taskSwimlane: defaults.taskSwimlane,
        taskOrder: defaults.taskOrder,
        taskShowArchivedWorkspaces: defaults.taskShowArchivedWorkspaces,
        taskNavigatorCollapsed: defaults.taskNavigatorCollapsed,
        taskRepositorySort: defaults.taskRepositorySort,
        taskQuickAddAssist: defaults.taskQuickAddAssist,
        taskHandoff: defaultHandoff(),
      });
    },
    reset: () => {
      const defaults = freshTaskDefaults();
      patch(defaults);
    },
  };
}

export const taskPrefsStore = createTaskPrefsStore();
