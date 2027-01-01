// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * Source pins for Settings / setup-wizard wiring that lives in Svelte
 * templates. vitest runs in node with no component mount, so the behaviours
 * below cannot be driven here; what can be pinned is the one line each fix
 * turns on, so a revert fails loudly instead of waiting for a browser pass.
 */
const read = (name: string) => readFileSync(new URL(`./${name}`, import.meta.url), "utf8");

describe("Settings panels load once (SO-1)", () => {
  for (const name of ["LappiSettings.svelte", "HostLoadSetting.svelte", "SessionAlertSettings.svelte"]) {
    const source = read(name);
    it(`${name} gates its load effect on one recorded attempt, not on success`, () => {
      // `!loaded && !busy` re-fires as `busy` settles after every rejection.
      expect(source).not.toMatch(/active && !loaded/);
      expect(source).toContain("loader.request()");
    });
  }

  it("the Lappi and host-load panels offer Retry beside their error", () => {
    for (const name of ["LappiSettings.svelte", "HostLoadSetting.svelte"]) {
      expect(read(name)).toContain("loader.retry()");
    }
  });

  it("the host-load toggles and the profile select stay disabled until a read has succeeded, so defaults are never saved over real settings", () => {
    const source = read("HostLoadSetting.svelte");
    expect(source).toContain("readOk = true");
    // The two original switches, the incremental-compilation switch, the
    // memory profile select and the end-at-the-cap (terminate) switch.
    expect(source.match(/disabled=\{busy \|\| !readOk/g)).toHaveLength(5);
    expect(source).toContain("disabled={busy || !readOk || supervisor !== \"act\"}");
    // The segments (command gate, memory supervisor, lease mode, slot count)
    // save only after a read.
    expect(source.match(/if \(readOk && !busy\)/g)).toHaveLength(4);
  });

  it("the command-gate mode is not saved before a read has succeeded either", () => {
    const source = read("HostLoadSetting.svelte");
    expect(source).toContain("if (readOk && !busy) void save({ hook_mode: next })");
  });

  it("the notification panel shows the store's load failure instead of the default form", () => {
    const source = read("SessionAlertSettings.svelte");
    expect(source).toContain("sessionAlertsLoadError");
    expect(source).toContain("session-alerts-load-error");
  });
});

describe("Settings and Shortcuts Escape handling (SO-8)", () => {
  const settings = read("SettingsModal.svelte");
  const shortcuts = read("ShortcutsModal.svelte");

  it("both dialogs ignore an IME Escape", () => {
    expect(settings).toContain("isDialogEscape(e) && onClose?.()");
    expect(shortcuts).toContain("isDialogEscape(e) && close()");
    expect(settings).not.toContain('e.key === "Escape" && onClose');
    expect(shortcuts).not.toContain('e.key === "Escape" && close');
  });

  it("Escape in the Settings search clears it before it can close the dialog", () => {
    expect(settings).toContain("escapeClearsSearch(e, query)");
  });

  it("the '?' shortcut stands down while another modal is open", () => {
    expect(shortcuts).toContain("!isOpen && !isModalOccupied()");
  });
});

describe("Setup wizard surfaces failures (SO-2)", () => {
  const wizard = read("onboarding/SetupWizard.svelte");

  it("renders a single top-level phase-gated read-error strip covering explain, source, preflight, install, and done", () => {
    expect(wizard).toContain("const wizardLoadState = onboardingStore.wizardLoadState;");
    expect(wizard).toContain("retryWizardLoad($wizard.tool)");
    expect(wizard).toContain("explain: [\"status\", \"suite\"]");
    expect(wizard).toContain("source: [\"status\"]");
    expect(wizard).toContain("preflight: [\"ladder\"]");
    expect(wizard).toContain("install: [\"status\", \"suite\", \"ladder\"]");
    expect(wizard).toContain("done: [\"status\", \"config\"]");
    expect(wizard).toContain("{#if stepReadError}");
    expect(wizard.match(/@render readFailure\(\)/g)).toHaveLength(1);
  });

  it("gates install buttons, source checkout view, and preflight spinner on explicit load phases instead of null fallbacks", () => {
    expect(wizard).toContain('const statusReady = $derived($wizardLoadState.status.phase === "ready" && $status !== null);');
    expect(wizard).toContain('const ladderLoading = $derived($wizardLoadState.ladder.phase === "loading");');
    expect(wizard).toContain("disabled={$stackInstall.active || $installing !== null || !statusReady || !anyMissingInstallReady}");
    expect(wizard).toContain("disabled={$stackInstall.active || $installing !== null || !statusReady || !$status?.devmap.install_ready}");
    expect(wizard).toContain("disabled={$stackInstall.active || $installing !== null || !statusReady || !$status?.manvi.install_ready}");
    expect(wizard).not.toContain("install_ready ?? true");
    expect(wizard).not.toContain("($status ? !$status.devmap.install_ready : false)");
    expect(wizard).not.toContain("($status ? !$status.manvi.install_ready : false)");

    const sourceStep = wizard.slice(
      wizard.indexOf('$wizard.step === "source"}'),
      wizard.indexOf('$wizard.step === "preflight"}'),
    );
    expect(sourceStep).toContain("{#if !statusReady}");

    const preflightStep = wizard.slice(
      wizard.indexOf('$wizard.step === "preflight"}'),
      wizard.indexOf('$wizard.step === "install"}'),
    );
    expect(preflightStep).toContain("{#if preflightReady && $preflight}");
    expect(preflightStep).toContain("{:else if ladderLoading}");

    const doneStep = wizard.slice(wizard.indexOf("{:else}\n          {#if outcome"));
    expect(doneStep).toContain("{#if statusReady && $status}");
  });

  it("disables Install while any tool is installing, and Verify while it runs", () => {
    expect(wizard).toContain("disabled={$installing !== null ||");
    expect(wizard).toContain("disabled={$verifying}");
  });

  it("closes through finishSetup, which keeps the wizard open on failure", () => {
    expect(wizard).toContain("void finishSetup()");
    expect(wizard).not.toContain("markOnboardingComplete");
    expect(wizard).toContain("$actionError");
  });

  it("only says 'complete' for a passing verify", () => {
    expect(wizard).toContain('outcome === "passed"');
    expect(wizard).toContain("verify did not pass");
  });
});

describe("No native window.confirm in Settings panels (SO-12)", () => {
  // window.confirm answers null under WKWebView, so `!window.confirm(...)`
  // read as a refusal and the button silently did nothing.
  for (const name of ["ExternalToolsPanel.svelte", "AgentIntegrationPanel.svelte"]) {
    it(`${name} asks through the in-app dialog`, () => {
      expect(read(name)).not.toContain("window.confirm");
    });
  }

  it("uninstall goes through confirmAndUninstall and apply through askConfirm", () => {
    expect(read("ExternalToolsPanel.svelte")).toContain("confirmAndUninstall(tool)");
    expect(read("AgentIntegrationPanel.svelte")).toContain("await askConfirm(");
  });

  it("the Agents plugin copy names the integrations, uses <code> not backticks, and has a pending state", () => {
    const settings = read("SettingsModal.svelte");
    expect(settings).not.toContain("native Codex plugin package");
    // The host list is hard-coded in SettingsModal.svelte, not derived from the
    // plugin's manifests, so a host added or dropped in plugins/waylode has to be
    // added or dropped there by hand; this pin makes that edit visible.
    expect(settings).toMatch(/Claude Code, Codex, Cursor, Antigravity, and OpenCode/);
    // Binary names are shown in <code>, never in markdown backticks (they render
    // literally in Svelte markup). Both the current and the retired names count.
    expect(settings).not.toMatch(/`(gitpulse|waylode)-(mcp|hook)`/);
    expect(settings).toContain('<code class="font-mono">waylode-mcp</code>');
    expect(settings).toContain('<code class="font-mono">waylode-hook</code>');
    expect(settings).toContain("Reading plugin info…");
  });

  it("Reset Tips says it worked and forgets when Settings closes", () => {
    const settings = read("SettingsModal.svelte");
    // The button now lives in AppearanceSettings and is wired to resetTips by SettingsModal.
    expect(read("AppearanceSettings.svelte")).toContain("onclick={onResetTips}");
    expect(settings).toContain("onResetTips={resetTips}");
    expect(settings).toContain('tipsStatus = "Tips restored"');
    expect(settings).toMatch(/if \(!isOpen\) tipsStatus = ""/);
  });
});

describe("Launch at login row (SO-5)", () => {
  const settings = read("SettingsModal.svelte");

  it("is seeded as loading, not as an unreadable plugin", () => {
    expect(settings).toContain('$state<LaunchAtLogin>({ state: "loading" })');
    expect(settings).not.toContain("still reading");
  });

  it("renders from describeLaunchAtLogin and does not re-seed on open", () => {
    expect(settings).toContain("describeLaunchAtLogin(launchAtLogin)");
    expect(settings).toContain("disabled={launchRow.disabled}");
    expect(settings.match(/state: "loading"/g)).toHaveLength(1);
  });
});

describe("Run setup from Settings (SO-3)", () => {
  const settings = read("SettingsModal.svelte");
  const wizard = read("onboarding/SetupWizard.svelte");

  it("closes Settings before it asks for the wizard", () => {
    const body = /function runToolsSetup\(\) \{([\s\S]*?)\n  \}/.exec(settings)?.[1] ?? "";
    expect(body.indexOf("onClose?.()")).toBeGreaterThanOrEqual(0);
    expect(body.indexOf("onClose?.()")).toBeLessThan(body.indexOf("gitpulse:setup-tools"));
  });

  it("points the Run setup button at that function, not a bare dispatch", () => {
    expect(settings).toContain("onclick={runToolsSetup}");
    expect(settings).not.toMatch(/onclick=\{\(\) => window\.dispatchEvent\(new CustomEvent\("gitpulse:setup-tools"\)\)\}/);
  });

  it("stacks the wizard on the PROMPT layer, above the MODAL layer Settings uses", () => {
    expect(wizard).toContain("style=\"z-index: {LAYERS.PROMPT}\"");
    expect(wizard).not.toMatch(/\bz-50\b/);
  });
});
