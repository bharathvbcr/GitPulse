// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { prereqRemediationFor } from "../../tools/devcouncilInstall";

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "SetupWizard.svelte"), "utf8");

describe("SetupWizard DevCouncil and Manvi install", () => {
  it("offers DevMap-only, analysis, and full presets plus Manvi CLI command generation", () => {
    expect(source).toContain("DEVCOUNCIL_PRESETS");
    expect(source).toContain("buildManviInstallCommand");
    expect(source).toContain("prereqRemediationFor");
    expect(source).toContain("MANVI_NEXT_STEPS");
    expect(source).toContain("DEVCOUNCIL_NEXT_STEPS");
    expect(source).toContain("Copy command");
    expect(source).toContain("Run in terminal");
    expect(source).toContain("!installSpec.runnable");
    expect(source).not.toContain("uv run");
    expect(source).not.toContain("uv tool");
  });

  it("lists other tools below the requirements of the Check step, and nowhere else", () => {
    expect(source.match(/<OtherTools \/>/g)).toHaveLength(1);
    const check = source.slice(source.indexOf('$wizard.step === "preflight"}'), source.indexOf('$wizard.step === "install"}'));
    expect(check.indexOf("<OtherTools />")).toBeGreaterThan(check.indexOf("$preflight.requirements"));
  });

  it("selects OS-aware prerequisite remediation in preflight instead of macOS-only PREREQ_REMEDIATION", () => {
    expect(source).toContain("prereqRemediationFor($hostPlatform.os)");
    expect(source).toContain("prereqRemediation[req.name]");
    expect(source).not.toContain("PREREQ_REMEDIATION[req.name]");

    const win = prereqRemediationFor("windows");
    expect(win.cargo?.command).toContain("winget");
    expect(win.c_compiler?.installHint).toContain("Visual Studio Build Tools");
    expect(win.go?.command).toContain("winget");
    expect(win.curl?.command).toBeUndefined();

    const linux = prereqRemediationFor("linux");
    expect(linux.c_compiler?.command).toContain("build-essential");
    expect(linux.go?.command).toContain("golang-go");
    expect(linux.curl?.command).toContain("curl");

    const macos = prereqRemediationFor("macos");
    expect(macos.c_compiler?.command).toBe("xcode-select --install");
    expect(macos.go?.command).toBe("brew install go");
    expect(macos.curl?.command).toBeUndefined();

    expect(prereqRemediationFor("unknown")).toEqual(macos);
  });

  it("shows structured verify metadata (store schema, graph schema, Manvi protocol/posture)", () => {
    expect(source).toContain("store_schema");
    expect(source).toContain("code_graph_schema");
    expect(source).toContain("manvi_protocol");
    expect(source).toContain("manvi_posture");
    expect(source).toContain("setup-verify-result");
  });

  it("uses per-tool verification reports on the Verify and Done steps", () => {
    expect(source).toContain("const verifyByTool = onboardingStore.verifyByTool;");
    expect(source).toContain("const verify = onboardingStore.verify;");
    expect(source).toContain("setupStackOutcome($verifyByTool, stackTools)");
    expect(source).toContain("setupOutcome($verify, $wizard.tool)");
    expect(source).toContain("$verifyByTool[toolId]");
    expect(source).toContain("{#if $verify && $verify.tool === $wizard.tool}");
  });

  it("runs the documented command through Console, not the Manvi action gate", () => {
    expect(source).toContain("enqueueConsoleLaunch");
    expect(source).toContain("repoStore.setTerminalOpen(true)");
    expect(source).not.toContain("cmd_manvi_run_action");
  });
});

