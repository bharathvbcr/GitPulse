import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import {
  dismissChecklist,
  gettingStartedStore,
  markChecklistItem,
  resetChecklist,
  setChecklistCollapsed,
  toggleChecklistCollapsed,
} from "./gettingStartedStore";

describe("gettingStartedStore", () => {
  beforeEach(() => {
    interfaceStore.reset();
    resetChecklist();
  });

  it("starts collapsed, visible, with 0 of 4 items completed", () => {
    const state = get(gettingStartedStore);
    expect(state.collapsed).toBe(true);
    expect(state.dismissed).toBe(false);
    expect(state.completedCount).toBe(0);
    expect(state.totalCount).toBe(4);
    expect(state.allCompleted).toBe(false);
    expect(state.completed).toEqual({
      openRepo: false,
      chooseMode: false,
      tryPalette: false,
      optionalTools: false,
    });
  });

  it("marks individual checklist items completed and updates count idempotently", () => {
    markChecklistItem("openRepo");
    expect(get(gettingStartedStore).completed.openRepo).toBe(true);
    expect(get(gettingStartedStore).completedCount).toBe(1);

    markChecklistItem("openRepo");
    expect(get(gettingStartedStore).completedCount).toBe(1);

    markChecklistItem("tryPalette");
    markChecklistItem("chooseMode");
    markChecklistItem("optionalTools");
    expect(get(gettingStartedStore).completedCount).toBe(4);
    expect(get(gettingStartedStore).allCompleted).toBe(true);
  });

  it("treats chooseMode as completed when a built-in workspace preset is active", () => {
    interfaceStore.applySettingsPatch({ activeProfileId: "pure-git" });
    expect(get(gettingStartedStore).completed.chooseMode).toBe(true);
    expect(get(gettingStartedStore).completedCount).toBe(1);
  });

  it("persists collapsed and dismissed state in interfaceStore", () => {
    setChecklistCollapsed(false);
    expect(get(gettingStartedStore).collapsed).toBe(false);
    expect(get(interfaceStore).gettingStarted.collapsed).toBe(false);

    toggleChecklistCollapsed();
    expect(get(gettingStartedStore).collapsed).toBe(true);
    expect(get(interfaceStore).gettingStarted.collapsed).toBe(true);

    dismissChecklist();
    expect(get(gettingStartedStore).dismissed).toBe(true);
    expect(get(interfaceStore).gettingStarted.dismissed).toBe(true);
  });
});
