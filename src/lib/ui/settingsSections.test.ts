import { describe, expect, it } from "vitest";
import {
  isSettingsSectionId,
  SETTINGS_SECTION_IDS,
  SETTINGS_SECTIONS,
  settingsSectionBadge,
  settingsSectionSummary,
} from "./settingsSections";

describe("isSettingsSectionId", () => {
  it("accepts every catalog id and refuses others", () => {
    for (const id of SETTINGS_SECTION_IDS) {
      expect(isSettingsSectionId(id)).toBe(true);
    }
    expect(isSettingsSectionId("nope")).toBe(false);
    expect(isSettingsSectionId(1)).toBe(false);
    expect(isSettingsSectionId(null)).toBe(false);
  });
});

describe("Agents section summary", () => {
  it("names the Manvi policy connection and local model servers it now holds", () => {
    const agents = SETTINGS_SECTIONS.find((entry) => entry.id === "agents");
    expect(agents?.summary).toBe(
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
    );
  });
});

describe("host-aware section summaries and rail badges", () => {
  it("preserves macOS summaries and omits the Keep Awake rail badge on macOS", () => {
    const mac = { os: "macos" as const, keep_awake: true, macos_bundle_trust: true };
    expect(settingsSectionSummary("permissions", mac)).toContain("macOS privacy access");
    expect(settingsSectionSummary("awake", mac)).toContain("Keep your Mac awake");
    expect(settingsSectionBadge("awake", mac)).toBeNull();
  });

  it.each(["windows", "linux"] as const)(
    "computes OS-aware summaries and marks Keep Awake as macOS only on %s",
    (os) => {
      const host = { os, keep_awake: false, macos_bundle_trust: false };
      const permissions = settingsSectionSummary("permissions", host);
      expect(permissions).not.toContain("macOS");
      expect(permissions).toContain("notification availability");
      expect(settingsSectionSummary("awake", host)).toContain("only available on macOS");
      expect(settingsSectionBadge("awake", host)).toBe("macOS only");
      expect(settingsSectionBadge("permissions", host)).toBeNull();
    },
  );
});
