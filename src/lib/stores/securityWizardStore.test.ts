import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  SECURITY_WIZARD_STEPS,
  SECURITY_WIZARD_STORAGE_KEY,
  advanceSecurityWizardStep,
  closeSecurityWizard,
  completeSecurityWizard,
  openSecurityWizard,
  previousSecurityWizardStep,
  resetSecurityWizard,
  securityWizardStore,
  setSecurityWizardStep,
  skipOrgStep,
} from "./securityWizardStore";

describe("securityWizardStore", () => {
  beforeEach(() => {
    resetSecurityWizard();
  });

  it("defines five resumable steps in order and starts closed on trust", () => {
    expect(SECURITY_WIZARD_STEPS).toEqual(["trust", "posture", "egress", "manvi", "org"]);
    const state = get(securityWizardStore);
    expect(state.open).toBe(false);
    expect(state.step).toBe("trust");
    expect(state.completedSteps).toEqual([]);
  });

  it("advances, navigates back, persists progress across close/reopen, and supports one-click org skip", () => {
    openSecurityWizard();
    expect(get(securityWizardStore).open).toBe(true);
    expect(get(securityWizardStore).step).toBe("trust");

    advanceSecurityWizardStep();
    expect(get(securityWizardStore).step).toBe("posture");
    expect(get(securityWizardStore).completedSteps).toContain("trust");

    advanceSecurityWizardStep();
    expect(get(securityWizardStore).step).toBe("egress");

    // Closing preserves the current step so the wizard is resumable.
    closeSecurityWizard();
    expect(get(securityWizardStore).open).toBe(false);
    expect(get(securityWizardStore).step).toBe("egress");

    openSecurityWizard();
    expect(get(securityWizardStore).step).toBe("egress");

    previousSecurityWizardStep();
    expect(get(securityWizardStore).step).toBe("posture");

    setSecurityWizardStep("org");
    skipOrgStep();
    const afterSkip = get(securityWizardStore);
    expect(afterSkip.open).toBe(false);
    expect(afterSkip.skippedOrg).toBe(true);
    expect(afterSkip.completedSteps).toContain("org");
    expect(afterSkip.completedAt).toBeTruthy();

    if (typeof window !== "undefined" && typeof window.localStorage !== "undefined") {
      const persisted = JSON.parse(
        window.localStorage.getItem(SECURITY_WIZARD_STORAGE_KEY) ?? "{}",
      );
      expect(persisted.skippedOrg).toBe(true);
      expect(persisted.step).toBe("org");
    }
  });

  it("completes cleanly without requiring sign-in", () => {
    openSecurityWizard("org");
    completeSecurityWizard();
    const state = get(securityWizardStore);
    expect(state.open).toBe(false);
    expect(state.completedSteps).toContain("org");
    expect(state.completedAt).toBeTruthy();
  });
});
