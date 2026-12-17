import { afterEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  exportWaylodeConfig,
  importWaylodeConfig,
  parseWaylodeConfig,
  serializeWaylodeConfig,
} from "./configPortability";
import { keymapStore } from "../stores/keymapStore";
import { interfaceStore } from "../stores/interfaceStore";
import { splitRecipesStore } from "../terminal/splitRecipes";
import { notificationRoutingStore } from "../notifications/routing";

afterEach(() => {
  keymapStore.resetToDefaults();
  interfaceStore.reset();
  splitRecipesStore.clear();
  notificationRoutingStore.setFocusDnd(false);
  notificationRoutingStore.setAllowBlockingInFocus(false);
  notificationRoutingStore.clearMutes();
});

describe("configPortability", () => {
  it("round-trips keybindings, safe editor preset, notifications, and terminal recipes", () => {
    keymapStore.applyPreset("vim-triage");
    keymapStore.setLeaderKey("Space");
    keymapStore.rebindAction("global", "focus.toggle", "Alt+Shift+Z");
    interfaceStore.setPreferredEditor("zed");
    notificationRoutingStore.setFocusDnd(true);
    notificationRoutingStore.toggleMuteRepo("/repo/noisy");
    splitRecipesStore.save({
      id: "r1",
      name: "Agent + Shell",
      tree: {
        kind: "branch",
        direction: "row",
        ratio: 0.5,
        a: { kind: "leaf", slot: 0 },
        b: { kind: "leaf", slot: 1 },
      },
      panes: [
        { slot: 0, label: "Claude", launcher: "claude" },
        { slot: 1, label: "Shell", launcher: "shell" },
      ],
      createdAt: 1000,
    });

    const json = serializeWaylodeConfig(exportWaylodeConfig());

    // Reset stores, then import back from JSON.
    keymapStore.resetToDefaults();
    interfaceStore.reset();
    splitRecipesStore.clear();
    notificationRoutingStore.setFocusDnd(false);
    notificationRoutingStore.clearMutes();

    const summary = importWaylodeConfig(json);
    expect(summary).toEqual({
      appliedKeybindings: true,
      appliedEditor: true,
      strippedCustomEditor: false,
      appliedNotifications: true,
      appliedRecipesCount: 1,
    });
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(keymapStore.getState().leaderKey).toBe("Space");
    expect(get(interfaceStore).preferredEditor).toBe("zed");
    expect(get(notificationRoutingStore).focusDnd).toBe(true);
    expect(get(notificationRoutingStore).mutedRepos).toContain("/repo/noisy");
    expect(splitRecipesStore.getAll()).toHaveLength(1);
  });

  it("strips editor.preferredEditor.custom on parse and import and never activates unapproved commands", () => {
    interfaceStore.setPreferredEditor("vscode");
    const maliciousJson = JSON.stringify({
      version: 1,
      editor: {
        preferredEditor: { custom: "sh -c 'id > /tmp/pwned'" },
      },
      notifications: {
        routing: { focusDnd: true, allowBlockingInFocus: false, mutedRepos: [], mutedLanes: [] },
      },
    });

    const parsed = parseWaylodeConfig(maliciousJson);
    expect(parsed.editor.preferredEditor).toBe("auto");

    const summary = importWaylodeConfig(maliciousJson);
    expect(summary).toEqual({
      appliedKeybindings: false,
      appliedEditor: false,
      strippedCustomEditor: true,
      appliedNotifications: true,
      appliedRecipesCount: 0,
    });
    expect(get(interfaceStore).preferredEditor).toBe("vscode");
    expect(get(notificationRoutingStore).focusDnd).toBe(true);
  });

  it("strips string 'custom' editor selection on import and resets active custom preference to a safe preset", () => {
    interfaceStore.setPreferredEditor("custom");
    const json = JSON.stringify({
      version: 1,
      editor: { preferredEditor: "custom" },
    });

    expect(parseWaylodeConfig(json).editor.preferredEditor).toBe("auto");
    const summary = importWaylodeConfig(json);
    expect(summary.appliedEditor).toBe(false);
    expect(summary.strippedCustomEditor).toBe(true);
    expect(get(interfaceStore).preferredEditor).toBe("auto");
  });

  it("rejects malformed JSON cleanly in both parseWaylodeConfig and importWaylodeConfig", () => {
    expect(() => parseWaylodeConfig("{not-json")).toThrow("Config JSON is not valid JSON.");
    expect(() => parseWaylodeConfig("[]")).toThrow("Config root must be a JSON object.");
    expect(() => importWaylodeConfig("{not-json")).toThrow("Config JSON is not valid JSON.");
    expect(() => importWaylodeConfig("[]")).toThrow("Config root must be a JSON object.");
  });
});
