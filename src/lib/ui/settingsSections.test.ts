import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  resolveSettingsSectionId,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
} from "./settingsSections";

describe("isSettingsSectionId", () => {
  it("accepts every catalog id and refuses others", () => {
    expect(SETTINGS_SECTION_IDS).toEqual([
      "appearance",
      "workspace",
      "terminal",
      "code",
      "agents",
      "keybindings",
      "system",
    ]);
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });

  it("maps legacy 16-section deep-link ids to the flattened 7 sections", () => {
    expect(resolveSettingsSectionId("layout")).toBe("appearance");
    expect(resolveSettingsSectionId("views")).toBe("workspace");
    expect(resolveSettingsSectionId("features")).toBe("workspace");
    expect(resolveSettingsSectionId("mods")).toBe("workspace");
    expect(resolveSettingsSectionId("graph")).toBe("code");
    expect(resolveSettingsSectionId("diff")).toBe("code");
    expect(resolveSettingsSectionId("analysis")).toBe("code");
    expect(resolveSettingsSectionId("profiles")).toBe("keybindings");
    expect(resolveSettingsSectionId("permissions")).toBe("system");
    expect(resolveSettingsSectionId("hygiene")).toBe("system");
    expect(resolveSettingsSectionId("awake")).toBe("system");
    expect(resolveSettingsSectionId("updates")).toBe("system");
    expect(resolveSettingsSectionId("unknown")).toBe("appearance");
  });
});

describe("Agents section summary", () => {
  it("names the Manvi policy connection and local model servers it holds", () => {
    const agents = SETTINGS_SECTIONS.find((entry) => entry.id === "agents");
    expect(agents?.summary).toContain("Manvi policy");
    expect(agents?.summary).toContain("local models");
  });
});
