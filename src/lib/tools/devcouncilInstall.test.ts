// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { devmap_rev, manvi_rev } from "../../../sidecar-pins.json";
import {
  LINUX_PREREQ_REMEDIATION,
  PREREQ_REMEDIATION,
  PUBLIC_DEVCOUNCIL_GIT,
  RUNG_LABELS,
  WINDOWS_PREREQ_REMEDIATION,
  buildDevcouncilInstallCommand,
  buildManviInstallCommand,
  prereqRemediationFor,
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

  it("falls back to cargo --git at the pinned revision when there is no checkout", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "devmap",
      sourceCheckout: null,
    });
    expect(got.command).toBe(
      `cargo install --git ${PUBLIC_DEVCOUNCIL_GIT} --rev ${devmap_rev} --locked --force devmap-cli`,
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

  it("pins every remote DevCouncil build, on every system, to the revision this app supports", () => {
    for (const windows of [false, true]) {
      const { command } = buildDevcouncilInstallCommand({
        preset: "analysis",
        sourceCheckout: null,
        windows,
      });
      expect(command.match(/cargo install --git /g)).toHaveLength(4);
      expect(command.split(` --rev ${devmap_rev} --locked `)).toHaveLength(5);
    }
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
    expect(got.argv).toEqual([
      "powershell",
      "-NoProfile",
      "-File",
      "C:\\src\\DevCouncil\\scripts\\install.ps1",
      "-Components",
      "devmap",
    ]);
  });

  it("stops on failing cargo install steps in Windows remote analysis installs", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "analysis",
      sourceCheckout: null,
      windows: true,
    });
    expect(got.runnable).toBe(true);
    expect(got.command).toContain("powershell -NoProfile -Command ");
    expect(got.argv?.slice(0, 3)).toEqual(["powershell", "-NoProfile", "-Command"]);
    const psScript = got.argv?.[3] ?? "";
    expect(psScript.startsWith("$ErrorActionPreference = 'Stop'; ")).toBe(true);
    const checks = psScript.match(/if \(\$LASTEXITCODE -ne 0\) \{ exit \$LASTEXITCODE \}/g) ?? [];
    expect(checks).toHaveLength(4);
    expect(psScript).toContain("devmap-cli; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }");
    expect(psScript).toContain("--bin dcstore dc-store; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }");
    expect(psScript).toContain("--bin dcverify dc-verify; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }");
    expect(psScript).toContain("--bin dcgrep dc-grep; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }");
  });

  it("preserves apostrophes in Windows checkout paths via argv while keeping PowerShell quoting in command", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "analysis",
      sourceCheckout: "C:\\Users\\O'Brien\\DevCouncil",
      windows: true,
    });
    expect(got.runnable).toBe(true);
    expect(got.command).toContain("'C:\\Users\\O''Brien\\DevCouncil\\scripts\\install.ps1'");
    expect(got.argv).toEqual([
      "powershell",
      "-NoProfile",
      "-File",
      "C:\\Users\\O'Brien\\DevCouncil\\scripts\\install.ps1",
      "-Components",
      "analysis",
    ]);
  });
});

describe("buildManviInstallCommand", () => {
  it("installs manvi from a local checkout on Unix", () => {
    const got = buildManviInstallCommand({ sourceCheckout: "/Users/me/Manvi" });
    expect(got.runnable).toBe(true);
    expect(got.command).toBe("go -C '/Users/me/Manvi/manvi' install ./cmd/manvi ./cmd/anthropic-account...");
  });

  it("installs manvi from a local checkout on Windows", () => {
    const got = buildManviInstallCommand({
      sourceCheckout: "C:\\Users\\me\\Manvi",
      windows: true,
    });
    expect(got.runnable).toBe(true);
    expect(got.command).toBe("go -C 'C:\\Users\\me\\Manvi\\manvi' install ./cmd/manvi ./cmd/anthropic-account...");
  });

  it("falls back to go install at the pinned revision when no checkout exists", () => {
    const got = buildManviInstallCommand({ sourceCheckout: null });
    expect(got.runnable).toBe(true);
    expect(got.command).toBe(
      `go install github.com/bharathvbcr/Manvi/manvi/cmd/manvi@${manvi_rev}`,
    );
  });

  it("escapes single quotes and rejects newline/NUL checkout paths", () => {
    const quoted = buildManviInstallCommand({ sourceCheckout: "/Users/o'brien/Manvi" });
    expect(quoted.runnable).toBe(true);
    expect(quoted.command).toContain("/Users/o'\\''brien/Manvi/manvi");
    expect(quoted.argv).toEqual(["go", "-C", "/Users/o'brien/Manvi/manvi", "install", "./cmd/manvi", "./cmd/anthropic-account..."]);

    const winQuoted = buildManviInstallCommand({
      sourceCheckout: "C:\\Users\\O'Brien\\Manvi",
      windows: true,
    });
    expect(winQuoted.runnable).toBe(true);
    expect(winQuoted.command).toBe("go -C 'C:\\Users\\O''Brien\\Manvi\\manvi' install ./cmd/manvi ./cmd/anthropic-account...");
    expect(winQuoted.argv).toEqual([
      "go",
      "-C",
      "C:\\Users\\O'Brien\\Manvi\\manvi",
      "install",
      "./cmd/manvi",
      "./cmd/anthropic-account...",
    ]);

    expect(buildManviInstallCommand({ sourceCheckout: "/tmp/Manvi\nbad" }).runnable).toBe(false);
    expect(buildManviInstallCommand({ sourceCheckout: "/tmp/Manvi\0bad" }).runnable).toBe(false);
  });
});

describe("prerequisite remediation", () => {
  it("exposes a non-empty copyable Linux Go install command", () => {
    expect(LINUX_PREREQ_REMEDIATION.go?.command?.trim().length ?? 0).toBeGreaterThan(0);
    expect(LINUX_PREREQ_REMEDIATION.go?.command).toContain("go");
  });

  it("selects platform-appropriate remediation maps", () => {
    expect(prereqRemediationFor("macos")).toBe(PREREQ_REMEDIATION);
    expect(prereqRemediationFor("windows")).toBe(WINDOWS_PREREQ_REMEDIATION);
    expect(prereqRemediationFor("linux")).toBe(LINUX_PREREQ_REMEDIATION);
    expect(prereqRemediationFor("unknown")).toBe(PREREQ_REMEDIATION);
    expect(WINDOWS_PREREQ_REMEDIATION.c_compiler?.installHint).toContain("Visual Studio Build Tools");
  });
});

describe("install rung labels", () => {
  it("says what to do when no source folder is set for a local build", () => {
    const { detail } = RUNG_LABELS.local_checkout;
    expect(detail).toContain("Source step");
    expect(detail).toContain("WAYLODE_DEVCOUNCIL_ROOT");
    expect(detail).toContain("WAYLODE_MANVI_ROOT");
    expect(detail).toContain("Waylode itself has to see the variable");
    expect(detail).toContain("Dock");
    expect(detail).not.toContain("sibling");
  });
});
