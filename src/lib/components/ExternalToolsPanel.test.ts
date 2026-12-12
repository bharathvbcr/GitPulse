import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  formatBlockedInstallGuidance,
  prebuiltUnavailableReason,
} from "../tools/devcouncilInstall";
import type { ToolStatus } from "../tools/externalTools";

const source = readFileSync(new URL("./ExternalToolsPanel.svelte", import.meta.url), "utf8");

function makeStatus(overrides: Partial<ToolStatus>): ToolStatus {
  return {
    tool: "devmap",
    installed: false,
    path: null,
    lookup: "missing",
    version: null,
    reason: "devmap is not installed",
    source_checkout: null,
    install_ready: false,
    install_block: "cargo is not installed",
    install_command: "cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force devmap-cli",
    ladder: [
      { rung: "already_on_path", available: false, block: "devmap is not on PATH", command: null, cost: "nothing" },
      {
        rung: "prebuilt_release",
        available: false,
        block: "no compatible prebuilt devmap release pinned for x86_64-unknown-linux-gnu",
        command: null,
        cost: "seconds",
      },
      { rung: "toolchain_remote", available: false, block: "cargo is not installed", command: "cargo install ...", cost: "~1–2 min" },
      { rung: "local_checkout", available: false, block: "no local checkout", command: "cargo install --path ...", cost: "~1–2 min" },
    ],
    ...overrides,
  };
}

describe("ExternalToolsPanel install ladder guidance", () => {
  it("renders blocked install guidance with direct Prerequisites and Terminal commands actions", () => {
    expect(source).toContain("formatBlockedInstallGuidance");
    expect(source).toContain('data-testid={`external-tool-blocked-${row.tool}`}');
    expect(source).toContain('openSetupWizard(row.tool, "preflight")');
    expect(source).toContain('openSetupWizard(row.tool, "install")');
    expect(source).toContain("Prerequisites");
    expect(source).toContain("Terminal commands");
  });

  it("handles both unavailable and available prebuilt_release rungs accurately", () => {
    const unavailable = makeStatus({ tool: "devmap", install_ready: false });
    expect(prebuiltUnavailableReason(unavailable.ladder)).toContain("no compatible prebuilt devmap");
    const blockedMsg = formatBlockedInstallGuidance("devmap", unavailable);
    expect(blockedMsg).toContain("No prebuilt devmap binary");
    expect(blockedMsg).toContain("Rust/Cargo");

    const available = makeStatus({
      tool: "devmap",
      install_ready: true,
      install_block: null,
      ladder: [
        { rung: "already_on_path", available: false, block: "not on PATH", command: null, cost: "nothing" },
        {
          rung: "prebuilt_release",
          available: true,
          block: null,
          command: "download devmap-cli-x86_64-unknown-linux-gnu.tar.xz + verify checksum",
          cost: "seconds",
        },
        { rung: "toolchain_remote", available: false, block: "cargo is not installed", command: "cargo install ...", cost: "~1–2 min" },
        { rung: "local_checkout", available: false, block: "no local checkout", command: "cargo install --path ...", cost: "~1–2 min" },
      ],
    });
    expect(prebuiltUnavailableReason(available.ladder)).toBeNull();
  });
});
