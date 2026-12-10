import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SecuritySetupWizard from "./SecuritySetupWizard.svelte";
import {
  openSecurityWizard,
  resetSecurityWizard,
  setSecurityWizardStep,
} from "../../stores/securityWizardStore";
import { resetIsolationStore } from "../../stores/isolationStore";

describe("SecuritySetupWizard", () => {
  beforeEach(() => {
    resetSecurityWizard();
    resetIsolationStore();
  });

  it("renders nothing when closed and renders all five steps when open", () => {
    const closed = render(SecuritySetupWizard);
    expect(closed.body).not.toContain('data-testid="security-setup-wizard"');

    openSecurityWizard("trust");
    const open = render(SecuritySetupWizard);
    expect(open.body).toContain('data-testid="security-setup-wizard"');
    expect(open.body).toContain('data-testid="security-wizard-step-trust"');
    expect(open.body).toContain('data-testid="security-wizard-step-posture"');
    expect(open.body).toContain('data-testid="security-wizard-step-egress"');
    expect(open.body).toContain('data-testid="security-wizard-step-manvi"');
    expect(open.body).toContain('data-testid="security-wizard-step-org"');
    expect(open.body).toContain('data-testid="security-wizard-panel-trust"');
  });

  it("renders posture, egress, manvi, and optional zero-sign-in org steps", () => {
    openSecurityWizard("posture");
    const posture = render(SecuritySetupWizard);
    expect(posture.body).toContain('data-testid="security-wizard-panel-posture"');
    expect(posture.body).toContain("Contained (Recommended)");
    expect(posture.body).toContain("OS-native dialog");

    setSecurityWizardStep("egress");
    const egress = render(SecuritySetupWizard);
    expect(egress.body).toContain('data-testid="security-wizard-panel-egress"');
    expect(egress.body).toContain("api.anthropic.com");

    setSecurityWizardStep("manvi");
    const manvi = render(SecuritySetupWizard);
    expect(manvi.body).toContain('data-testid="security-wizard-panel-manvi"');
    expect(manvi.body).toContain("Mavi");

    setSecurityWizardStep("org");
    const org = render(SecuritySetupWizard);
    expect(org.body).toContain('data-testid="security-wizard-panel-org"');
    expect(org.body).toContain('data-testid="security-wizard-skip-org"');
    expect(org.body).toContain("Skip (stay local-first)");
    expect(org.body).toContain("Zero sign-in");
  });
});
