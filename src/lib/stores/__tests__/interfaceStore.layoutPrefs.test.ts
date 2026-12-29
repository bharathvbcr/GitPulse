// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, it, expect, beforeEach, vi } from "vitest";
import { get } from "svelte/store";
import {
  DEFAULT_INTERFACE_PREFS,
  interfaceStore,
  type SavedInterfaceProfile,
  type SidebarSide,
  type TerminalDockPosition,
  type TerminalReopenSplits,
} from "../interfaceStore";
import { memoryStorage, VIEW_TABS, type ViewTab } from "../../repos/persist";
import type { GlobalSurfaceName } from "../../features/catalog";
import { sectionsFor } from "../../views/viewRegistry";

describe("interfaceStore layout, section and profile preferences", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("hides and shows one view section, dropping a section the view does not have", () => {
    const [first, second] = sectionsFor("work");
    expect(first, "the work view must declare sections for this test").toBeDefined();
    interfaceStore.setSectionHidden("work", first.id, true);
    expect(get(interfaceStore).hiddenSections).toEqual([`work:${first.id}`]);
    if (second) {
      interfaceStore.setSectionHidden("work", second.id, true);
      expect(get(interfaceStore).hiddenSections).toEqual([`work:${first.id}`, `work:${second.id}`]);
    }
    // A section id the registry does not know is sanitized away, not stored.
    interfaceStore.setSectionHidden("work", "no-such-section", true);
    expect(get(interfaceStore).hiddenSections).not.toContain("work:no-such-section");
    interfaceStore.setSectionHidden("work", first.id, false);
    expect(get(interfaceStore).hiddenSections).not.toContain(`work:${first.id}`);
    interfaceStore.setSectionHidden("work", first.id, true);
    interfaceStore.showAllSections();
    expect(get(interfaceStore).hiddenSections).toEqual([]);
  });

  it("orders views with duplicates and unknown tabs dropped and every tab still present", () => {
    const unknownTab = "settings" as unknown as ViewTab;
    interfaceStore.setViewOrder(["insights", "code", "insights", unknownTab]);
    const order = get(interfaceStore).viewOrder;
    expect(order.slice(0, 2)).toEqual(["insights", "code"]);
    expect([...order].sort()).toEqual([...VIEW_TABS].sort());
  });

  it("hides and restores global surfaces, ignoring a surface that does not exist", () => {
    interfaceStore.setSurfaceHidden("fleet", true);
    interfaceStore.setSurfaceHidden("agents", true);
    interfaceStore.setSurfaceHidden("fleet", true);
    expect(get(interfaceStore).hiddenSurfaces).toEqual(["fleet", "agents"]);
    interfaceStore.setSurfaceHidden("nowhere" as unknown as GlobalSurfaceName, true);
    expect(get(interfaceStore).hiddenSurfaces).toEqual(["fleet", "agents"]);
    interfaceStore.setSurfaceHidden("fleet", false);
    expect(get(interfaceStore).hiddenSurfaces).toEqual(["agents"]);
  });

  it("holds the sidebar side and dock position to their two legal values", () => {
    interfaceStore.setSidebarSide("right");
    expect(get(interfaceStore).sidebarSide).toBe("right");
    interfaceStore.setSidebarSide("top" as unknown as SidebarSide);
    expect(get(interfaceStore).sidebarSide).toBe("left");
    interfaceStore.setTerminalDockPosition("right");
    expect(get(interfaceStore).terminalDockPosition).toBe("right");
    interfaceStore.setTerminalDockPosition("left" as unknown as TerminalDockPosition);
    expect(get(interfaceStore).terminalDockPosition).toBe("bottom");
  });

  it("offers splits lost in a restart, and reopens shells by itself only when chosen", () => {
    interfaceStore.setTerminalReopenSplits("agents" as unknown as TerminalReopenSplits);
    expect(get(interfaceStore).terminalReopenSplits).toBe("ask");
    interfaceStore.setTerminalReopenSplits("shells");
    expect(get(interfaceStore).terminalReopenSplits).toBe("shells");
    interfaceStore.setTerminalReopenSplits("ask");
    expect(DEFAULT_INTERFACE_PREFS.terminalReopenSplits).toBe("ask");
  });

  it("has no dock width until one is chosen, then holds it inside its bounds", () => {
    expect(get(interfaceStore).terminalDockWidth).toBeNull();
    interfaceStore.setTerminalDockWidth(540);
    expect(get(interfaceStore).terminalDockWidth).toBe(540);
    interfaceStore.setTerminalDockWidth(50);
    expect(get(interfaceStore).terminalDockWidth).toBe(300);
    interfaceStore.setTerminalDockWidth(Number.NaN);
    expect(get(interfaceStore).terminalDockWidth).toBeNull();
  });

  it("sets and toggles zen mode, and toggles one status-bar widget without touching the others", () => {
    interfaceStore.setZenMode(true);
    expect(get(interfaceStore).zenMode).toBe(true);
    interfaceStore.toggleZenMode();
    expect(get(interfaceStore).zenMode).toBe(false);
    interfaceStore.toggleZenMode();
    expect(get(interfaceStore).zenMode).toBe(true);
    const before = get(interfaceStore).statusBarWidgets;
    interfaceStore.setStatusBarWidget("palette", false);
    expect(get(interfaceStore).statusBarWidgets).toEqual({ ...before, palette: false });
  });

  it("retires legacy keymapOverrides from interfaceStore and migrates them into keymapStore on load", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({
        gitpulse_interface_prefs: JSON.stringify({
          zenMode: false,
          keymapOverrides: {
            "palette.open": "CmdOrCtrl+J",
            "dock.toggle": "CmdOrCtrl+Shift+`",
            "surface.fleet": "CmdOrCtrl+Alt+J",
          },
        }),
      });
      Object.defineProperty(globalThis, "window", {
        value: {
          localStorage: storage,
          addEventListener: () => {},
        },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const { keymapStore: freshKeymap } = await import("../keymapStore");
      const { interfaceStore: freshIface } = await import("../interfaceStore");
      expect("keymapOverrides" in get(freshIface)).toBe(false);
      expect(freshKeymap.chordForAction("palette.open")).toBe("CmdOrCtrl+J");
      expect(freshKeymap.chordForAction("terminal.dock")).toBe("CmdOrCtrl+Shift+`");
      expect(freshKeymap.chordForAction("fleet.open")).toBe("CmdOrCtrl+Alt+J");
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });

  it("saves profiles newest first with one copy per id, activates the saved one, and deactivates a deleted active profile", () => {
    const profile = (id: string, name: string): SavedInterfaceProfile => ({
      id,
      name,
      schema: "waylode-profile/1",
      createdAt: 1,
      payload: { zenMode: true },
    });
    interfaceStore.saveProfile(profile("a", "Review"));
    interfaceStore.saveProfile(profile("b", "Focus"));
    interfaceStore.saveProfile(profile("a", "Review v2"));
    let prefs = get(interfaceStore);
    expect(prefs.savedProfiles.map((p) => [p.id, p.name])).toEqual([
      ["a", "Review v2"],
      ["b", "Focus"],
    ]);
    expect(prefs.activeProfileId).toBe("a");

    interfaceStore.setActiveProfile("b");
    interfaceStore.deleteProfile("a");
    prefs = get(interfaceStore);
    expect(prefs.savedProfiles.map((p) => p.id)).toEqual(["b"]);
    expect(prefs.activeProfileId).toBe("b");
    interfaceStore.deleteProfile("b");
    prefs = get(interfaceStore);
    expect(prefs.savedProfiles).toEqual([]);
    expect(prefs.activeProfileId).toBeNull();

    for (let i = 0; i < 30; i += 1) interfaceStore.saveProfile(profile(`p${i}`, `Profile ${i}`));
    prefs = get(interfaceStore);
    expect(prefs.savedProfiles).toHaveLength(24);
    expect(prefs.savedProfiles[0].id).toBe("p29");
  });

  it("applies a settings patch, and publishes nothing for a patch that changes nothing", () => {
    const seen: boolean[] = [];
    const stop = interfaceStore.subscribe((prefs) => seen.push(prefs.zenMode));
    try {
      interfaceStore.applySettingsPatch({ zenMode: true });
      interfaceStore.applySettingsPatch({ zenMode: true });
      expect(seen).toEqual([false, true]);
    } finally {
      stop();
    }
  });

  it("resets only the named fields of a settings section and returns a restorable snapshot", () => {
    interfaceStore.setZenMode(true);
    interfaceStore.setSidebarSide("right");
    interfaceStore.setFontUi("Inter");
    interfaceStore.setStatusBarWidget("language", false);
    interfaceStore.saveProfile({ id: "p1", name: "P1", schema: "waylode-profile/1", createdAt: 1, payload: {} });

    const snapshot = interfaceStore.resetSection([
      "zenMode",
      "sidebarSide",
      "statusBarWidgets",
      "savedProfiles",
    ]);
    const prefs = get(interfaceStore);
    expect(prefs.zenMode).toBe(false);
    expect(prefs.sidebarSide).toBe("left");
    expect(prefs.statusBarWidgets.language).toBe(true);
    expect(prefs.fontUi).toBe("Inter");
    expect(prefs.savedProfiles.map((p) => p.id)).toEqual(["p1"]);
    expect(snapshot).toEqual({
      zenMode: true,
      sidebarSide: "right",
      statusBarWidgets: expect.objectContaining({ language: false }),
    });
    expect("savedProfiles" in snapshot).toBe(false);

    interfaceStore.applySettingsPatch(snapshot);
    expect(get(interfaceStore).zenMode).toBe(true);
    expect(get(interfaceStore).sidebarSide).toBe("right");
    expect(get(interfaceStore).statusBarWidgets.language).toBe(false);
  });

  it("restores user defaults while keeping saved profiles", () => {
    interfaceStore.saveProfile({ id: "keep", name: "Keep", schema: "waylode-profile/1", createdAt: 2, payload: {} });
    interfaceStore.setZenMode(true);
    interfaceStore.setFieldHue(200);
    interfaceStore.setWallpaperMotion(false);
    interfaceStore.restoreUserDefaults();
    const prefs = get(interfaceStore);
    expect(prefs.zenMode).toBe(false);
    expect(prefs.savedProfiles.map((p) => p.id)).toEqual(["keep"]);
    interfaceStore.reset();
    expect(get(interfaceStore).savedProfiles).toEqual([]);
  });

  it("holds the bars' contrast only when asked, and Reset appearance lets go while returning a restorable snapshot", () => {
    expect(get(interfaceStore).holdChromeContrast).toBe(false);
    interfaceStore.setHoldChromeContrast(true);
    interfaceStore.setMaterialIntensity("dark", 0.7);
    interfaceStore.setNativeGlass(true);
    interfaceStore.setHighRefresh(true);
    expect(get(interfaceStore).holdChromeContrast).toBe(true);

    const snapshot = interfaceStore.resetAppearance();
    expect(get(interfaceStore).holdChromeContrast).toBe(false);
    expect(get(interfaceStore).materialIntensity.dark).toBe(0);
    expect(get(interfaceStore).nativeGlass).toBe(false);
    expect(get(interfaceStore).highRefresh).toBe(false);
    expect("savedThemes" in snapshot).toBe(false);
    expect(snapshot.holdChromeContrast).toBe(true);
    expect(snapshot.materialIntensity?.dark).toBe(0.7);
    expect(snapshot.nativeGlass).toBe(true);
    expect(snapshot.highRefresh).toBe(true);

    interfaceStore.applySettingsPatch(snapshot);
    expect(get(interfaceStore).holdChromeContrast).toBe(true);
    expect(get(interfaceStore).materialIntensity.dark).toBe(0.7);
    expect(get(interfaceStore).nativeGlass).toBe(true);
    expect(get(interfaceStore).highRefresh).toBe(true);
  });

  it("sets the UI font, field hue and wallpaper motion", () => {
    interfaceStore.setFontUi("IBM Plex Sans");
    interfaceStore.setFieldHue(212);
    interfaceStore.setWallpaperMotion(false);
    const prefs = get(interfaceStore);
    expect(prefs.fontUi).toBe("IBM Plex Sans");
    expect(prefs.fieldHue).toBe(212);
    expect(prefs.wallpaperMotion).toBe(false);
    interfaceStore.setWallpaperMotion(true);
    expect(get(interfaceStore).wallpaperMotion).toBe(true);
  });
});

