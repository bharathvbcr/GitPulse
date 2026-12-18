import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const dir = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(dir, "DoctorSummaryCard.svelte"), "utf8");

describe("DoctorSummaryCard read-only health summary", () => {
  it("uses read-only status refreshers and never invokes unverified doctor remediation", () => {
    expect(source).toContain("refreshToolsStatus()");
    expect(source).toContain("refreshSuiteStatus(null)");
    expect(source).toContain("refreshToolConfig()");
    expect(source).toContain('data-testid="doctor-rescan"');
    expect(source).not.toContain("cmd_doctor_fix");
    expect(source).not.toContain("confirmed:");
  });

  it("provides copyable waylode doctor --fix guidance via shared copyText helper", () => {
    expect(source).toContain('export const DOCTOR_FIX_COMMAND = "waylode doctor --fix";');
    expect(source).toContain('import { copyText } from "../../desktop/clipboard";');
    expect(source).toContain("await copyText(DOCTOR_FIX_COMMAND)");
    expect(source).toContain('data-testid="doctor-copy-fix"');
  });

  it("links missing binaries directly to SetupWizard and surfaces stale config and suite warnings", () => {
    expect(source).toContain('openSetupWizard(tool, "install")');
    expect(source).toContain('setWizardPreset("analysis")');
    expect(source).toContain('data-testid="doctor-stale-warnings"');
    expect(source).toContain('data-testid="doctor-suite-warnings"');
    expect(source).toContain("missingNeeded($suite.suite.components)");
  });
});
