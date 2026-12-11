import { describe, expect, it } from "vitest";
import {
  MANVI_GO_INSTALL_LATEST,
  PUBLIC_DEVCOUNCIL_GIT,
  RUNG_LABELS,
  buildDevcouncilInstallCommand,
  buildManviInstallCommand,
  formatActiveInstallOrder,
  formatBlockedInstallGuidance,
  prebuiltUnavailableReason,
  rungLabel,
} from "./devcouncilInstall";
import type { RungStatus, ToolStatus } from "./externalTools";

describe("buildDevcouncilInstallCommand", () => {
  it("installs standalone devmap from a checkout via the unified install.sh script", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "devmap",
      sourceCheckout: "/Users/me/DevCouncil",
    });
    expect(got.command).toBe("bash '/Users/me/DevCouncil/scripts/install.sh' --only=devmap");
    expect(got.command).not.toContain("install-components.sh");
    expect(got.command).not.toContain("uv");
    expect(got.runnable).toBe(true);
  });

  it("uses the unified script for full DevCouncil from a checkout", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "all",
      sourceCheckout: "/opt/DevCouncil",
    });
    expect(got.command).toBe("bash '/opt/DevCouncil/scripts/install.sh'");
    expect(got.command).not.toContain("uv");
    expect(got.runnable).toBe(true);
  });

  it("installs the analysis suite from a checkout via install.sh analysis", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "analysis",
      sourceCheckout: "/opt/DevCouncil",
    });
    expect(got.command).toBe("bash '/opt/DevCouncil/scripts/install.sh' analysis");
    expect(got.command).not.toContain("install-components.sh");
    expect(got.runnable).toBe(true);
  });

  it("refuses remote bulk host install without a checkout because the Go host requires Gusset via cgo", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "all",
      sourceCheckout: null,
    });
    expect(got.runnable).toBe(false);
    expect(got.command).toBe("");
    expect(got.command).not.toContain("cmd/devcouncil@latest");
    expect(got.note).toContain("Gusset");
  });

  it("falls back to cargo --git when there is no checkout", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "devmap",
      sourceCheckout: null,
    });
    expect(got.command).toBe(
      `cargo install --git ${PUBLIC_DEVCOUNCIL_GIT} --locked --force devmap-cli`,
    );
  });

  it("wraps a remote bulk install so Console can run it as one argv", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "analysis",
      sourceCheckout: null,
    });
    expect(got.command.startsWith("bash -c ")).toBe(true);
    expect(got.command).toContain("dc-store");
    expect(got.command).not.toContain("uv");
  });

  it("quotes a checkout path that contains a single quote", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "devmap",
      sourceCheckout: "/Users/o'brien/DevCouncil",
    });
    expect(got.runnable).toBe(true);
    expect(got.command).toContain("/Users/o'\\''brien/DevCouncil");
  });

  it("refuses a checkout path that contains a newline", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "devmap",
      sourceCheckout: "/tmp/DevCouncil\n/bin/true",
    });
    expect(got.runnable).toBe(false);
    expect(got.command).toBe("");
  });

  it("refuses a checkout path that contains a NUL", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "devmap",
      sourceCheckout: "/tmp/DevCouncil\0x",
    });
    expect(got.runnable).toBe(false);
    expect(got.command).toBe("");
  });

  it("single-quotes Windows paths so $HOME is not expanded", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "devmap",
      sourceCheckout: "C:\\Users\\$HOME\\DevCouncil",
      windows: true,
    });
    expect(got.command).toMatch(/-File '.*\$HOME.*'/);
    expect(got.command).not.toMatch(/-File "/);
  });

  it("emits a PowerShell file invocation on Windows checkouts", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "devmap",
      sourceCheckout: "C:\\src\\DevCouncil",
      windows: true,
    });
    expect(got.command).toContain("powershell");
    expect(got.command).toContain("install.ps1");
    expect(got.command).toContain("-Components devmap");
  });
});

describe("buildManviInstallCommand", () => {
  it("installs manvi from a local checkout on Unix", () => {
    const got = buildManviInstallCommand({ sourceCheckout: "/Users/me/Manvi" });
    expect(got.runnable).toBe(true);
    expect(got.command).toBe("go -C '/Users/me/Manvi/manvi' install ./cmd/manvi");
  });

  it("installs manvi from a local checkout on Windows", () => {
    const got = buildManviInstallCommand({
      sourceCheckout: "C:\\Users\\me\\Manvi",
      windows: true,
    });
    expect(got.runnable).toBe(true);
    expect(got.command).toBe("go -C 'C:\\Users\\me\\Manvi\\manvi' install ./cmd/manvi");
  });

  it("falls back to go install @latest when no checkout exists", () => {
    const got = buildManviInstallCommand({ sourceCheckout: null });
    expect(got.runnable).toBe(true);
    expect(got.command).toBe(MANVI_GO_INSTALL_LATEST);
  });

  it("escapes single quotes and rejects newline/NUL checkout paths", () => {
    const quoted = buildManviInstallCommand({ sourceCheckout: "/Users/o'brien/Manvi" });
    expect(quoted.runnable).toBe(true);
    expect(quoted.command).toContain("/Users/o'\\''brien/Manvi/manvi");

    expect(buildManviInstallCommand({ sourceCheckout: "/tmp/Manvi\nbad" }).runnable).toBe(false);
    expect(buildManviInstallCommand({ sourceCheckout: "/tmp/Manvi\0bad" }).runnable).toBe(false);
  });
});

