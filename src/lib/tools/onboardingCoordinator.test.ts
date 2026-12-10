import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { createOnboardingCoordinator } from "./onboardingCoordinator";

describe("onboardingCoordinator", () => {
  it("starts with no active onboarding slot", () => {
    const coordinator = createOnboardingCoordinator();
    expect(get(coordinator)).toEqual({ active: null, ownerId: null });
  });

  it("allows a coach mark to claim the slot when idle and rejects competing coach marks", () => {
    const coordinator = createOnboardingCoordinator();
    expect(coordinator.claim("coach-mark", "coach-palette")).toBe(true);
    expect(get(coordinator)).toEqual({ active: "coach-mark", ownerId: "coach-palette" });

    // Re-claiming by the same owner is idempotent.
    expect(coordinator.claim("coach-mark", "coach-palette")).toBe(true);

    // A second coach mark cannot steal the slot.
    expect(coordinator.claim("coach-mark", "coach-other")).toBe(false);
    expect(get(coordinator)).toEqual({ active: "coach-mark", ownerId: "coach-palette" });

    // Releasing with a mismatched ownerId leaves the current owner intact.
    coordinator.release("coach-mark", "coach-other");
    expect(get(coordinator)).toEqual({ active: "coach-mark", ownerId: "coach-palette" });

    coordinator.release("coach-mark", "coach-palette");
    expect(get(coordinator)).toEqual({ active: null, ownerId: null });
  });

  it("preempts an active coach mark when the guided walkthrough opens and blocks coach marks until it closes", () => {
    const coordinator = createOnboardingCoordinator();
    expect(coordinator.claim("coach-mark", "coach-palette")).toBe(true);

    expect(coordinator.claim("tour")).toBe(true);
    expect(get(coordinator)).toEqual({ active: "tour", ownerId: null });

    // While the walkthrough is open, coach marks cannot acquire the slot.
    expect(coordinator.claim("coach-mark", "coach-palette")).toBe(false);
    expect(get(coordinator)).toEqual({ active: "tour", ownerId: null });

    coordinator.release("tour");
    expect(get(coordinator)).toEqual({ active: null, ownerId: null });

    // Once the walkthrough closes, a coach mark can claim the slot again.
    expect(coordinator.claim("coach-mark", "coach-palette")).toBe(true);
    expect(get(coordinator)).toEqual({ active: "coach-mark", ownerId: "coach-palette" });
  });

  it("preempts an active coach mark when the setup wizard opens", () => {
    const coordinator = createOnboardingCoordinator();
    expect(coordinator.claim("coach-mark", "coach-palette")).toBe(true);

    expect(coordinator.claim("setup-wizard")).toBe(true);
    expect(get(coordinator)).toEqual({ active: "setup-wizard", ownerId: null });
    expect(coordinator.claim("coach-mark", "coach-palette")).toBe(false);

    coordinator.release("setup-wizard");
    expect(get(coordinator)).toEqual({ active: null, ownerId: null });
  });

  it("gives the setup wizard the active slot when opened mid-tour and restores the tour when the wizard closes", () => {
    const coordinator = createOnboardingCoordinator();
    expect(coordinator.claim("tour")).toBe(true);
    expect(coordinator.claim("setup-wizard")).toBe(true);
    expect(get(coordinator)).toEqual({ active: "setup-wizard", ownerId: null });

    // Coach marks remain suppressed throughout.
    expect(coordinator.claim("coach-mark", "coach-palette")).toBe(false);

    coordinator.release("setup-wizard");
    expect(get(coordinator)).toEqual({ active: "tour", ownerId: null });
    expect(coordinator.claim("coach-mark", "coach-palette")).toBe(false);

    coordinator.release("tour");
    expect(get(coordinator)).toEqual({ active: null, ownerId: null });
  });

  it("ignores releasing an inactive slot and supports reset()", () => {
    const coordinator = createOnboardingCoordinator();
    coordinator.release("tour");
    expect(get(coordinator)).toEqual({ active: null, ownerId: null });

    coordinator.claim("tour");
    coordinator.claim("setup-wizard");
    coordinator.reset();
    expect(get(coordinator)).toEqual({ active: null, ownerId: null });
  });
});
