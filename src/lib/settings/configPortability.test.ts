import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  detectImportFormat,
  exportWaylodeConfig,
  exportWorkspaceBundle,
  importUnifiedWorkspaceJson,
  importWaylodeConfig,
  parseWaylodeConfig,
  serializeWaylodeConfig,
} from "./configPortability";
import { PROFILE_SCHEMA_ID, TOOLS_EXPORT_SCHEMA_ID, exportProfileDocument } from "./profiles";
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

  it("exports a unified workspace bundle and auto-detects all three schemas on import", async () => {
    interfaceStore.setSidebarSide("right");
    interfaceStore.setPreferredEditor({ custom: "zed --add {file}:{line}" });
    keymapStore.applyPreset("vim-triage");
    keymapStore.setLeaderKey("Space");
    notificationRoutingStore.setFocusDnd(true);
    splitRecipesStore.save({
      id: "r-unified",
      name: "Dual Pane",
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
      createdAt: 2000,
    });

    const bundle = exportWorkspaceBundle("Workstation", ["view:mavi"]);
    expect(bundle.schema).toBe(PROFILE_SCHEMA_ID);
    expect(bundle.settings.sidebarSide).toBe("right");
    expect(bundle.settings.disabledFeatures).toEqual(["view:mavi"]);
    expect(bundle.config.keybindings.preset).toBe("vim-triage");
    expect(bundle.config.terminalRecipes).toHaveLength(1);
    expect(detectImportFormat(bundle)).toBe("profile");

    // Reset stores and import the unified bundle.
    interfaceStore.reset();
    keymapStore.resetToDefaults();
    splitRecipesStore.clear();
    notificationRoutingStore.setFocusDnd(false);

    const savedDisabled: string[][] = [];
    const importTools = vi.fn(async () => ({}));
    const unifiedResult = await importUnifiedWorkspaceJson(JSON.stringify(bundle), {
      saveDisabledFeatures: async (ids) => {
        savedDisabled.push([...ids]);
        return true;
      },
      getCurrentDisabledFeatures: () => savedDisabled.at(-1) ?? [],
      importTools,
    });
    expect(unifiedResult.ok).toBe(true);
    if (unifiedResult.ok) {
      expect(unifiedResult.kind).toBe("profile");
    }
    expect(savedDisabled).toEqual([["view:mavi"]]);
    expect(get(interfaceStore).sidebarSide).toBe("right");
    expect(get(interfaceStore).preferredEditor).toEqual({ custom: "zed --add {file}:{line}" });
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(get(notificationRoutingStore).focusDnd).toBe(true);
    expect(splitRecipesStore.getAll()).toHaveLength(1);
    expect(importTools).not.toHaveBeenCalled();

    // Legacy UI-only waylode-profile/1 leaves keybindings & recipes untouched.
    const legacyProfile = exportProfileDocument(get(interfaceStore), "Legacy UI", []);
    interfaceStore.setSidebarSide("left");
    const legacyProfileResult = await importUnifiedWorkspaceJson(JSON.stringify(legacyProfile), {
      saveDisabledFeatures: async () => true,
      getCurrentDisabledFeatures: () => [],
      importTools,
    });
    expect(legacyProfileResult.ok).toBe(true);
    expect(get(interfaceStore).sidebarSide).toBe("right");
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(splitRecipesStore.getAll()).toHaveLength(1);

    // Legacy PortableWaylodeConfig auto-detects and applies without touching sidebarSide.
    const legacyConfig = exportWaylodeConfig();
    expect(detectImportFormat(legacyConfig)).toBe("legacy-config");
    keymapStore.resetToDefaults();
    splitRecipesStore.clear();
    const legacyConfigResult = await importUnifiedWorkspaceJson(JSON.stringify(legacyConfig), {
      saveDisabledFeatures: async () => true,
      getCurrentDisabledFeatures: () => [],
      importTools,
    });
    expect(legacyConfigResult.ok).toBe(true);
    if (legacyConfigResult.ok) {
      expect(legacyConfigResult.kind).toBe("legacy-config");
    }
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(splitRecipesStore.getAll()).toHaveLength(1);
    expect(get(interfaceStore).sidebarSide).toBe("right");

    // waylode-tools-export/1 auto-detects and routes only to importTools.
    const toolsPayload = { schema: TOOLS_EXPORT_SCHEMA_ID, session_alerts: {} };
    expect(detectImportFormat(toolsPayload)).toBe("tools");
    const toolsResult = await importUnifiedWorkspaceJson(JSON.stringify(toolsPayload), {
      saveDisabledFeatures: async () => true,
      getCurrentDisabledFeatures: () => [],
      importTools,
    });
    expect(toolsResult.ok).toBe(true);
    if (toolsResult.ok) {
      expect(toolsResult.kind).toBe("tools");
    }
    expect(importTools).toHaveBeenCalledWith(toolsPayload);
  });

  it("aborts unified import without mutating stores if featureStore.save rejects disabledFeatures", async () => {
    const bundle = {
      schema: PROFILE_SCHEMA_ID,
      name: "Rejected",
      exportedAt: 1000,
      settings: {
        sidebarSide: "right",
        disabledFeatures: ["view:mavi"],
      },
      config: {
        version: 1,
        exportedAt: "2026-01-01T00:00:00.000Z",
        keybindings: { preset: "vim-triage", leaderKey: "Space", keys: keymapStore.getState().keys },
        editor: { preferredEditor: { custom: "zed {file}" } },
        notifications: { routing: { focusDnd: true, allowBlockingInFocus: true, mutedRepos: ["/r"], mutedLanes: [] } },
        terminalRecipes: [
          {
            id: "r-abort",
            name: "Should not apply",
            tree: { kind: "leaf", slot: 0 },
            panes: [{ slot: 0, label: "Shell", launcher: "shell" }],
            createdAt: 3000,
          },
        ],
      },
    };

    const result = await importUnifiedWorkspaceJson(bundle, {
      saveDisabledFeatures: async () => false,
      getFeatureError: () => "Disk read-only",
      getCurrentDisabledFeatures: () => [],
      importTools: async () => ({}),
    });

    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(result.error).toContain("Disk read-only");
    }
    expect(get(interfaceStore).sidebarSide).toBe("left");
    expect(keymapStore.getState().preset).toBe("default");
    expect(get(notificationRoutingStore).focusDnd).toBe(false);
    expect(splitRecipesStore.getAll()).toHaveLength(0);
  });

  it("serializes overlapping imports so an earlier slow import cannot overwrite a later one", async () => {
    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((resolve) => {
      releaseFirst = resolve;
    });

    const firstBundle = {
      schema: PROFILE_SCHEMA_ID,
      name: "Earlier",
      exportedAt: 1000,
      settings: { sidebarSide: "right", disabledFeatures: ["view:mavi"] },
    };
    const secondBundle = {
      schema: PROFILE_SCHEMA_ID,
      name: "Later",
      exportedAt: 2000,
      settings: { sidebarSide: "left" },
    };

    const p1 = importUnifiedWorkspaceJson(firstBundle, {
      saveDisabledFeatures: async () => {
        await firstGate;
        return true;
      },
      getCurrentDisabledFeatures: () => ["view:mavi"],
      importTools: async () => ({}),
    });
    const p2 = importUnifiedWorkspaceJson(secondBundle, {
      saveDisabledFeatures: async () => true,
      getCurrentDisabledFeatures: () => [],
      importTools: async () => ({}),
    });

    releaseFirst();
    const [r1, r2] = await Promise.all([p1, p2]);
    expect(r1.ok).toBe(true);
    expect(r2.ok).toBe(true);
    expect(get(interfaceStore).sidebarSide).toBe("left");
  });
});