describe("SetupWizard with no repository open", () => {
  // The Console runs through cmd_terminal_run, which validates a repository
  // path, so there is no terminal to run in. The button is not rendered (it
  // used to be a disabled control with its reason in a tooltip), the reason is
  // said on the page, and Copy command keeps working.
  it("renders Run in terminal only when a repository is open, and says why otherwise", () => {
    expect(source).toMatch(/\{#if repoPath\}\s*<button[\s\S]*?Run in terminal[\s\S]*?\{\/if\}/);
    expect(source).not.toMatch(/disabled=\{!repoPath/);
    expect(source).toContain('data-testid="no-repo-terminal-note"');
    expect(source).toContain("{#if !repoPath}");
  });

  it("keeps Copy command independent of the repository", () => {
    const copy = source.slice(source.indexOf("Copy command") - 400, source.indexOf("Copy command"));
    expect(copy).not.toContain("repoPath");
  });
});

describe("SetupWizard dialog accessibility", () => {
  it("traps focus, closes on Escape, and restores focus through the shared action", () => {
    expect(source).toContain('import { trapFocus } from "../../ui/focusTrap"');
    expect(source).toMatch(/aria-modal="true"[\s\S]*?use:trapFocus/);
    expect(source).toContain('event.key !== "Escape"');
    expect(source).toContain("isImeComposition(event)");
    expect(source).toContain("onkeydown={onDialogKeydown}");
  });

  it("keeps the dialog role on the card, not the scrim", () => {
    expect(source).toMatch(/<div\s+class="gp-scrim[^>]*role="presentation"/);
    expect(source.match(/role="dialog"/g)).toHaveLength(1);
  });

  it("cannot Install before the selected tool's ladder has loaded", () => {
    // Still gated on the ladder; SO-2 added "while any tool is installing" in front.
    expect(source).toMatch(/disabled=\{\$installing !== null \|\|\s+!\$ladder \|\|/);
  });

  it("displays Manvi's BrandMark in the wizard header and manvi tool selector", () => {
    expect(source).toContain('import BrandMark from "../BrandMark.svelte"');
    expect(source).toMatch(/\{#if \$wizard\.tool === "manvi"\}\s*<BrandMark mark="manvi"/);
    expect(source).toMatch(/\{#if t === "manvi"\}\s*<BrandMark mark="manvi"/);
  });

  it("offers one-click DevCouncil & Manvi express install and in-app analysis preset install", () => {
    expect(source).toContain('data-testid="setup-express-install"');
    expect(source).toContain("runInstallStack");
    expect(source).toContain("bestInstallRung");
    expect(source).toContain('$wizard.preset !== "all"');
    expect(source).toContain("Install DevCouncil & Manvi");
  });

  it("decouples Quick Install preset from analysis_install_ready and gates analysis-only buttons with prerequisite guidance", () => {
    expect(source).toContain("analysis_install_ready");
    expect(source).toContain('analysisInstallReady ? "analysis" : "devmap"');
    expect(source).toContain("runInstallStack({ devcouncilPreset: quickInstallPreset })");
    expect(source).not.toContain('runInstallStack({ devcouncilPreset: "analysis" })');
    expect(source).toContain('runInstall("devmap", null, "devmap")');
    expect(source).toContain("disabled={$stackInstall.active || $installing !== null || !analysisInstallReady}");
    expect(source).toContain("selectedPresetBlocked");
    expect(source).toContain('data-testid="setup-analysis-prereq-note"');
    expect(source).toContain("enables Manvi workbench runs and requires Cargo plus a local checkout");
    expect(source).toContain("$stackInstall.failures");
    expect(source).not.toContain("$stackInstall.failed");
  });
});

describe("SetupWizard three-rung ladder copy", () => {
  it("does not call a tool verified when it only ran and fits this version", () => {
    // Nothing here checked a signature; the ladder's own text says when one was.
    expect(source).toContain("It runs and fits this version ({$verify.detail}).");
    expect(source).not.toContain("Verified ({$verify.detail})");
    expect(source).toContain("{rung.block}");
  });

  it("names the same rungs in Settings, and when a prebuilt release is offered", () => {
    const settings = readFileSync(new URL("../SettingsModal.svelte", import.meta.url), "utf8").replace(/\s+/g, " ");
    expect(settings).toContain("PATH → prebuilt release → local checkout. A prebuilt release is offered only if this version can check it.");
  });

  it("lists only the three active install rungs and omits removed remote Git build copy", () => {
    expect(source).toContain("Install order: PATH → prebuilt release → local checkout.");
    expect(source).not.toContain("Cargo / Go toolchain → local checkout");
    expect(source).not.toContain("Cargo and Go can build from Git directly");
    expect(source).not.toContain("No sibling checkout detected");
  });

  it("guides users to clone a local checkout in the Source step when prebuilt releases are unavailable", () => {
    expect(source).toContain("No local source checkout detected");
    expect(source).toContain(
      "In-app installation checks PATH, then a prebuilt release, then a local checkout. When prebuilt releases are unavailable, clone a local checkout below so Waylode can build from source in the Install step.",
    );
  });

  it("directs users to the Source step when a local checkout is missing while keeping toolchain guidance", () => {
    expect(source).toContain("!tool.source_checkout");
    // The typed field decides; the block's wording is display text, and
    // reading it for a phrase is what error-classifier-contract forbids.
    expect(source).not.toMatch(/\.test\(tool\.install_block/);
    expect(source).toContain("Clone a local checkout in the Source step first, or copy a shell command in the Install step.");
    expect(source).toContain(
      "Clone a local checkout in the Source step and install Rust/Cargo or Go in Check prerequisites, or copy a shell command in the Install step.",
    );
    expect(source).toContain(
      "Install Rust/Cargo or Go first in Check prerequisites, or copy a shell command in the Install step.",
    );
  });
});

describe("SetupWizard busy guards and error handling", () => {
  it("guards Quick Install and single-tool install controls while a stack install is active or status is not ready", () => {
    expect(source).toContain("{#if $stackInstall.active || $installing !== null}");
    expect(source).toContain("disabled={$stackInstall.active || $installing !== null || !statusReady || !anyMissingInstallReady}");
    expect(source).toContain("disabled={$stackInstall.active || $installing !== null || !statusReady || !$status?.devmap.install_ready}");
    expect(source).toContain("disabled={$stackInstall.active || $installing !== null || !statusReady || !$status?.manvi.install_ready}");
  });

  it("handles folder-picker errors and guards cloning in the Source step", () => {
    expect(source).toMatch(/async function pickCloneParent\(\)[\s\S]*?try \{[\s\S]*?cmd_pick_folder[\s\S]*?\} catch \(e\) \{[\s\S]*?cloneNote = describeError\(e, "setup-wizard"\)/);
    expect(source).toMatch(/async function doClone\(\)[\s\S]*?if \(!cloneParent \|\| cloning\) return;[\s\S]*?cloning = true;[\s\S]*?finally \{[\s\S]*?cloning = false;/);
    expect(source).toMatch(/disabled=\{cloning\} onclick=\{\(\) => void pickCloneParent\(\)\}/);
    expect(source).toMatch(/disabled=\{cloning\} onclick=\{\(\) => void doClone\(\)\}/);
  });

  it("forwards pre-tokenized argv to enqueueConsoleLaunch for terminal installs", () => {
    expect(source).toMatch(/enqueueConsoleLaunch\(\{[\s\S]*?argv: installSpec\.argv/);
  });
});
