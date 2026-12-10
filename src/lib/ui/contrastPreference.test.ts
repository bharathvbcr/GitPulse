import { describe, expect, it } from "vitest";
import {
  CONTRAST_ATTRIBUTE,
  contrastAttributeValue,
  isContrastPreference,
  resolveContrastMode,
} from "./contrastPreference";
import { APPEARANCE_DEFAULTS, planAppearance, sanitizeAppearance } from "./appearance/apply";

describe("contrastPreference", () => {
  it("validates allowed values and rejects unknown input", () => {
    expect(isContrastPreference("auto")).toBe(true);
    expect(isContrastPreference("standard")).toBe(true);
    expect(isContrastPreference("more")).toBe(true);
    expect(isContrastPreference("high")).toBe(false);
    expect(isContrastPreference(null)).toBe(false);
    expect(isContrastPreference(undefined)).toBe(false);
  });

  it("resolves auto against OS prefers-contrast: more and respects explicit overrides", () => {
    expect(resolveContrastMode("auto", false)).toBe("standard");
    expect(resolveContrastMode("auto", true)).toBe("more");
    expect(resolveContrastMode("standard", true)).toBe("standard");
    expect(resolveContrastMode("standard", false)).toBe("standard");
    expect(resolveContrastMode("more", false)).toBe("more");
    expect(resolveContrastMode("more", true)).toBe("more");
  });

  it("maps resolved mode to the data-contrast attribute value", () => {
    expect(contrastAttributeValue("auto", false)).toBeNull();
    expect(contrastAttributeValue("auto", true)).toBe("more");
    expect(contrastAttributeValue("standard", false)).toBe("standard");
    expect(contrastAttributeValue("standard", true)).toBe("standard");
    expect(contrastAttributeValue("more", false)).toBe("more");
    expect(contrastAttributeValue("more", true)).toBe("more");
  });

  it("integrates with sanitizeAppearance and planAppearance", () => {
    expect(sanitizeAppearance({}).contrastPreference).toBe("auto");
    expect(sanitizeAppearance({ contrastPreference: "more" }).contrastPreference).toBe("more");
    expect(sanitizeAppearance({ contrastPreference: "invalid" }).contrastPreference).toBe("auto");

    const autoOsMore = planAppearance(
      { ...APPEARANCE_DEFAULTS, contrastPreference: "auto" },
      { theme: "dark", nativeMaterial: false, systemContrastMore: true },
    );
    expect(autoOsMore.attributes[CONTRAST_ATTRIBUTE]).toBe("more");

    const explicitStandardOsMore = planAppearance(
      { ...APPEARANCE_DEFAULTS, contrastPreference: "standard" },
      { theme: "light", nativeMaterial: false, systemContrastMore: true },
    );
    expect(explicitStandardOsMore.attributes[CONTRAST_ATTRIBUTE]).toBe("standard");

    const explicitMoreOsStandard = planAppearance(
      { ...APPEARANCE_DEFAULTS, contrastPreference: "more" },
      { theme: "light", nativeMaterial: false, systemContrastMore: false },
    );
    expect(explicitMoreOsStandard.attributes[CONTRAST_ATTRIBUTE]).toBe("more");
  });
});
