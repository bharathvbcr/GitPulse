import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { HEALTH_SECTION_IDS, healthSection } from "./sections";
import {
  HEALTH_FOCUS_TARGETS,
  clearHealthFocus,
  healthFocusRequest,
  isHealthFocusTarget,
  requestHealthFocus,
  takeHealthFocus,
  type HealthFocusTarget,
} from "./healthFocus";
import { openHealthFocus } from "../ui/openHealthFocus";
import { repoStore } from "../stores/repoStore";
import * as featureStoreModule from "../features/featureStore";

describe("Health focus catalog & store", () => {
  beforeEach(() => {
    clearHealthFocus();
  });

  it("matches every section id in HEALTH_SECTIONS in canonical order", () => {
    expect([...HEALTH_FOCUS_TARGETS]).toEqual([...HEALTH_SECTION_IDS]);
    for (const id of HEALTH_FOCUS_TARGETS) {
      expect(isHealthFocusTarget(id)).toBe(true);
      expect(healthSection(id)).not.toBeNull();
    }
    expect(isHealthFocusTarget("nonexistent-section")).toBe(false);
  });

  it("hands one pending request to HealthPanel and clears on take", () => {
    expect(get(healthFocusRequest)).toBeNull();
    requestHealthFocus("host-load");
    expect(get(healthFocusRequest)).toBe("host-load");
    expect(takeHealthFocus()).toBe("host-load");
    expect(get(healthFocusRequest)).toBeNull();
    expect(takeHealthFocus()).toBeNull();
  });

  it("keeps only the most recent request when overwritten", () => {
    requestHealthFocus("dependabot");
    requestHealthFocus("terminal-incidents");
    expect(takeHealthFocus()).toBe("terminal-incidents");
    expect(get(healthFocusRequest)).toBeNull();
  });

  it("clears a pending request via clearHealthFocus", () => {
    requestHealthFocus("code-scanning");
    clearHealthFocus();
    expect(get(healthFocusRequest)).toBeNull();
    expect(takeHealthFocus()).toBeNull();
  });

  it("ignores targets not registered in HEALTH_SECTIONS", () => {
    requestHealthFocus("not-a-section" as HealthFocusTarget);
    expect(get(healthFocusRequest)).toBeNull();
  });
});

describe("openHealthFocus", () => {
  beforeEach(() => {
    clearHealthFocus();
  });

  afterEach(() => {
    clearHealthFocus();
    vi.restoreAllMocks();
  });

  it("records the target and navigates to insights → health when enabled", () => {
    vi.spyOn(featureStoreModule, "disabledFeatures").mockReturnValue([]);
    const setActiveTab = vi
      .spyOn(repoStore, "setActiveTab")
      .mockImplementation(() => {});

    openHealthFocus("host-load");

    expect(setActiveTab).toHaveBeenCalledWith("insights", "health");
    expect(get(healthFocusRequest)).toBe("host-load");
  });

  it("refuses navigation and leaves healthFocusRequest empty when Insights is disabled", () => {
    requestHealthFocus("dependabot");
    vi.spyOn(featureStoreModule, "disabledFeatures").mockReturnValue(["view:insights"]);
    const setActiveTab = vi
      .spyOn(repoStore, "setActiveTab")
      .mockImplementation(() => {});

    openHealthFocus("host-load");

    expect(setActiveTab).toHaveBeenCalledWith("insights", "health");
    expect(get(healthFocusRequest)).toBeNull();
  });

  it("refuses navigation and leaves healthFocusRequest empty when Health section is disabled", () => {
    requestHealthFocus("dependabot");
    vi.spyOn(featureStoreModule, "disabledFeatures").mockReturnValue([
      "section:insights:health",
    ]);
    const setActiveTab = vi
      .spyOn(repoStore, "setActiveTab")
      .mockImplementation(() => {});

    openHealthFocus("terminal-incidents");

    expect(setActiveTab).toHaveBeenCalledWith("insights", "health");
    expect(get(healthFocusRequest)).toBeNull();
  });
});