describe("interfaceStore across windows", () => {
  it("takes the preferences another window saved, and ignores other keys and cleared values", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    const listeners = new Map<string, (event: { key: string | null; newValue: string | null }) => void>();
    try {
      const storage = memoryStorage({});
      Object.defineProperty(globalThis, "window", {
        value: {
          localStorage: storage,
          addEventListener: (type: string, handler: (event: { key: string | null; newValue: string | null }) => void) => {
            listeners.set(type, handler);
          },
        },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const mod = await import("../interfaceStore");
      const store = mod.interfaceStore;
      const onStorage = listeners.get("storage");
      expect(onStorage, "the store listens for other windows' saves").toBeDefined();
      expect(get(store).zenMode).toBe(false);

      // Another window wrote zen mode on; this one picks it up.
      storage.setItem("gitpulse_interface_prefs", JSON.stringify({ zenMode: true, sidebarSide: "right" }));
      onStorage!({ key: "other_key", newValue: "{}" });
      expect(get(store).zenMode).toBe(false);
      onStorage!({ key: "gitpulse_interface_prefs", newValue: null });
      expect(get(store).zenMode).toBe(false);
      onStorage!({ key: "gitpulse_interface_prefs", newValue: storage.getItem("gitpulse_interface_prefs") });
      expect(get(store).zenMode).toBe(true);
      expect(get(store).sidebarSide).toBe("right");
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });
});
