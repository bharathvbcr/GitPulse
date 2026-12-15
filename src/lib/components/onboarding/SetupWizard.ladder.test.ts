import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SetupWizard from "./SetupWizard.svelte";
import { onboardingStore } from "../../tools/onboardingStore";
import type { LadderAssessment, ToolsStatus } from "../../tools/externalTools";

function makeStatus(installReady: boolean): ToolsStatus {
  const base = {
    installed: false,
    path: null,
    lookup: "missing" as const,
    version: null,
    reason: "not found",
    source_checkout: null,
    install_ready: installReady,
    install_block: installReady ? null : "cargo / go not installed",
    install_command: "",
  };
  return {
    devmap: { ...base, tool: "devmap" },
    manvi: { ...base, tool: "manvi" },
  };
}

function makeLadder(prebuiltAvailable: boolean, block: string | null): LadderAssessment {
  return {
    tool: "devmap",
    selected: prebuiltAvailable ? "prebuilt_release" : null,
    rungs: [
      {
        rung: "already_on_path",
        available: false,
        block: "not on PATH",
        command: null,
        cost: "instant",
      },
      {
        rung: "prebuilt_release",
        available: prebuiltAvailable,
        block,
        command: null,
        cost: "~5 seconds",
      },
      {
        rung: "toolchain_remote",
        available: false,
        block: "cargo not installed",
        command: null,
        cost: "2-5 minutes",
      },
    ],
  };
}

afterEach(() => {
  onboardingStore.wizard.set({
    open: false,
    tool: "devmap",
    step: "explain",
    focusToolOnly: false,
    preset: "devmap",
  });
  onboardingStore.status.set(null);
  onboardingStore.ladder.set(null);
});

describe("SetupWizard ladder-driven CTA", () => {
  it("enables prebuilt install CTA when prebuilt_release rung is pinned and available", () => {
    onboardingStore.wizard.set({
      open: true,
      tool: "devmap",
      step: "explain",
      focusToolOnly: false,
      preset: "devmap",
    });
    onboardingStore.status.set(makeStatus(false));
    onboardingStore.ladder.set(makeLadder(true, null));

    const { body } = render(SetupWizard);
    expect(body).toContain('data-testid="setup-express-cta"');
    expect(body).toContain("Install DevCouncil &amp; Manvi");
    expect(body).toContain("SHA-256 verified prebuilt archives");
    expect(body).not.toContain('data-testid="setup-prebuilt-unavailable"');
    expect(body).not.toContain("Prebuilt install unavailable");
  });

  it("shows explicit unavailable reason and disables CTA when no prebuilt pin or toolchain exists", () => {
    const reason = "no pinned prebuilt devmap release for x86_64-unknown-linux-gnu; Waylode installs only releases whose checksum it carries";
    onboardingStore.wizard.set({
      open: true,
      tool: "devmap",
      step: "explain",
      focusToolOnly: false,
      preset: "devmap",
    });
    onboardingStore.status.set(makeStatus(false));
    onboardingStore.ladder.set(makeLadder(false, reason));

    const { body } = render(SetupWizard);
    expect(body).toContain('data-testid="setup-express-cta"');
    expect(body).toContain("Prebuilt install unavailable");
    expect(body).toContain('data-testid="setup-prebuilt-unavailable"');
    expect(body).toContain(reason);
    expect(body).toContain('data-testid="setup-install-guidance"');
    expect(body).not.toContain("in one click");
  });

  it("embeds DoctorDiagnosticsCard on the verify step", () => {
    onboardingStore.wizard.set({
      open: true,
      tool: "devmap",
      step: "verify",
      focusToolOnly: false,
      preset: "devmap",
    });
    const { body } = render(SetupWizard);
    expect(body).toContain('data-testid="doctor-diagnostics-card"');
    expect(body).toContain('data-testid="run-doctor-btn"');
  });
});
