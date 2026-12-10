import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import InlineToolSetupPanel from "./InlineToolSetupPanel.svelte";
import { onboardingStore } from "../../tools/onboardingStore";
import type { ToolsStatus } from "../../tools/externalTools";

function mockStatus(devmapInstalled: boolean, manviInstalled: boolean): ToolsStatus {
  return {
    devmap: {
      tool: "devmap",
      installed: devmapInstalled,
      binary: devmapInstalled ? "/usr/local/bin/devmap" : null,
      version: devmapInstalled ? "0.4.0" : null,
      source_checkout: null,
      install_ready: true,
      install_block: null,
      install_command: "cargo install devmap-cli",
      disabled: false,
    },
    manvi: {
      tool: "manvi",
      installed: manviInstalled,
      binary: manviInstalled ? "/usr/local/bin/manvi" : null,
      version: manviInstalled ? "0.2.0" : null,
      source_checkout: null,
      install_ready: true,
      install_block: null,
      install_command: "go install manvi",
      disabled: false,
    },
  };
}

describe("InlineToolSetupPanel", () => {
  it("renders DevMap inline setup controls when devmap is missing", () => {
    onboardingStore.status.set(mockStatus(false, false));
    onboardingStore.installing.set(null);
    onboardingStore.verify.set(null);

    const { body } = render(InlineToolSetupPanel, { props: { tool: "devmap" } });
    expect(body).toContain('data-testid="inline-tool-setup"');
    expect(body).toContain('data-tool="devmap"');
    expect(body).toContain("Install devmap");
    expect(body).toContain("Check prerequisites");
    expect(body).toContain("Verify");
    expect(body).toContain("Not installed");
  });

  it("renders Manvi inline setup controls when manvi is missing", () => {
    onboardingStore.status.set(mockStatus(false, false));
    onboardingStore.installing.set(null);
    onboardingStore.verify.set(null);

    const { body } = render(InlineToolSetupPanel, { props: { tool: "manvi" } });
    expect(body).toContain('data-tool="manvi"');
    expect(body).toContain("Install manvi");
    expect(body).toContain("Check prerequisites");
    expect(body).toContain("Verify");
  });

  it("renders live install progress and cancel button while installing", () => {
    onboardingStore.status.set(mockStatus(false, false));
    onboardingStore.installing.set("devmap");
    onboardingStore.progressLine.set("Compiling devmap-cli v0.4.0");

    const { body } = render(InlineToolSetupPanel, { props: { tool: "devmap" } });
    expect(body).toContain('data-testid="inline-setup-progress"');
    expect(body).toContain("Compiling devmap-cli v0.4.0");
    expect(body).toContain("Cancel");

    onboardingStore.installing.set(null);
    onboardingStore.progressLine.set(null);
  });

  it("renders verified status only when verify passes for this tool", () => {
    onboardingStore.status.set(mockStatus(true, false));
    onboardingStore.verify.set({
      tool: "devmap",
      ok: true,
      binary: "/usr/local/bin/devmap",
      checks: [{ name: "version", ok: true, detail: "0.4.0" }],
    });

    const { body } = render(InlineToolSetupPanel, { props: { tool: "devmap" } });
    expect(body).toContain('data-testid="inline-setup-verified"');
    expect(body).toContain("Setup verified");

    onboardingStore.verify.set(null);
  });
});
