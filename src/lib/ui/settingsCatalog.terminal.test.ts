import { describe, expect, it } from "vitest";
import { DEFAULT_INTERFACE_PREFS, type InterfacePrefs } from "../stores/interfaceStore";
import { SECTION_RESET_FIELDS, isSectionModified } from "./settingsCatalog";

function cloneDefaults(): InterfacePrefs {
  return structuredClone(DEFAULT_INTERFACE_PREFS) as InterfacePrefs;
}

describe("isSectionModified terminal coverage", () => {
  it("returns false for unmodified defaults across all sections", () => {
    const prefs = cloneDefaults();
    expect(isSectionModified("terminal", prefs)).toBe(false);
    expect(isSectionModified("appearance", prefs)).toBe(false);
    expect(isSectionModified("layout", prefs)).toBe(false);
    expect(isSectionModified("views", prefs)).toBe(false);
  });

  it("detects modifications to every one of the 11 terminal settings individually", () => {
    const terminalKeys = SECTION_RESET_FIELDS.terminal ?? [];
    expect(terminalKeys).toHaveLength(11);

    const mutations: Record<string, unknown> = {
      terminalDockPosition: "right",
      terminalFontSize: DEFAULT_INTERFACE_PREFS.terminalFontSize + 2,
      terminalScrollback: DEFAULT_INTERFACE_PREFS.terminalScrollback + 500,
      terminalAgentScrollback: DEFAULT_INTERFACE_PREFS.terminalAgentScrollback + 500,
      terminalLauncher: "claude",
      terminalOptionAsMeta: !DEFAULT_INTERFACE_PREFS.terminalOptionAsMeta,
      terminalCopyOnSelect: !DEFAULT_INTERFACE_PREFS.terminalCopyOnSelect,
      terminalAgentComposer: !DEFAULT_INTERFACE_PREFS.terminalAgentComposer,
      terminalSmoothWheel: !DEFAULT_INTERFACE_PREFS.terminalSmoothWheel,
      terminalGpu: !DEFAULT_INTERFACE_PREFS.terminalGpu,
      terminalScreenReader: !DEFAULT_INTERFACE_PREFS.terminalScreenReader,
    };

    for (const key of terminalKeys) {
      expect(mutations).toHaveProperty(key);
      const mutated = cloneDefaults();
      (mutated as unknown as Record<string, unknown>)[key] = mutations[key];
      expect(
        isSectionModified("terminal", mutated),
        `expected isSectionModified("terminal", prefs) to be true when ${key} is mutated`,
      ).toBe(true);
    }
  });
});
