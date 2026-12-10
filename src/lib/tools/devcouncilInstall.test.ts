import { describe, expect, it } from "vitest";
import {
  MANVI_GO_INSTALL_LATEST,
  PUBLIC_DEVCOUNCIL_GIT,
  buildDevcouncilInstallCommand,
  buildManviInstallCommand,
  resolvePrereqRemediation,
} from "./devcouncilInstall";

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

describe("resolvePrereqRemediation", () => {
  it("keeps macOS commands for Xcode CLT and Homebrew Go on macOS", () => {
    expect(resolvePrereqRemediation("c_compiler", "macos")?.command).toBe("xcode-select --install");
    expect(resolvePrereqRemediation("go", "macos")?.command).toBe("brew install go");
    expect(resolvePrereqRemediation("cargo", "macos")?.command).toContain("sh.rustup.rs");
  });

  it("emits Windows winget commands and never macOS commands on Windows", () => {
    for (const prereq of ["cargo", "c_compiler", "go", "curl"]) {
      const rem = resolvePrereqRemediation(prereq, "windows");
      expect(rem, prereq).toBeDefined();
      const combined = `${rem?.installHint ?? ""} ${rem?.command ?? ""}`;
      expect(combined).not.toContain("xcode-select");
      expect(combined).not.toContain("brew install go");
      expect(combined).not.toContain("sh.rustup.rs");
    }
    expect(resolvePrereqRemediation("cargo", "windows")?.command).toContain("winget");
    expect(resolvePrereqRemediation("c_compiler", "windows")?.command).toContain("winget");
    expect(resolvePrereqRemediation("go", "windows")?.command).toContain("winget");
  });

  it("never emits macOS commands on Linux or unknown hosts", () => {
    for (const os of ["linux", "unknown"] as const) {
      for (const prereq of ["cargo", "c_compiler", "go", "curl"]) {
        const rem = resolvePrereqRemediation(prereq, os);
        expect(rem, `${os}:${prereq}`).toBeDefined();
        const combined = `${rem?.installHint ?? ""} ${rem?.command ?? ""}`;
        expect(combined).not.toContain("xcode-select");
        expect(combined).not.toContain("brew install go");
      }
    }
  });
});
