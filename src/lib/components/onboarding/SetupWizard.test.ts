import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "SetupWizard.svelte"), "utf8");

describe("SetupWizard DevCouncil and Manvi install", () => {
  it("offers DevMap-only, analysis, and full presets plus Manvi CLI command generation", () => {
    expect(source).toContain("DEVCOUNCIL_PRESETS");
    expect(source).toContain("buildManviInstallCommand");
    expect(source).toContain("resolvePrereqRemediation");
    expect(source).toContain("MANVI_NEXT_STEPS");
    expect(source).toContain("DEVCOUNCIL_NEXT_STEPS");
    expect(source).toContain("Copy command");
    expect(source).toContain("Run in terminal");
    expect(source).toContain("!installSpec.runnable");
    expect(source).not.toContain("uv run");
    expect(source).not.toContain("uv tool");
  });

  it("shows structured verify metadata (store schema, graph schema, Manvi protocol/posture)", () => {
    expect(source).toContain("store_schema");
    expect(source).toContain("code_graph_schema");
    expect(source).toContain("manvi_protocol");
    expect(source).toContain("manvi_posture");
    expect(source).toContain("setup-verify-result");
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
  it("delegates focus trapping, IME-safe Escape, and modal semantics to Dialog.svelte", () => {
    expect(source).toContain('import Dialog from "../Dialog.svelte"');
    expect(source).toContain("<Dialog");
    expect(source).toContain("open={$wizard.open}");
    expect(source).toContain("onclose={closeSetupWizard}");
    expect(source).toContain("layer={LAYERS.PROMPT}");
    expect(source).not.toContain('role="dialog"');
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

  it("offers one-click code map & Manvi express install and in-app analysis preset install", () => {
    expect(source).toContain('data-testid="setup-express-install"');
    expect(source).toContain("runInstallStack");
    expect(source).toContain("bestInstallRung");
    expect(source).toContain('$wizard.preset !== "all"');
    expect(source).toContain("Install code map & Manvi");
  });

  it("streamlines setup into 3 steps with an expandable advanced section", () => {
    expect(source).toContain('t("setup.step.explain")');
    expect(source).toContain('t("setup.step.install")');
    expect(source).toContain('t("setup.step.connect")');
    expect(source).not.toContain('t("setup.step.source")');
    expect(source).not.toContain('t("setup.step.preflight")');
    expect(source).not.toContain('t("setup.step.verify")');
    expect(source).not.toContain('t("setup.step.done")');
    expect(source).toContain('data-testid="setup-advanced-section"');
  });

  it("shows bundled ready status, Connect agent CTA, and collapsed Advanced override when sidecars are bundled", () => {
    expect(source).toContain("Bundled · Ready");
    expect(source).toContain("Optional tools included with Waylode");
    expect(source).toContain('"setup-bundled-banner"');
    expect(source).toContain('data-testid="setup-connect-agent"');
    expect(source).toContain('data-testid="setup-advanced-override"');
    expect(source).toContain("Advanced: use custom binary or local source checkout");
  });

  it("renders structured install progress, Try download again recovery, and non-repo Open a repository action", () => {
    expect(source).toContain("InstallProgressBar");
    expect(source).toContain("Try download again");
    expect(source).toContain('data-testid="setup-retry-banner"');
    expect(source).toContain('data-testid="setup-recovery-footer"');
    expect(source).toContain('data-testid="open-repo-recovery-btn"');
    expect(source).toContain("openRepositoryFromWizard");
  });
});
