// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

  it("exports canonical keybindings.json schema and imports both standalone and legacy keybinding payloads", () => {
    keymapStore.rebindAction("global", "git.fetch", "Alt+Shift+F");
    const exported = exportWaylodeConfig();
    expect(exported.keybindings.version).toBe(2);
    expect(exported.keybindings.leader_key).toBe("Ctrl+Space");
    expect(exported.keybindings.global["Alt+Shift+F"]).toBe("git.fetch");

    // Standalone keybindings.json root import
    keymapStore.resetToDefaults();
    const standaloneSummary = importWaylodeConfig(
      JSON.stringify({
        version: 1,
        preset: "vim-triage",
        leader_key: "Ctrl+B",
        global: { "CmdOrCtrl+J": "palette.open" },
      }),
    );
    expect(standaloneSummary.appliedKeybindings).toBe(true);
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(keymapStore.getState().leaderKey).toBe("Ctrl+B");
    expect(keymapStore.getState().keys.global?.["CmdOrCtrl+J"]).toBe("palette.open");

    // Legacy { keybindings: { preset, leaderKey, keys } } import
    keymapStore.resetToDefaults();
    const legacySummary = importWaylodeConfig(
      JSON.stringify({
        version: 1,
        keybindings: {
          preset: "default",
          leaderKey: "Space",
          keys: {
            global: { "Alt+Shift+P": "git.pull" },
            terminal: {},
            tasks: {},
            diff: {},
            views: {},
            leader: {},
          },
        },
      }),
    );
    expect(legacySummary.appliedKeybindings).toBe(true);
    expect(keymapStore.getState().leaderKey).toBe("Space");
    expect(keymapStore.getState().keys.global?.["Alt+Shift+P"]).toBe("git.pull");
  });

  it("round-trips the git-keyboard preset and migrates legacy keymapOverrides", () => {
    keymapStore.applyPreset("git-keyboard");
    const json = serializeWaylodeConfig(exportWaylodeConfig());
    keymapStore.resetToDefaults();
    const summary = importWaylodeConfig(json);
    expect(summary.appliedKeybindings).toBe(true);
    expect(keymapStore.getState().preset).toBe("git-keyboard");
    expect(keymapStore.getState().keys.views.history?.j).toBe("git.graph_next");

    keymapStore.resetToDefaults();
    const legacySummary = importWaylodeConfig({
      version: 1,
      keymapOverrides: {
        "palette.open": "CmdOrCtrl+J",
      },
    });
    expect(legacySummary.appliedKeybindings).toBe(true);
    expect(keymapStore.chordForAction("palette.open")).toBe("CmdOrCtrl+J");
  });
});
