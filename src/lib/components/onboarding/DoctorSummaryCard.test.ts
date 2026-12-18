import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const cardSource = readFileSync(new URL("./DoctorSummaryCard.svelte", import.meta.url), "utf8");
const clientSource = readFileSync(new URL("../../tools/doctorSummary.ts", import.meta.url), "utf8");
const appSource = readFileSync(new URL("../../../App.svelte", import.meta.url), "utf8");

describe("DoctorSummaryCard and Welcome Launchpad", () => {
  it("uses the two-phase backend-bound doctor IPC without a webview confirmed boolean", () => {
    expect(clientSource).toContain('invoke<WaylodeDoctorSummary>("cmd_waylode_doctor_summary")');
    expect(clientSource).toContain('invoke<DoctorFixPlan>("cmd_waylode_doctor_fix_plan")');
    expect(clientSource).toContain('invoke<DoctorFixApplyResult>("cmd_waylode_doctor_apply_plan", { plan })');
    expect(clientSource).not.toMatch(/\bconfirmed\s*:/);
    expect(cardSource).toContain("fetchWaylodeDoctorFixPlan");
    expect(cardSource).toContain("applyWaylodeDoctorFixPlan");
    expect(cardSource).toContain('data-testid="doctor-review-fixes"');
    expect(cardSource).toContain('data-testid="doctor-fix-preview"');
    expect(cardSource).toContain('data-testid="doctor-apply-fixes"');
  });

  it("routes missing companion binaries to SetupWizard instead of doctor remediation", () => {
    expect(cardSource).toContain('data-testid="doctor-install-companions"');
    expect(cardSource).toContain('openSetupWizard("devmap", "explain")');
  });

  it("renders a responsive two-column Welcome Launchpad with Setup & Diagnostics rail", () => {
    expect(appSource).toContain('data-testid="welcome-launchpad"');
    expect(appSource).toContain('data-testid="welcome-setup-rail"');
    expect(appSource).toContain("grid-cols-1 lg:grid-cols-12");
    expect(appSource).toContain("loadDoctorSummaryCard");
    expect(appSource).toContain('data-testid="welcome-install-stack"');
    expect(appSource).toContain('data-testid="welcome-connect-agent"');
    expect(appSource).toContain('data-testid="welcome-quick-tour"');
    expect(appSource).toContain('waylode:open-quick-tour');
    expect(appSource).toContain('data-testid="welcome-dismiss-setup"');
  });
});
