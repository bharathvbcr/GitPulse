// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { DEFAULT_KEYS, keymapStore } from "../stores/keymapStore";
import { cancelPrompt, completePrompt, promptState } from "../stores/modalStore";
import { ACTION_DURATION_MS, toastStore } from "../stores/toastStore";
import { LAYERS } from "../ui/layers";
import { SECTION_RESET_FIELDS } from "../ui/settingsCatalog";
import { THEME_SCHEMA_ID, validateTheme, type GitPulseTheme } from "../ui/appearance/themeSchema";
import {
  applyKeymapPresetWithUndo,
  confirmResetKeybindingsFile,
  resetAppearanceWithUndo,
  resetKeymapWithUndo,
  resetSectionWithUndo,
} from "./bulkResetUndo";

function savedThemeFixture(name: string, appearance: "dark" | "light"): GitPulseTheme {
  const checked = validateTheme({
    schema: THEME_SCHEMA_ID,
    name,
    appearance,
    colors: { base: appearance === "dark" ? "#101418" : "#f8fafc", accent: "#4cc9ff" },
  });
  if (!checked.ok) throw new Error("invalid theme fixture");
  return checked.theme;
}

describe("bulkResetUndo", () => {
  beforeEach(() => {
    toastStore.clear();
    cancelPrompt();
    interfaceStore.reset();
    keymapStore.setPersistenceHandler(null);
    keymapStore.resetToDefaults({ force: true });
  });

  afterEach(() => {
    toastStore.clear();
    cancelPrompt();
    interfaceStore.reset();
    keymapStore.setPersistenceHandler(null);
    keymapStore.resetToDefaults({ force: true });
  });

  it("posts an Undo toast on resetSectionWithUndo and restores prior fields without overwriting user libraries", () => {
    interfaceStore.setZenMode(true);
    interfaceStore.setSidebarSide("right");
    interfaceStore.setStatusBarWidget("language", false);
    interfaceStore.saveProfile({
      id: "keep-profile",
      name: "Keep Profile",
      schema: "waylode-profile/1",
      createdAt: 1,
      payload: {},
    });

    resetSectionWithUndo("Layout", SECTION_RESET_FIELDS.layout!);

    expect(get(interfaceStore).zenMode).toBe(false);
    expect(get(interfaceStore).sidebarSide).toBe("left");
    expect(get(interfaceStore).statusBarWidgets.language).toBe(true);

    const toasts = get(toastStore);
    expect(toasts).toHaveLength(1);
    expect(toasts[0].message).toContain("Layout");
    expect(toasts[0].duration).toBe(ACTION_DURATION_MS);
    expect(toasts[0].action?.label).toBe("Undo");

    // Save a new profile after the reset; Undo must not wipe it.
    interfaceStore.saveProfile({
      id: "after-reset",
      name: "After Reset",
      schema: "waylode-profile/1",
      createdAt: 2,
      payload: {},
    });

    toasts[0].action?.onClick();

    const restored = get(interfaceStore);
    expect(restored.zenMode).toBe(true);
    expect(restored.sidebarSide).toBe("right");
    expect(restored.statusBarWidgets.language).toBe(false);
    expect(restored.savedProfiles.map((p) => p.id)).toEqual(["after-reset", "keep-profile"]);
  });

  it("posts an Undo toast on resetAppearanceWithUndo and restores appearance without overwriting saved themes", () => {
    interfaceStore.setAccent("green");
    interfaceStore.setFontUi("IBM Plex Sans");
    interfaceStore.setDensity("compact");
    interfaceStore.setHoldChromeContrast(true);
    interfaceStore.setNativeGlass(true);
    interfaceStore.setHighRefresh(true);
    interfaceStore.saveTheme(savedThemeFixture("Saved Before", "dark"));

    resetAppearanceWithUndo();

    const afterReset = get(interfaceStore);
    expect(afterReset.accent).not.toBe("green");
    expect(afterReset.fontUi).toBe("");
    expect(afterReset.density).toBe("comfortable");
    expect(afterReset.holdChromeContrast).toBe(false);
    expect(afterReset.nativeGlass).toBe(false);
    expect(afterReset.highRefresh).toBe(false);

    const toasts = get(toastStore);
    expect(toasts).toHaveLength(1);
    expect(toasts[0].duration).toBe(ACTION_DURATION_MS);
    expect(toasts[0].action?.label).toBe("Undo");

    // Add another saved theme after the reset; Undo must keep both saved themes.
    interfaceStore.saveTheme(savedThemeFixture("Saved After", "light"));

    toasts[0].action?.onClick();

    const restored = get(interfaceStore);
    expect(restored.accent).toBe("green");
    expect(restored.fontUi).toBe("IBM Plex Sans");
    expect(restored.density).toBe("compact");
    expect(restored.holdChromeContrast).toBe(true);
    expect(restored.nativeGlass).toBe(true);
    expect(restored.highRefresh).toBe(true);
    expect(restored.savedThemes.map((t) => t.name)).toEqual(["Saved After", "Saved Before"]);
  });

  it("posts an Undo toast on resetKeymapWithUndo and restores prior preset, leader key, and custom chords", () => {
    keymapStore.applyPreset("vim-triage");
    keymapStore.setLeaderKey("Alt+Space");
    keymapStore.rebindAction("global", "palette.open", "CmdOrCtrl+Shift+X");

    resetKeymapWithUndo();

    expect(keymapStore.getState().preset).toBe("default");
    expect(keymapStore.getState().leaderKey).toBe("Ctrl+Space");
    expect(keymapStore.chordForAction("palette.open", "global")).not.toBe("CmdOrCtrl+Shift+X");

    const toasts = get(toastStore);
    expect(toasts).toHaveLength(1);
    expect(toasts[0].duration).toBe(ACTION_DURATION_MS);
    expect(toasts[0].action?.label).toBe("Undo");

    toasts[0].action?.onClick();

    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(keymapStore.getState().leaderKey).toBe("Alt+Space");
    expect(keymapStore.chordForAction("palette.open", "global")).toBe("CmdOrCtrl+Shift+X");
  });

  it("posts an Undo toast on applyKeymapPresetWithUndo and restores prior preset, leader key, and custom chords", () => {
    keymapStore.setLeaderKey("Ctrl+G");
    keymapStore.rebindAction("global", "git.fetch", "Alt+Shift+F");

    applyKeymapPresetWithUndo("git-keyboard");

    expect(keymapStore.getState().preset).toBe("git-keyboard");
    expect(keymapStore.chordForAction("git.fetch", "global")).not.toBe("Alt+Shift+F");

    const toasts = get(toastStore);
    expect(toasts).toHaveLength(1);
    expect(toasts[0].message).toContain("Git Keyboard");
    expect(toasts[0].duration).toBe(ACTION_DURATION_MS);
    expect(toasts[0].action?.label).toBe("Undo");

    toasts[0].action?.onClick();

    expect(keymapStore.getState().preset).toBe("default");
    expect(keymapStore.getState().leaderKey).toBe("Ctrl+G");
    expect(keymapStore.chordForAction("git.fetch", "global")).toBe("Alt+Shift+F");
  });

  it("guards confirmResetKeybindingsFile with a destructive askConfirm and leaves keybindings.json untouched on cancel", async () => {
    const persist = vi.fn(async () => true);
    keymapStore.setPersistenceHandler(persist);
    keymapStore.applySnapshot({
      config_dir: "~/.config/waylode",
      file_exists: true,
      ui: {},
      keys: DEFAULT_KEYS,
      errors: [
        {
          file: "~/.config/waylode/keybindings.json",
          message: "expected `,` or `}` at line 4",
          sidecar_path: "",
        },
      ],
      migrated: false,
      revision: 2,
    });
    persist.mockClear();

    // Cancel path
    const cancelRun = confirmResetKeybindingsFile();
    const pendingCancel = get(promptState);
    expect(pendingCancel?.options.mode).toBe("confirm");
    if (pendingCancel?.options.mode === "confirm") {
      expect(pendingCancel.options.destructive).toBe(true);
    }
    cancelPrompt();
    expect(await cancelRun).toBe(false);
    expect(persist).not.toHaveBeenCalled();
    expect(keymapStore.getState().errors).toHaveLength(1);
    expect(get(toastStore)).toHaveLength(0);

    // Confirm path
    const confirmRun = confirmResetKeybindingsFile();
    expect(get(promptState)?.options.mode).toBe("confirm");
    completePrompt(true);
    expect(await confirmRun).toBe(true);
    expect(persist).toHaveBeenCalledTimes(1);
    expect(persist).toHaveBeenCalledWith(expect.anything(), { force: true });
    expect(keymapStore.getState().errors).toEqual([]);
    // File overwrite must not offer an Undo toast because unparsed raw JSON is gone.
    expect(get(toastStore)).toHaveLength(0);
  });

  it("keeps Undo toasts layered above SettingsModal, ShortcutsModal, and confirm prompts", () => {
    expect(LAYERS.TOAST).toBeGreaterThan(LAYERS.MODAL);
    expect(LAYERS.TOAST).toBeGreaterThan(LAYERS.PROMPT);
  });
});
