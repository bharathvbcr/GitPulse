// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { render } from "svelte/server";
import SecretsSection from "./SecretsSection.svelte";
import { HEALTH_SECTION_IDS } from "../../health/sections";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "SecretsSection.svelte"), "utf8");
const panel = readFileSync(join(here, "..", "HealthPanel.svelte"), "utf8");

describe("SecretsSection", () => {
  it("invokes the secrets scan command and never asks for secret fields", () => {
    expect(source).toContain('invoke<unknown>("cmd_scan_secrets"');
    expect(source).toContain("parseSecretsReport");
    // Kingfisher's matched context is its `snippet` field. The section uses
    // Svelte's `{#snippet}` blocks (HealthSection takes its actions as one),
    // so the guard is on reading that field or key, not on the word.
    expect(source).not.toMatch(/\.snippet\b|\[["']snippet["']\]|\bsnippet:/);
    expect(source).not.toContain("fingerprint");
    // `.secret` as a field read; `secret_group` is the ordinal, not a value.
    expect(source).not.toMatch(/\.secret\b(?!_)/);
    expect(source).toContain("finding.path");
    expect(source).toContain("finding.line");
    expect(source).toContain("finding.rule_id");
  });

  it("routes every headline through the tested verdict owner", () => {
    // The clean/partial/failed wording lives in secrets/summary.ts, where it
    // is unit-tested; a sentence re-typed here would bypass those tests.
    expect(source).toContain("verdict(report)");
    expect(source).toContain("scanFailureCopy");
    expect(source).toContain('diagnostics.warn("secrets"');
    expect(source).toContain("redactDiagnosticText");
    expect(source).toContain("Copy secrets scan error");
    expect(source).not.toContain("No secrets reported");
    expect(source).not.toContain("This is not a clean result");
  });

  it("reveals through the contained repo-relative seam, never an absolute path", () => {
    expect(source).toContain("revealInFileManager(repo, path)");
    expect(source).not.toContain("plugin-opener");
  });

  it("joins a scan already running for the repository instead of starting another", () => {
    // Health renders this section from three branches, so a dependency scan
    // that finishes remounts it mid-scan. The in-flight map is module-level
    // for exactly that reason; a per-instance guard started a second
    // Kingfisher run.
    const module = source.slice(0, source.indexOf("</script>"));
    expect(module).toContain("<script module");
    // The join itself (runtime/autoScan.ts) is shared with Health's dependency
    // audit and unit-tested there; what is pinned here is that this section
    // keeps it at module scope.
    expect(module).toContain("const inflightScans = createScanJoin<SecretsReport>()");
    expect(source).toContain("inflightScans.has(path)");
  });

  it("starts an automatic scan only through the shared settle, and a click directly", () => {
    // The wait and the freshness rule live in runtime/autoScan.ts so Health's
    // dependency audit asks the same question. The mount effect must not call
    // scan() itself outside the join of a scan already running.
    expect(source).toContain("scheduleAutoScan({");
    expect(source).toContain("stillNeeded:");
    expect(source).toContain("onclick={() => scan(undefined, true, includeHistory)}");
    const effect = source.slice(source.indexOf("$effect(() => {"), source.indexOf("function recordFailure"));
    expect(effect.match(/scan\(path\)/g)).toHaveLength(2);
    expect(effect.indexOf("inflightScans.has(path)")).toBeLessThan(effect.indexOf("void scan(path)"));
    expect(effect).toContain("return () => {\n      stopPending();");
  });

  it("previews the findings table and keeps the cap disclosure", () => {
    expect(source).toContain("previewSlice(shownRows, expanded, LIST_PREVIEW_ROWS)");
    expect(source).toContain("keyedList(previewRows, findingKey)");
    expect(source).toContain("<ListPreviewToggle total={shownRows.length}");
    // The heading count is Kingfisher's, not the preview's.
    expect(source).toContain("total: report.findings_total");
  });

  it("names the engines and asks Kingfisher for a second opinion only on a click", () => {
    // An automatic scan sends no `secondOpinion` argument; the Rescan click
    // sends it, and there is no second button for the same thing.
    expect(source).toContain('invoke<unknown>("cmd_scan_secrets", {\n        repoPath,\n');
    expect(source).toContain("...(secondOpinion ? { secondOpinion: true } : {}),");
    expect(source).toContain("onclick={() => scan(undefined, true, includeHistory)}");
    expect(source).not.toContain("Deep scan with Kingfisher");
    expect(source).not.toContain("offersDeepScan");
    expect(source).toContain('data-testid="secrets-engine"');
    expect(source).toContain("{engineLabel(report)}");
    // A click never attaches itself to an automatic scan already running,
    // which never starts Kingfisher.
    expect(source).toContain("secondOpinion ? repoPath + SECOND_OPINION_KEY : repoPath");
    // The automatic scan is still the primary one.
    expect(source).toContain("run: () => void scan(path)");
  });

  it("reads commit history only for a click that asked for it", () => {
    expect(source).toContain("...(includeHistory ? { includeHistory: true } : {}),");
    // Its own join key, so it never attaches to a scan that reads none.
    expect(source).toContain("inflightScans.run(includeHistory ? key + HISTORY_KEY : key");
    // Off by default, and off again when the repository changes.
    expect(source).toContain("let includeHistory = $state(false);");
    const effect = source.slice(source.indexOf("$effect(() => {"), source.indexOf("function recordFailure"));
    expect(effect).toContain("includeHistory = false;");
    expect(render(SecretsSection).body).toContain('data-testid="secrets-include-history"');
    // A history row names a file in a commit, which there is no file to reveal for.
    expect(source).toContain('finding.location !== "outside" && finding.location !== "history"');
    // A value in the tree and in the commit that added it is two ungrouped rows,
    // so no count of distinct values is claimed.
    expect(source).toContain("{#if findings.length > 0 && !report.history_scanned}");
  });

  it("is a Health section, between the GitHub alerts and the issues", () => {
    expect(source).toContain('<HealthSection id="secrets"');
    const at = HEALTH_SECTION_IDS.indexOf("secrets");
    expect(HEALTH_SECTION_IDS[at - 1]).toBe("code-scanning");
    expect(HEALTH_SECTION_IDS[at + 1]).toBe("issues");
    // Rendered in the loading, failed and loaded states, after the GitHub
    // alerts in the two that have them.
    expect(panel.match(/\{@render secretsSection\(\)\}/g)).toHaveLength(3);
    expect(panel).toContain("{@render githubSections()}\n      {@render secretsSection()}");
    expect(panel).toContain("bind:report={secretsReport}");
    expect(panel).toContain("onagent={sendSecretsToAgent}");
  });

  it("renders without a repository, and offers no agent with no agent bar", () => {
    const { body } = render(SecretsSection);
    expect(body).toContain("Working-tree secrets");
    expect(body).toContain("No repository open");
    expect(body).not.toContain("Fix with agent");
  });
});
