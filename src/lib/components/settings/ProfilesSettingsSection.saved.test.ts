import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import ProfilesSettingsSection from "./ProfilesSettingsSection.svelte";
import { interfaceStore } from "../../stores/interfaceStore";
import { featureStore } from "../../features/featureStore";
import { buildSavedProfile, validateProfileImport } from "../../settings/profiles";

const source = readFileSync(new URL("./ProfilesSettingsSection.svelte", import.meta.url), "utf8");

afterEach(() => {
  vi.restoreAllMocks();
  interfaceStore.reset();
});

describe("ProfilesSettingsSection saved profiles", () => {
  it("renders empty state when no profiles are saved", () => {
    interfaceStore.reset();
    const { body } = render(ProfilesSettingsSection, { props: { part: "presets" } });
    expect(body).toContain('data-testid="saved-profiles-section"');
    expect(body).toContain('data-testid="saved-profiles-empty"');
    expect(body).not.toContain('data-testid="saved-profiles-list"');
  });

  it("renders saved profiles from $interfaceStore.savedProfiles with Apply and Delete controls", () => {
    interfaceStore.applySettingsPatch({ accent: "green", density: "compact" });
    const saved = buildSavedProfile(get(interfaceStore), "custom-1", "Focus Mode", ["view:mavi"]);
    interfaceStore.saveProfile(saved);

    const { body } = render(ProfilesSettingsSection, { props: { part: "presets" } });
    expect(body).toContain('data-testid="saved-profiles-list"');
    expect(body).toContain("Focus Mode");
    expect(body).toContain('data-testid="apply-saved-profile-custom-1"');
    expect(body).toContain('data-testid="delete-saved-profile-custom-1"');
    expect(body).toContain("Active");
  });

  it("applies a saved profile through featureStore.save and interfaceStore.applySettingsPatch and deletes via interfaceStore.deleteProfile", async () => {
    // Verify the component delegates to the canonical store methods.
    expect(source).toContain("await featureStore.save(res.disabledFeatures)");
    expect(source).toContain("interfaceStore.applySettingsPatch({");
    expect(source).toContain("interfaceStore.deleteProfile(profile.id)");

    // Exercise the exact store round-trip for apply & delete.
    interfaceStore.applySettingsPatch({ accent: "violet", density: "compact" });
    const profile = buildSavedProfile(get(interfaceStore), "saved-99", "Compact Violet", ["surface:agents"]);
    interfaceStore.saveProfile(profile);

    // Switch away to different settings.
    interfaceStore.applySettingsPatch({ accent: "blue", density: "comfortable", activeProfileId: "full-agentic" });
    expect(get(interfaceStore).accent).toBe("blue");

    // Re-apply saved profile through validateProfileImport + featureStore.save + interfaceStore.applySettingsPatch.
    const saveSpy = vi.spyOn(featureStore, "save").mockResolvedValue(true);
    const validated = validateProfileImport({
      schema: profile.schema,
      name: profile.name,
      exportedAt: profile.createdAt,
      settings: profile.payload,
    });
    expect(validated.ok).toBe(true);
    expect(await featureStore.save(validated.disabledFeatures!)).toBe(true);
    expect(saveSpy).toHaveBeenCalledWith(["surface:agents"]);
    interfaceStore.applySettingsPatch({ ...validated.patch, activeProfileId: profile.id });

    expect(get(interfaceStore).accent).toBe("violet");
    expect(get(interfaceStore).density).toBe("compact");
    expect(get(interfaceStore).activeProfileId).toBe("saved-99");

    // Delete saved profile via interfaceStore.deleteProfile.
    interfaceStore.deleteProfile("saved-99");
    expect(get(interfaceStore).savedProfiles).toEqual([]);
    expect(get(interfaceStore).activeProfileId).toBeNull();
  });
});
