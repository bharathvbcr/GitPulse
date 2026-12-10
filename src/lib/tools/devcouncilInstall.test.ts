import { describe, expect, it } from "vitest";
import {
  MANVI_GO_INSTALL_LATEST,
  PREREQ_REMEDIATION,
  PREREQ_REMEDIATION_BY_OS,
  PUBLIC_DEVCOUNCIL_GIT,
  buildDevcouncilInstallCommand,
  buildManviInstallCommand,
  getPrereqRemediation,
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

describe("OS-aware prerequisite remediation", () => {
  it("preserves macOS commands on macOS", () => {
    expect(getPrereqRemediation("c_compiler", "macos")?.command).toBe("xcode-select --install");
    expect(getPrereqRemediation("go", "macos")?.command).toBe("brew install go");
    expect(getPrereqRemediation("cargo", "macos")?.command).toContain("sh.rustup.rs");
    expect(PREREQ_REMEDIATION_BY_OS.macos).toBe(PREREQ_REMEDIATION);
  });

  it("returns Windows winget commands and omits macOS/Unix shell commands on Windows", () => {
    expect(getPrereqRemediation("cargo", "windows")?.command).toBe("winget install Rustlang.Rustup");
    expect(getPrereqRemediation("c_compiler", "windows")?.command).toContain("VisualStudio");
    expect(getPrereqRemediation("go", "windows")?.command).toBe("winget install GoLang.Go");
    for (const key of ["cargo", "c_compiler", "go", "curl"]) {
      const entry = getPrereqRemediation(key, "windows");
      expect(entry?.installHint).not.toMatch(/macOS|Homebrew|Xcode/);
      expect(entry?.command ?? "").not.toMatch(/xcode-select|brew |sh\.rustup\.rs/);
    }
  });

  it("returns Linux-appropriate guidance without Xcode or Homebrew commands on Linux", () => {
    expect(getPrereqRemediation("c_compiler", "linux")?.command).toContain("build-essential");
    expect(getPrereqRemediation("go", "linux")?.command).toBeUndefined();
    expect(getPrereqRemediation("go", "linux")?.installHint).toContain("go.dev/dl/");
    for (const key of ["cargo", "c_compiler", "go", "curl"]) {
      const entry = getPrereqRemediation(key, "linux");
      expect(entry?.installHint).not.toMatch(/macOS|Homebrew|Xcode/);
      expect(entry?.command ?? "").not.toMatch(/xcode-select|brew /);
    }
  });
});
