import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  MANVI_GO_INSTALL_LATEST,
  MANVI_GO_REV,
  PUBLIC_DEVCOUNCIL_GIT,
  PUBLIC_DEVCOUNCIL_REV,
  buildDevcouncilInstallCommand,
  buildManviInstallCommand,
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

  it("falls back to pinned cargo --git --rev when there is no checkout", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "devmap",
      sourceCheckout: null,
    });
    expect(got.command).toBe(
      `cargo install --git ${PUBLIC_DEVCOUNCIL_GIT} --rev ${PUBLIC_DEVCOUNCIL_REV} --locked --force devmap-cli`,
    );
  });

  it("wraps a pinned remote bulk install so Console can run it as one argv", () => {
    const got = buildDevcouncilInstallCommand({
      preset: "analysis",
      sourceCheckout: null,
    });
    expect(got.command.startsWith("bash -c ")).toBe(true);
    expect(got.command).toContain(`--rev ${PUBLIC_DEVCOUNCIL_REV} --locked --force devmap-cli`);
    expect(got.command).toContain(`--rev ${PUBLIC_DEVCOUNCIL_REV} --locked --force --bin dcstore dc-store`);
    expect(got.command).toContain(`--rev ${PUBLIC_DEVCOUNCIL_REV} --locked --force --bin dcverify dc-verify`);
    expect(got.command).toContain(`--rev ${PUBLIC_DEVCOUNCIL_REV} --locked --force --bin dcgrep dc-grep`);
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

  it("falls back to pinned go install @<commit> when no checkout exists", () => {
    const got = buildManviInstallCommand({ sourceCheckout: null });
    expect(got.runnable).toBe(true);
    expect(got.command).toBe(MANVI_GO_INSTALL_LATEST);
    expect(got.command).toBe(
      `go install github.com/bharathvbcr/Manvi/manvi/cmd/manvi@${MANVI_GO_REV}`,
    );
    expect(got.command).not.toContain("@latest");
  });

  it("escapes single quotes and rejects newline/NUL checkout paths", () => {
    const quoted = buildManviInstallCommand({ sourceCheckout: "/Users/o'brien/Manvi" });
    expect(quoted.runnable).toBe(true);
    expect(quoted.command).toContain("/Users/o'\\''brien/Manvi/manvi");

    expect(buildManviInstallCommand({ sourceCheckout: "/tmp/Manvi\nbad" }).runnable).toBe(false);
    expect(buildManviInstallCommand({ sourceCheckout: "/tmp/Manvi\0bad" }).runnable).toBe(false);
  });
});

describe("remote install pin parity", () => {
  it("matches VENDOR.json and Rust tool_install pins", () => {
    const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
    const vendor = JSON.parse(
      readFileSync(path.join(repoRoot, "src-tauri/vendored/VENDOR.json"), "utf8"),
    ) as {
      crates: Array<{ name: string; origin: { repo: string; commit: string } }>;
      contracts: { origin: { repo: string; commit: string } };
    };
    const devcouncilCrates = vendor.crates.filter((c) => c.origin.repo === "devcouncil");
    expect(devcouncilCrates.length).toBeGreaterThan(0);
    for (const crate of devcouncilCrates) {
      expect(crate.origin.commit, `vendored crate ${crate.name}`).toBe(PUBLIC_DEVCOUNCIL_REV);
    }
    expect(vendor.contracts.origin.repo).toBe("devcouncil");
    expect(vendor.contracts.origin.commit).toBe(PUBLIC_DEVCOUNCIL_REV);

    const rustSource = readFileSync(
      path.join(repoRoot, "src-tauri/src/tool_install/mod.rs"),
      "utf8",
    );
    const rustDevmapRev = rustSource.match(/pub const PUBLIC_DEVMAP_REV:\s*&str\s*=\s*"([0-9a-f]{40})";/)?.[1];
    const rustManviRev = rustSource.match(/pub const MANVI_GO_REV:\s*&str\s*=\s*"([0-9a-f]{40})";/)?.[1];
    expect(rustDevmapRev).toBe(PUBLIC_DEVCOUNCIL_REV);
    expect(rustManviRev).toBe(MANVI_GO_REV);
  });
});
