import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { get } from "svelte/store";
import ProfilesSettingsSection from "./ProfilesSettingsSection.svelte";
import { interfaceStore } from "../../stores/interfaceStore";
import { buildSavedProfile } from "../../settings/profiles";

describe("ProfilesSettingsSection saved profiles", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("renders an empty state when no saved profiles exist", () => {
    const { body } = render(ProfilesSettingsSection, { props: { part: "saved" } });
    expect(body).toContain("Saved Profiles");
    expect(body).toContain("No saved profiles yet");
  });

  it("renders each saved profile with its active indicator, Apply button, and Delete button", () => {
    const first = buildSavedProfile(get(interfaceStore), "saved-1", "Laptop Battery Saver", [
      "view:insights",
      "bg:devmap-live-refresh",
      "bg:docs-live-refresh",
    ]);
    const second = buildSavedProfile(get(interfaceStore), "saved-2", "Team Code Review", [
      "view:mavi",
      "surface:agents",
    ]);
    interfaceStore.saveProfile(first);
    interfaceStore.saveProfile(second);

    const { body } = render(ProfilesSettingsSection, { props: { part: "saved" } });
    expect(body).toContain("Laptop Battery Saver");
    expect(body).toContain("Team Code Review");
    expect(body).toContain("1 view off, 2 background workers paused");
    expect(body).toContain("1 view off, 1 surface off");
    expect(body).toContain("Active");
    expect(body).toContain("Apply");
    expect(body).toContain('aria-label="Delete Laptop Battery Saver"');
    expect(body).toContain('aria-label="Delete Team Code Review"');
  });
});
