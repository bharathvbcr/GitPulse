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
import { resetHostPlatformForTests } from "../stores/platformStore";
import { splitRecipesStore } from "../terminal/splitRecipes";
import { notificationRoutingStore } from "../notifications/routing";

afterEach(() => {
  resetHostPlatformForTests();
  keymapStore.resetToDefaults();
  interfaceStore.reset();
  splitRecipesStore.clear();
  notificationRoutingStore.setFocusDnd(false);
  notificationRoutingStore.setAllowBlockingInFocus(false);
  notificationRoutingStore.clearMutes();
});

describe("configPortability", () => {
  it("round-trips keybindings, editor template, notifications, and terminal recipes", () => {
    keymapStore.applyPreset("vim-triage");
    keymapStore.setLeaderKey("Space");
    keymapStore.rebindAction("global", "focus.toggle", "Alt+Shift+Z");
    interfaceStore.setPreferredEditor({ custom: "zed --add {file}:{line}" });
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
      appliedNotifications: true,
      appliedRecipesCount: 1,
    });
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(keymapStore.getState().leaderKey).toBe("Space");
    expect(get(interfaceStore).preferredEditor).toEqual({ custom: "zed --add {file}:{line}" });
    expect(get(notificationRoutingStore).focusDnd).toBe(true);
    expect(get(notificationRoutingStore).mutedRepos).toContain("/repo/noisy");
    expect(splitRecipesStore.getAll()).toHaveLength(1);
  });

  it("rejects malformed JSON cleanly in both parseWaylodeConfig and importWaylodeConfig", () => {
    expect(() => parseWaylodeConfig("{not-json")).toThrow("Config JSON is not valid JSON.");
    expect(() => parseWaylodeConfig("[]")).toThrow("Config root must be a JSON object.");
    expect(() => importWaylodeConfig("{not-json")).toThrow("Config JSON is not valid JSON.");
    expect(() => importWaylodeConfig("[]")).toThrow("Config root must be a JSON object.");
  });

  it("round-trips interfaceStore.keymapOverrides alongside keymapStore keys and rejects unsafe overrides", () => {
    resetHostPlatformForTests({
      os: "macos",
      dock_hiding: true,
      browser_sessions: true,
      native_material: true,
      liquid_glass: true,
      high_refresh: true,
    });
    interfaceStore.setKeymapOverride("view.code", "⌃⇧7");
    interfaceStore.setKeymapOverride("surface.agents", "⌘⇧G");

    const exported = exportWaylodeConfig();
    expect(exported.keybindings.keymapOverrides).toEqual({
      "view.code": "⌃⇧7",
      "surface.agents": "⌘⇧G",
    });

    const json = serializeWaylodeConfig(exported);
    keymapStore.resetToDefaults();
    interfaceStore.reset();

    importWaylodeConfig(json);
    expect(get(interfaceStore).keymapOverrides["view.code"]).toBe("⌃⇧7");
    expect(get(interfaceStore).keymapOverrides["surface.agents"]).toBeTruthy();
    expect(keymapStore.getState().keys.global["CmdOrCtrl+Shift+G"]).toBe("agents.open");

    // Unsafe overrides in imported JSON are ignored while valid ones apply.
    const unsafeJson = JSON.stringify({
      version: 1,
      keybindings: {
        preset: "default",
        leaderKey: "Ctrl+Space",
        keys: keymapStore.getState().keys,
        keymapOverrides: {
          "view.code": "Escape",
          "zen.toggle": "⌥⇧Y",
        },
      },
    });
    importWaylodeConfig(unsafeJson);
    expect(get(interfaceStore).keymapOverrides["view.code"]).toBeUndefined();
    expect(get(interfaceStore).keymapOverrides["zen.toggle"]).toBe("⌥⇧Y");
  });
});