describe("install ladder copy helpers", () => {
  const unavailableLadder: RungStatus[] = [
    { rung: "already_on_path", available: false, block: "not on PATH", command: null, cost: "nothing" },
    {
      rung: "prebuilt_release",
      available: false,
      block: "no compatible prebuilt devmap release pinned for x86_64-unknown-linux-gnu",
      command: null,
      cost: "seconds",
    },
    { rung: "toolchain_remote", available: false, block: "cargo is not installed", command: "cargo install ...", cost: "~1–2 min" },
    { rung: "local_checkout", available: false, block: "no local checkout", command: "cargo install --path ...", cost: "~1–2 min" },
  ];

  const availableLadder: RungStatus[] = [
    { rung: "already_on_path", available: false, block: "not on PATH", command: null, cost: "nothing" },
    {
      rung: "prebuilt_release",
      available: true,
      block: null,
      command: "download devmap-cli-x86_64-unknown-linux-gnu.tar.xz + verify checksum",
      cost: "seconds",
    },
    { rung: "toolchain_remote", available: true, block: null, command: "cargo install ...", cost: "~1–2 min" },
    { rung: "local_checkout", available: false, block: "no local checkout", command: "cargo install --path ...", cost: "~1–2 min" },
  ];

  it("omits prebuilt release from active install order when unavailable and includes it when available", () => {
    expect(formatActiveInstallOrder(unavailableLadder)).toBe(
      "PATH → Cargo / Go toolchain → local checkout",
    );
    expect(formatActiveInstallOrder(availableLadder)).toBe(
      "PATH → prebuilt release → Cargo / Go toolchain → local checkout",
    );
    expect(formatActiveInstallOrder(null)).toBe("PATH → Cargo / Go toolchain → local checkout");
  });

  it("keeps RUNG_LABELS.prebuilt_release and rungLabel accurate for available and unavailable rungs", () => {
    expect(RUNG_LABELS.prebuilt_release.title).toBe("Prebuilt release");
    expect(RUNG_LABELS.prebuilt_release.detail).toContain("when pinned");

    const available = rungLabel("prebuilt_release", availableLadder[1]);
    expect(available.title).toBe("Prebuilt release");
    expect(available.detail).toContain("ready to download");

    const unavailable = rungLabel("prebuilt_release", unavailableLadder[1]);
    expect(unavailable.title).toBe("Prebuilt release (unavailable)");
    expect(unavailable.detail).toContain("no compatible prebuilt devmap");
  });

  it("reports prebuiltUnavailableReason only when prebuilt_release is unavailable", () => {
    expect(prebuiltUnavailableReason(unavailableLadder)).toContain("no compatible prebuilt devmap");
    expect(prebuiltUnavailableReason(availableLadder)).toBeNull();
    expect(prebuiltUnavailableReason(undefined)).toBeNull();
  });

  it("formats blocked install guidance referencing prebuilt unavailability and required toolchain", () => {
    const devmapBlocked: ToolStatus = {
      tool: "devmap",
      installed: false,
      path: null,
      lookup: "missing",
      version: null,
      reason: "devmap is not installed",
      source_checkout: null,
      install_ready: false,
      install_block: "cargo is not installed",
      install_command: "cargo install ...",
      ladder: unavailableLadder,
    };
    const devmapMsg = formatBlockedInstallGuidance("devmap", devmapBlocked);
    expect(devmapMsg).toContain("No prebuilt devmap binary");
    expect(devmapMsg).toContain("Rust/Cargo");
    expect(devmapMsg).toContain("Prerequisites");

    const manviBlocked: ToolStatus = {
      ...devmapBlocked,
      tool: "manvi",
      install_block: "go is not installed",
      ladder: [
        { rung: "already_on_path", available: false, block: "not on PATH", command: null, cost: "nothing" },
        {
          rung: "prebuilt_release",
          available: false,
          block: "manvi has no Windows prebuilt",
          command: null,
          cost: "seconds",
        },
        { rung: "toolchain_remote", available: false, block: "go is not installed", command: "go install ...", cost: "under a minute" },
      ],
    };
    const manviMsg = formatBlockedInstallGuidance("manvi", manviBlocked);
    expect(manviMsg).toContain("No prebuilt manvi binary");
    expect(manviMsg).toContain("Go");
  });
});
