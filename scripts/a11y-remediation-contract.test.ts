// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { lintSource } from "./design-lint.mjs";

const REPO_ROOT = path.resolve(fileURLToPath(new URL("..", import.meta.url)));

function readComponent(relPath: string): string {
  return readFileSync(path.join(REPO_ROOT, relPath), "utf8");
}

function a11yViolations(relPath: string, source: string) {
  return lintSource(relPath, source).filter((v) => v.rule === 21 || v.rule === 22 || v.rule === 23);
}

describe("accessibility remediation contract (rules 21-23)", () => {
  it("PulseHotspotMap.svelte makes clickable hotspot rows keyboard-accessible", () => {
    const rel = "src/lib/components/pulse/PulseHotspotMap.svelte";
    const src = readComponent(rel);
    expect(a11yViolations(rel, src)).toEqual([]);
    expect(src).toContain('tabindex="0"');
    expect(src).toContain("onkeydown=");
    expect(src).toContain('event.key === "Enter"');
    expect(src).toContain('event.key === " "');
    expect(src).toContain("event.preventDefault()");

    // Verify rule 22 catches a regression if tabindex and onkeydown are removed.
    const unfixed = src.replace(/\s*tabindex="0"/, "").replace(/\s*onkeydown=\{[^}]+\}/, "");
    expect(a11yViolations(rel, unfixed).some((v) => v.rule === 22)).toBe(true);
  });

  it("GitHubPanel.svelte sets dynamic alert/status role on its action notice", () => {
    const rel = "src/lib/components/GitHubPanel.svelte";
    const src = readComponent(rel);
    expect(a11yViolations(rel, src)).toEqual([]);
    expect(src).toContain('role={actionError ? "alert" : "status"}');

    const unfixed = src.replace('role={actionError ? "alert" : "status"}', "");
    expect(a11yViolations(rel, unfixed).some((v) => v.rule === 23)).toBe(true);
  });

  it("CommitComposer.svelte marks toast-announced error banner with aria-live=\"off\" instead of role=\"alert\"", () => {
    const rel = "src/lib/components/CommitComposer.svelte";
    const src = readComponent(rel);
    expect(a11yViolations(rel, src)).toEqual([]);
    expect(src).toContain('aria-live="off"');

    const unfixed = src.replace('aria-live="off"', "");
    expect(a11yViolations(rel, unfixed).some((v) => v.rule === 23)).toBe(true);
  });

  it("remediated icon-only and symbol-only buttons have aria-label and fail rule 21 if stripped", () => {
    const targets: Array<{ rel: string; label: string }> = [
      { rel: "src/lib/components/CloneModal.svelte", label: 'aria-label="Choose directory"' },
      { rel: "src/lib/components/DiffFileRail.svelte", label: 'aria-label="Flat list view"' },
      { rel: "src/lib/components/DiffFileRail.svelte", label: 'aria-label="Directory tree view"' },
      { rel: "src/lib/components/SettingsModal.svelte", label: 'aria-label="Peek workspace and wallpaper behind Settings"' },
      { rel: "src/lib/components/TerminalPanel.svelte", label: 'aria-label="Saved split-pane layout recipes"' },
      { rel: "src/lib/components/files/CodeViewer.svelte", label: 'aria-label="Word wrap (edit mode)"' },
      { rel: "src/lib/components/files/CodeViewer.svelte", label: 'aria-label="Show whitespace"' },
      { rel: "src/lib/components/files/CodeViewer.svelte", label: 'aria-label="Zoom out"' },
      { rel: "src/lib/components/files/CodeViewer.svelte", label: 'aria-label="Zoom in"' },
      { rel: "src/lib/components/settings/ModsSettingsSection.svelte", label: 'aria-label="Uninstall {mod.manifest.name}"' },
    ];

    for (const { rel, label } of targets) {
      const src = readComponent(rel);
      expect(a11yViolations(rel, src), rel).toEqual([]);
      expect(src, `${rel} should include ${label}`).toContain(label);

      const unfixed = src.replace(label, "");
      expect(a11yViolations(rel, unfixed).some((v) => v.rule === 21), `removing ${label} in ${rel} should trigger rule 21`).toBe(true);
    }
  });

  it("remediated inline error banners announce via role=\"alert\" and fail rule 23 if stripped", () => {
    const targets = [
      "src/lib/components/CloneModal.svelte",
      "src/lib/components/FirebasePanel.svelte",
      "src/lib/components/RepoPanel.svelte",
      "src/lib/components/WorktreesPanel.svelte",
      "src/lib/components/github/PullRequestDetail.svelte",
      "src/lib/components/health/HostLoadLeases.svelte",
      "src/lib/components/mavi/MaviNewThread.svelte",
      "src/lib/components/settings/ModsSettingsSection.svelte",
    ];

    for (const rel of targets) {
      const src = readComponent(rel);
      expect(a11yViolations(rel, src), rel).toEqual([]);
      expect(src, `${rel} should include role="alert"`).toContain('role="alert"');

      const unfixed = src.replaceAll('role="alert"', "");
      expect(a11yViolations(rel, unfixed).some((v) => v.rule === 23), `removing role="alert" in ${rel} should trigger rule 23`).toBe(true);
    }
  });
});
