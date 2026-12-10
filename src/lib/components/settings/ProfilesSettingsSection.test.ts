import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import ProfilesSettingsSection from "./ProfilesSettingsSection.svelte";
import WorkspacePresetPicker from "../onboarding/WorkspacePresetPicker.svelte";
import { interfaceStore } from "../../stores/interfaceStore";
import { buildSavedProfile, WORKSPACE_PRESETS } from "../../settings/profiles";

describe("ProfilesSettingsSection and WorkspacePresetPicker", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("renders all 5 built-in presets with layout ergonomics badges in Settings", () => {
    const { body } = render(ProfilesSettingsSection, { props: { part: "presets" } });
    for (const preset of WORKSPACE_PRESETS) {
      expect(body, preset.id).toContain(`data-testid="preset-card-${preset.id}"`);
      expect(body, preset.id).toContain(preset.name);
    }
    expect(body).toContain("Sidebar left");
    expect(body).toContain("Sidebar right");
    expect(body).toContain("Dock right");
    expect(body).toContain("Split diff");
    expect(body).toContain("Overlay panels");
  });

  it("renders the Saved Profiles shelf with save button, count, badges, and Apply/Export/Delete actions", () => {
    interfaceStore.setSidebarSide("right");
    interfaceStore.setTerminalDockPosition("right");
    interfaceStore.setDensity("compact");
    interfaceStore.setPanelModes({ sidebar: "overlay", dock: "docked" });
    interfaceStore.saveProfile(
      buildSavedProfile(get(interfaceStore), "custom-review", "Review Desk", []),
    );

    const { body } = render(ProfilesSettingsSection, { props: { part: "portable" } });
    expect(body).toContain('data-testid="saved-profiles-shelf"');
    expect(body).toContain("1/24");
    expect(body).toContain('data-testid="save-current-profile-btn"');
    expect(body).toContain("Save Current Profile");
    expect(body).toContain('data-testid="saved-profile-custom-review"');
    expect(body).toContain("Review Desk");
    expect(body).toContain('data-testid="saved-profile-apply-custom-review"');
    expect(body).toContain('data-testid="saved-profile-export-custom-review"');
    expect(body).toContain('data-testid="saved-profile-delete-custom-review"');
    expect(body).toContain("Sidebar right");
    expect(body).toContain("Dock right");
    expect(body).toContain("Compact");
  });

  it("renders onboarding WorkspacePresetPicker with layout ergonomics summaries", () => {
    const { body } = render(WorkspacePresetPicker);
    for (const preset of WORKSPACE_PRESETS) {
      expect(body, preset.id).toContain(`data-testid="onboarding-preset-${preset.id}"`);
      expect(body, preset.id).toContain(preset.name);
    }
    expect(body).toContain("Split diff");
    expect(body).toContain("Overlay panels");
  });
});
