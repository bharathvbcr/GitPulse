import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import OptionalToolsSetupBanner from "./OptionalToolsSetupBanner.svelte";
import { onboardingStore } from "../../tools/onboardingStore";
import type { ToolStatus, ToolsStatus } from "../../tools/externalTools";

function toolStatus(tool: "devmap" | "manvi", installed: boolean): ToolStatus {
  return {
    tool,
    installed,
    path: installed ? `/usr/local/bin/${tool}` : null,
    lookup: installed ? "path_search" : "missing",
    version: installed ? "0.1.0" : null,
    reason: null,
    source_checkout: null,
    install_ready: !installed,
    install_block: null,
    install_command: `cargo install ${tool}`,
  };
}

function makeStatus(devmapInstalled: boolean, manviInstalled: boolean): ToolsStatus {
  return {
    devmap: toolStatus("devmap", devmapInstalled),
    manvi: toolStatus("manvi", manviInstalled),
  };
}

afterEach(() => {
  onboardingStore.status.set(null);
});

describe("OptionalToolsSetupBanner", () => {
  it("renders nothing when tool status has not loaded yet", () => {
    onboardingStore.status.set(null);
    const { body } = render(OptionalToolsSetupBanner);
    expect(body).not.toContain('data-testid="optional-tools-setup-banner"');
  });

  it("renders nothing when both DevCouncil and Manvi are installed", () => {
    onboardingStore.status.set(makeStatus(true, true));
    const { body } = render(OptionalToolsSetupBanner);
    expect(body).not.toContain('data-testid="optional-tools-setup-banner"');
  });

  it("renders inline install and connect actions when a tool is missing", () => {
    onboardingStore.status.set(makeStatus(false, true));
    const { body } = render(OptionalToolsSetupBanner);
    expect(body).toContain('data-testid="optional-tools-setup-banner"');
    expect(body).toContain("Install DevCouncil &amp; Manvi");
    expect(body).toContain("Connect agent");
  });
});
