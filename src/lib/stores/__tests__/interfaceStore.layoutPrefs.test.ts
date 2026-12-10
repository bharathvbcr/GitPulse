import { describe, it, expect, beforeEach, vi } from "vitest";
import { get } from "svelte/store";
import {
  interfaceStore,
  type SavedInterfaceProfile,
  type SidebarSide,
  type TerminalDockPosition,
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

  it("clamps and persists terminalDockWidth", () => {
    expect(get(interfaceStore).terminalDockWidth).toBeGreaterThanOrEqual(300);
    interfaceStore.setTerminalDockWidth(420);
    expect(get(interfaceStore).terminalDockWidth).toBe(420);
    interfaceStore.setTerminalDockWidth(120);
    expect(get(interfaceStore).terminalDockWidth).toBe(300);
    interfaceStore.setTerminalDockWidth(Number.NaN);
    expect(get(interfaceStore).terminalDockWidth).toBe(440);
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

  it("records a key override, clears it with null or an empty chord, and resets every override", () => {
    interfaceStore.setKeymapOverride("palette.open", "Mod+K");
    interfaceStore.setKeymapOverride("agent.next", "Mod+]");
    expect(get(interfaceStore).keymapOverrides).toEqual({ "palette.open": "Mod+K", "agent.next": "Mod+]" });
    interfaceStore.setKeymapOverride("palette.open", null);
    expect(get(interfaceStore).keymapOverrides).toEqual({ "agent.next": "Mod+]" });
    interfaceStore.setKeymapOverride("agent.next", "");
    expect(get(interfaceStore).keymapOverrides).toEqual({});
    interfaceStore.setKeymapOverride("agent.next", "Mod+]");
    interfaceStore.resetKeymapOverrides();
    expect(get(interfaceStore).keymapOverrides).toEqual({});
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

  it("resets only the named fields of a settings section", () => {
    interfaceStore.setZenMode(true);
    interfaceStore.setSidebarSide("right");
    interfaceStore.setFontUi("Inter");
    interfaceStore.resetSection(["zenMode", "sidebarSide"]);
    const prefs = get(interfaceStore);
    expect(prefs.zenMode).toBe(false);
    expect(prefs.sidebarSide).toBe("left");
    expect(prefs.fontUi).toBe("Inter");
  });

  it("restores user defaults while keeping saved profiles", () => {
    interfaceStore.saveProfile({ id: "keep", name: "Keep", schema: "waylode-profile/1", createdAt: 2, payload: {} });
    interfaceStore.setZenMode(true);
    interfaceStore.setPanelModes({ sidebar: "overlay", dock: "overlay" });
    interfaceStore.setFieldHue(200);
    interfaceStore.setWallpaperMotion(false);
    interfaceStore.restoreUserDefaults();
    const prefs = get(interfaceStore);
    expect(prefs.zenMode).toBe(false);
    expect(prefs.panelModes).toEqual({ sidebar: "docked", dock: "docked" });
    expect(prefs.savedProfiles.map((p) => p.id)).toEqual(["keep"]);
    interfaceStore.reset();
    expect(get(interfaceStore).savedProfiles).toEqual([]);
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

  it("hydrates legacy gitpulse_panel_modes when interface prefs are missing or omit panelModes", async () => {
    const restore = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      const storage = memoryStorage({
        gitpulse_panel_modes: JSON.stringify({ sidebar: "overlay", dock: "docked" }),
      });
      Object.defineProperty(globalThis, "window", {
        value: { localStorage: storage, addEventListener: () => {} },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const first = await import("../interfaceStore");
      expect(get(first.interfaceStore).panelModes).toEqual({ sidebar: "overlay", dock: "docked" });

      // Existing interface prefs without panelModes still fall back to legacy key.
      storage.setItem("gitpulse_interface_prefs", JSON.stringify({ sidebarSide: "right" }));
      vi.resetModules();
      const second = await import("../interfaceStore");
      expect(get(second.interfaceStore).sidebarSide).toBe("right");
      expect(get(second.interfaceStore).panelModes).toEqual({ sidebar: "overlay", dock: "docked" });
    } finally {
      if (restore) Object.defineProperty(globalThis, "window", restore);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });
});
