import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";

const here = dirname(fileURLToPath(import.meta.url));
const suite = readFileSync(join(here, "DevcouncilSuitePanel.svelte"), "utf8");
const hub = readFileSync(join(here, "AgentSetupHub.svelte"), "utf8");
const settings = readFileSync(join(here, "SettingsModal.svelte"), "utf8");
const externalTools = readFileSync(join(here, "ExternalToolsPanel.svelte"), "utf8");

describe("DevcouncilSuitePanel", () => {
  it("compiles", () => {
    const result = compile(suite, {
      filename: "DevcouncilSuitePanel.svelte",
      generate: "server",
    });
    expect(result.js.code.length).toBeGreaterThan(0);
  });

  it("delegates every worded judgement to the tested owner", () => {
    // The point of the extraction: no `not reported` / `missing` / `nothing to
    // report` string may be assembled in markup, where it cannot be tested and
    // would drift from `devcouncilSuite.ts`.
    for (const helper of ["versionText", "missingSummary", "healthSummary", "presetSummary", "needLabel"]) {
      expect(suite).toContain(helper);
    }
    expect(suite).not.toMatch(/version not reported/);
    expect(suite).not.toMatch(/components are missing/);
  });

  it("probes when its section is shown, not only when Settings mounts", () => {
    // Settings mounts once on whichever section was last open, so an
    // onMount-only probe left this panel saying "Probing installed
    // components…" forever for anyone who did not happen to land here first.
    expect(suite).toContain("$effect");
    // The word survives in the comment explaining the defect; what must not
    // survive is the import and the call.
    expect(suite).not.toMatch(/import\s*\{[^}]*\bonMount\b/);
    expect(suite).not.toMatch(/\bonMount\s*\(/);
  });

  it("branches on the health summary's kind rather than an empty warning list", () => {
    expect(suite).toContain('health?.kind === "unchecked"');
    expect(suite).toContain('health?.kind === "clean"');
    // An `warnings.length === 0` branch here would be the bug the summary
    // exists to prevent: unchecked rendering as clean.
    expect(suite).not.toContain("report.warnings.length === 0");
  });
});

describe("AgentSetupHub", () => {
  it("compiles", () => {
    const result = compile(hub, {
      filename: "AgentSetupHub.svelte",
      generate: "server",
    });
    expect(result.js.code.length).toBeGreaterThan(0);
  });

  it("previews before it applies via askConfirm", () => {
    expect(hub).toContain("scanAgentHub");
    expect(hub).toContain("reconcileAgentHub");
    expect(hub).toContain("buildGroupedConfirmText");
    expect(hub).toContain("askConfirm(");
    expect(hub).not.toContain("window.confirm");
  });

  it("keys rows on the canonical agent id", () => {
    expect(hub).toContain("{#each scan.agents as row (row.id)}");
  });
});

describe("Settings → Agents", () => {
  it("mounts AgentSetupHub beside the managed-tool installer", () => {
    // The installer reconnects Manvi after a Manvi install, as the retired
    // Policy pane's compact copy of it did.
    expect(settings).toMatch(/<ExternalToolsPanel onInstalled=\{\(tool\) => \{ if \(tool === "manvi"\) void harnessStore\.reconnect\(\); \}\} \/>/);
    expect(settings).toContain("<DevcouncilSuitePanel");
    expect(settings).toContain("<AgentSetupHub");
  });

  it("scopes both panels to the agents section so they do not probe on every open", () => {
    // Probing spawns child processes; doing it because Settings opened on the
    // Appearance tab would cost a user who never looks at this section.
    const mount = settings.slice(settings.indexOf("<DevcouncilSuitePanel"));
    expect(mount).toContain('activeSection === "agents"');
  });

  it("displays Manvi's BrandMark on the manvi CLI row", () => {
    expect(externalTools).toContain('import BrandMark from "./BrandMark.svelte"');
    expect(externalTools).toMatch(/\{#if row\.tool === "manvi"\}\s*<BrandMark mark="manvi"/);
  });
});
