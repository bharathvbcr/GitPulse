import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const dir = dirname(fileURLToPath(import.meta.url));
const stripSource = readFileSync(join(dir, "EnvironmentReadinessStrip.svelte"), "utf8");
const appSource = readFileSync(join(dir, "../../../App.svelte"), "utf8");

describe("EnvironmentReadinessStrip Welcome integration", () => {
  it("runs only read-only tool status checks on mount with no filesystem scan", () => {
    expect(stripSource).toContain("onMount(() => {");
    expect(stripSource).toContain("void ensureToolsStatus();");
    expect(stripSource).not.toContain("cmd_pick_folder");
    expect(stripSource).not.toContain("cmd_doctor_fix");
    expect(stripSource).not.toContain("confirmed:");
  });

  it("exposes direct Setup tools, Connect agent, expandable DoctorSummaryCard, and opt-in tour triggers", () => {
    expect(stripSource).toContain('openSetupWizard("devmap", "explain")');
    expect(stripSource).toContain('openSetupWizard("devmap", "connect")');
    expect(stripSource).toContain('data-testid="welcome-setup-tools"');
    expect(stripSource).toContain('data-testid="welcome-connect-agent"');
    expect(stripSource).toContain('data-testid="welcome-take-tour"');
    expect(stripSource).toContain('data-testid="readiness-toggle-doctor"');
    expect(stripSource).toContain("<DoctorSummaryCard compact />");
    expect(stripSource).toContain("Take guided tour");
  });

  it("shares first-run dismissal state with onboardingStore to prevent duplicate post-open prompts", () => {
    expect(stripSource).toContain("const showFirstRunCard = onboardingStore.showFirstRunCard;");
    expect(stripSource).toContain("await dismissFirstRun();");
    expect(stripSource).toContain('data-testid="readiness-dismiss"');
  });

  it("mounts lazily inside App.svelte Welcome card and dispatches waylode:open-walkthrough without importing productTour", () => {
    expect(appSource).toContain("loadEnvironmentReadinessStrip");
    expect(appSource).toContain(
      'props={{ onTakeTour: () => window.dispatchEvent(new CustomEvent("waylode:open-walkthrough")) }}',
    );
    expect(appSource).not.toContain('from "./lib/tools/productTour"');
  });
});
