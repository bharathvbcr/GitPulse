import { render } from "svelte/server";
import { beforeEach, describe, expect, it } from "vitest";
import ProfilesSettingsSection from "./ProfilesSettingsSection.svelte";
import { interfaceStore } from "../../stores/interfaceStore";
import { buildSavedProfile } from "../../settings/profiles";
import { get } from "svelte/store";

describe("ProfilesSettingsSection (saved profiles card)", () => {
  beforeEach(() => {
    interfaceStore.restoreUserDefaults();
    for (const profile of [...get(interfaceStore).savedProfiles]) {
      interfaceStore.deleteProfile(profile.id);
    }
  });

  it("renders an empty state when no profiles are saved", () => {
    const { body } = render(ProfilesSettingsSection, { props: { part: "saved" } });
    expect(body).toContain("Saved Profiles");
    expect(body).toContain("No saved profiles yet.");
  });

  it("lists saved profiles, highlights activeProfileId, and exposes Apply and Delete actions", () => {
    const prefs = get(interfaceStore);
    const savedA = buildSavedProfile(prefs, "prof-a", "Focus Git", ["view:insights"]);
    const savedB = buildSavedProfile(prefs, "prof-b", "Full Suite", []);
    interfaceStore.saveProfile(savedA);
    interfaceStore.saveProfile(savedB);
    interfaceStore.applySettingsPatch({ activeProfileId: "prof-a" });

    const { body } = render(ProfilesSettingsSection, { props: { part: "saved" } });
    expect(body).toContain('data-saved-profile="prof-a"');
    expect(body).toContain('data-saved-profile="prof-b"');
    expect(body).toContain("Focus Git");
    expect(body).toContain("Full Suite");
    expect(body).toContain("Active");
    expect(body).toContain('aria-label="Delete profile Focus Git"');
    expect(body).toContain('aria-label="Delete profile Full Suite"');
  });
});
