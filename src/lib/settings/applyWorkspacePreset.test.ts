import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { featureStore } from "../features/featureStore";
import { interfaceStore, type SavedInterfaceProfile } from "../stores/interfaceStore";
import { panelModes } from "../ui/panelMode";
import { buildSavedProfile, WORKSPACE_PRESETS } from "./profiles";
import { applySavedProfile, applyWorkspacePreset } from "./applyWorkspacePreset";

describe("applyWorkspacePreset and applySavedProfile coordinator", () => {
  beforeEach(() => {
    interfaceStore.reset();
    vi.restoreAllMocks();
  });

  it("saves disabledFeatures through Rust first, then applies all layout geometry fields atomically", async () => {
    const order: string[] = [];
    const saveSpy = vi.spyOn(featureStore, "save").mockImplementation(async (disabled) => {
      order.push(`save:${disabled.join(",")}`);
      return true;
    });
    const realPatch = interfaceStore.applySettingsPatch;
    vi.spyOn(interfaceStore, "applySettingsPatch").mockImplementation((partial) => {
      order.push("patch");
      realPatch(partial);
    });

    const res = await applyWorkspacePreset("code-review");
    expect(res.ok).toBe(true);
    expect(res.name).toBe("Code Review");
    expect(saveSpy).toHaveBeenCalledOnce();
    expect(order).toEqual(["save:", "patch"]);

    const prefs = get(interfaceStore);
    expect(prefs.activeProfileId).toBe("code-review");
    expect(prefs.sidebarSide).toBe("left");
    expect(prefs.terminalDockPosition).toBe("right");
    expect(prefs.density).toBe("compact");
    expect(prefs.diffLayout).toBe("split");
    expect(prefs.panelModes).toEqual({ sidebar: "overlay", dock: "docked" });
    expect(get(panelModes)).toEqual({ sidebar: "overlay", dock: "docked" });
  });

  it("aborts without partial UI mutations when Rust rejects featureStore.save", async () => {
    vi.spyOn(featureStore, "save").mockResolvedValue(false);
    const before = get(interfaceStore);

    const res = await applyWorkspacePreset("compact-focus");
    expect(res.ok).toBe(false);
    expect(res.error).toContain("Compact Focus");

    const after = get(interfaceStore);
    expect(after.sidebarSide).toBe(before.sidebarSide);
    expect(after.terminalDockPosition).toBe(before.terminalDockPosition);
    expect(after.density).toBe(before.density);
    expect(after.diffLayout).toBe(before.diffLayout);
    expect(after.panelModes).toEqual(before.panelModes);
    expect(after.activeProfileId).toBe(before.activeProfileId);
  });

  it("applies every built-in preset cleanly", async () => {
    vi.spyOn(featureStore, "save").mockResolvedValue(true);
    for (const preset of WORKSPACE_PRESETS) {
      const res = await applyWorkspacePreset(preset);
      expect(res.ok, preset.id).toBe(true);
      const prefs = get(interfaceStore);
      expect(prefs.sidebarSide).toBe(preset.prefsPatch.sidebarSide);
      expect(prefs.terminalDockPosition).toBe(preset.prefsPatch.terminalDockPosition);
      expect(prefs.density).toBe(preset.prefsPatch.density);
      expect(prefs.diffLayout).toBe(preset.prefsPatch.diffLayout);
      expect(prefs.panelModes).toEqual(preset.prefsPatch.panelModes);
      expect(prefs.activeProfileId).toBe(preset.id);
    }
  });

  it("validates and applies saved profiles via validateProfileImport, aborting if Rust rejects", async () => {
    interfaceStore.setSidebarSide("right");
    interfaceStore.setTerminalDockPosition("right");
    interfaceStore.setDensity("compact");
    interfaceStore.setDiffLayout("split");
    interfaceStore.setPanelModes({ sidebar: "overlay", dock: "overlay" });
    const saved: SavedInterfaceProfile = buildSavedProfile(
      get(interfaceStore),
      "custom-1",
      "Deep Review",
      ["view:mavi"],
    );

    interfaceStore.reset();
    const saveSpy = vi.spyOn(featureStore, "save").mockResolvedValueOnce(false);
    const rejected = await applySavedProfile(saved);
    expect(rejected.ok).toBe(false);
    expect(get(interfaceStore).sidebarSide).toBe("left");
    expect(get(interfaceStore).activeProfileId).toBeNull();

    saveSpy.mockResolvedValueOnce(true);
    const applied = await applySavedProfile(saved);
    expect(applied.ok).toBe(true);
    expect(saveSpy).toHaveBeenLastCalledWith(["view:mavi"]);
    const prefs = get(interfaceStore);
    expect(prefs.activeProfileId).toBe("custom-1");
    expect(prefs.sidebarSide).toBe("right");
    expect(prefs.terminalDockPosition).toBe("right");
    expect(prefs.density).toBe("compact");
    expect(prefs.diffLayout).toBe("split");
    expect(prefs.panelModes).toEqual({ sidebar: "overlay", dock: "overlay" });
  });
});
