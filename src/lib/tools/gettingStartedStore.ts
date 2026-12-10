import { derived, get } from "svelte/store";
import { interfaceStore, type GettingStartedCompleted } from "../stores/interfaceStore";

export type GettingStartedItemId = keyof GettingStartedCompleted;

export const GETTING_STARTED_ITEMS: readonly GettingStartedItemId[] = [
  "openRepo",
  "chooseMode",
  "tryPalette",
  "optionalTools",
];

const BUILTIN_PRESET_IDS = new Set(["full-agentic", "pure-git", "minimal"]);

export interface GettingStartedState {
  collapsed: boolean;
  dismissed: boolean;
  completed: GettingStartedCompleted;
  completedCount: number;
  totalCount: number;
  allCompleted: boolean;
}

export const gettingStartedStore = derived(interfaceStore, ($prefs): GettingStartedState => {
  const persisted = $prefs.gettingStarted;
  const completed: GettingStartedCompleted = {
    openRepo: persisted.completed.openRepo,
    chooseMode:
      persisted.completed.chooseMode ||
      Boolean($prefs.activeProfileId && BUILTIN_PRESET_IDS.has($prefs.activeProfileId)),
    tryPalette: persisted.completed.tryPalette,
    optionalTools: persisted.completed.optionalTools,
  };
  const completedCount = GETTING_STARTED_ITEMS.filter((id) => completed[id]).length;
  const totalCount = GETTING_STARTED_ITEMS.length;
  return {
    collapsed: persisted.collapsed,
    dismissed: persisted.dismissed,
    completed,
    completedCount,
    totalCount,
    allCompleted: completedCount === totalCount,
  };
});

export function markChecklistItem(id: GettingStartedItemId): void {
  const current = get(interfaceStore).gettingStarted;
  if (current.completed[id]) return;
  interfaceStore.updateGettingStarted((state) => ({
    ...state,
    completed: {
      ...state.completed,
      [id]: true,
    },
  }));
}

export function setChecklistCollapsed(collapsed: boolean): void {
  const current = get(interfaceStore).gettingStarted;
  if (current.collapsed === collapsed) return;
  interfaceStore.updateGettingStarted((state) => ({
    ...state,
    collapsed,
  }));
}

export function toggleChecklistCollapsed(): void {
  interfaceStore.updateGettingStarted((state) => ({
    ...state,
    collapsed: !state.collapsed,
  }));
}

export function dismissChecklist(): void {
  const current = get(interfaceStore).gettingStarted;
  if (current.dismissed) return;
  interfaceStore.updateGettingStarted((state) => ({
    ...state,
    dismissed: true,
  }));
}

export function resetChecklist(): void {
  interfaceStore.updateGettingStarted(() => ({
    collapsed: true,
    dismissed: false,
    completed: {
      openRepo: false,
      chooseMode: false,
      tryPalette: false,
      optionalTools: false,
    },
  }));
}
