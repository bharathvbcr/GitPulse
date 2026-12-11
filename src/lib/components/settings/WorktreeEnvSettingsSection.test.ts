import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorktreeEnvSettingsSection from "./WorktreeEnvSettingsSection.svelte";
import { worktreeSetupNotices } from "../../branches/types";

const sectionSource = readFileSync(
  resolve(import.meta.dirname, "WorktreeEnvSettingsSection.svelte"),
  "utf8",
);
const settingsModalSource = readFileSync(
  resolve(import.meta.dirname, "../SettingsModal.svelte"),
  "utf8",
);
const worktreesPanelSource = readFileSync(
  resolve(import.meta.dirname, "../WorktreesPanel.svelte"),
  "utf8",
);

describe("WorktreeEnvSettingsSection", () => {
  it("renders cleanly when no repository is open", () => {
    const { body } = render(WorktreeEnvSettingsSection);
    expect(body).toContain('data-testid="worktree-env-settings"');
    expect(body).toContain("Open a repository to configure its worktree lifecycle scripts");
  });

  it("wires all four sub-tabs, OS overrides, local override layer, and exact-file approval", () => {
    expect(sectionSource).toContain('id: "scripts", label: "Lifecycle Scripts"');
    expect(sectionSource).toContain('id: "actions", label: "Run Actions"');
    expect(sectionSource).toContain('id: "include", label: "Files to Copy"');
    expect(sectionSource).toContain('id: "ports", label: "Ports & Import"');

    // OS override selector covers Default + macOS / Linux / Windows via platformCopy
    expect(sectionSource).toContain('id: "default", label: "Default"');
    expect(sectionSource).toContain('id: "macos", label: osDisplayName("macos")');
    expect(sectionSource).toContain('id: "linux", label: osDisplayName("linux")');
    expect(sectionSource).toContain('id: "windows", label: osDisplayName("windows")');

    // Dual-layer save + exact-file approval
    expect(sectionSource).toContain('"cmd_save_worktree_hooks"');
    expect(sectionSource).toContain('"cmd_save_local_worktree_hooks"');
    expect(sectionSource).toContain('"cmd_approve_worktree_hooks"');
    expect(sectionSource).toContain("layer === \"local\"");
  });

  it("loads Conductor import and script detection as read-only drafts without auto-saving or auto-approving", () => {
    const detectFn = sectionSource.slice(
      sectionSource.indexOf("async function detectScripts"),
      sectionSource.indexOf("async function importConductor"),
    );
    const importFn = sectionSource.slice(
      sectionSource.indexOf("async function importConductor"),
      sectionSource.indexOf("</script>"),
    );

    expect(detectFn).toContain('"cmd_detect_worktree_scripts"');
    expect(detectFn).toContain("applyDraft");
    expect(detectFn).not.toContain("cmd_save_worktree_hooks");
    expect(detectFn).not.toContain("cmd_approve_worktree_hooks");

    expect(importFn).toContain('"cmd_import_conductor_hooks"');
    expect(importFn).toContain("applyDraft");
    expect(importFn).not.toContain("cmd_save_worktree_hooks");
    expect(importFn).not.toContain("cmd_approve_worktree_hooks");
  });

  it("edits .worktreeinclude with inline secret-copy warnings and never renders raw secret values", () => {
    expect(sectionSource).toContain('"cmd_read_worktree_include"');
    expect(sectionSource).toContain('"cmd_save_worktree_include"');
    expect(sectionSource).toContain('data-testid="worktree-include-warnings"');
    expect(sectionSource).toContain("warning.message");
    expect(sectionSource).toContain("warning.secret_hits");
    expect(sectionSource).toContain("{hit.path}:{hit.line} ({hit.rule})");
  });

  it("is lazy-loaded inside SettingsModal rather than statically imported", () => {
    expect(settingsModalSource).not.toMatch(
      /import\s+WorktreeEnvSettingsSection\s+from/,
    );
    expect(settingsModalSource).toContain(
      '() => import("./settings/WorktreeEnvSettingsSection.svelte")',
    );
  });

  it("wires Configure button, Run action button, and allocated port label in WorktreesPanel", () => {
    expect(worktreesPanelSource).toContain('data-testid="worktrees-configure-env"');
    expect(worktreesPanelSource).toContain('section: "worktree_env"');
    expect(worktreesPanelSource).toContain('data-testid="worktree-run-action"');
    expect(worktreesPanelSource).toContain('"cmd_run_worktree_action"');
    expect(worktreesPanelSource).toContain('data-testid="worktree-port-label"');
    expect(worktreesPanelSource).toContain("wt.port_start");
    expect(worktreesPanelSource).toContain("wt.port_end");
  });

  it("formats pre_remove hook notices and errors in worktreeSetupNotices", () => {
    expect(
      worktreeSetupNotices(
        {
          hook_error: "pre_remove failed",
          hook_notice: "not approved",
        },
        "remove",
      ),
    ).toEqual([
      "The worktree was removed, but its pre-remove hook did not finish: pre_remove failed",
      "not approved",
    ]);
  });
});
