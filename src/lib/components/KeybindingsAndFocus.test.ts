// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import LeaderHud from "./LeaderHud.svelte";
import KeybindingsSettings from "./KeybindingsSettings.svelte";
import ViewBar from "./ViewBar.svelte";
import { keymapStore } from "../stores/keymapStore";
import { focusModeStore } from "../stores/focusModeStore";

const here = dirname(fileURLToPath(import.meta.url));
const appSource = readFileSync(join(here, "..", "..", "App.svelte"), "utf8");

describe("LeaderHud, KeybindingsSettings, and Focus Mode", () => {
  it("renders LeaderHud when leader mode is active", () => {
    keymapStore.setLeaderKey("Ctrl+Space");
    keymapStore.enterLeader();
    const { body } = render(LeaderHud);
    expect(body).toContain('data-testid="leader-hud"');
    expect(body).toContain("Leader");
    expect(body).toContain("Toggle Agent Focus");
    keymapStore.exitLeader();
  });

  it("renders KeybindingsSettings editor and config export/import controls", () => {
    const { body } = render(KeybindingsSettings, {
      props: { mode: "all" },
    });
    expect(body).toContain("Keybindings &amp; Leader HUD");
    expect(body).toContain("Vim Triage");
    expect(body).toContain("Dotfiles Config Export / Import");
    expect(body).toContain('data-testid="config-export-copy"');
    expect(body).toContain('data-testid="config-import-apply"');
  });

  it("renders Agent Focus toggle in ViewBar and wires LeaderHud + focusModeStore in App", () => {
    const { body } = render(ViewBar, { props: { conflictedCount: 0 } });
    expect(body).toContain('data-testid="agent-focus-toggle"');
    expect(appSource).toContain("<LeaderHud />");
    expect(appSource).toContain("focusModeStore.toggle()");
    focusModeStore.exit();
  });

  it("wires all cataloged actions, unbind guard, and surface keymap dispatch in App, DiffViewer, CodeViewer, WorktreesPanel, and MaviApproval", () => {
    // 1. App.svelte handles agent.next/prev, worktree review, mavi.approve/deny, diff/code actions & unbind
    expect(appSource).toContain('case "agent.next":');
    expect(appSource).toContain('case "agent.prev":');
    expect(appSource).toContain("stepMaviThreadKey(");
    expect(appSource).toContain('case "worktree.next_review":');
    expect(appSource).toContain('case "mavi.approve":');
    expect(appSource).toContain('case "diff.next_hunk":');
    expect(appSource).toContain('case "code.goto_definition":');
    expect(appSource).toContain("dispatchKeymapSurfaceAction(action)");
    expect(appSource).toContain('if (keymapHit?.kind === "unbound")');
    expect(appSource).toContain("e.stopImmediatePropagation()");

    // 2. DiffViewer consults keymapStore (Vim Triage j/k hunk stepping, rebinds, unbinds, leader guard)
    const diffSource = readFileSync(join(here, "DiffViewer.svelte"), "utf8");
    expect(diffSource).toContain("keymapStore.resolve(event, \"diff\"");
    expect(diffSource).toContain("keymapStore.resolveSequence(bracketPrefix, event, \"diff\")");
    expect(diffSource).toContain('case "diff.next_hunk":');
    expect(diffSource).toContain('case "diff.prev_hunk":');
    expect(diffSource).toContain("keymapStore.getState().leaderActive");
    expect(diffSource).toContain("KEYMAP_ACTION_EVENT");

    // 3. CodeViewer guards leaderActive, resolves view:code keymap & sequences, and handles KEYMAP_ACTION_EVENT
    const codeSource = readFileSync(join(here, "files", "CodeViewer.svelte"), "utf8");
    expect(codeSource).toContain("if (keymapStore.getState().leaderActive)");
    expect(codeSource).toContain('keymapStore.resolve(e, "view:code"');
    expect(codeSource).toContain('keymapStore.resolveSequence("g", e, "view:code")');
    expect(codeSource).toContain("KEYMAP_ACTION_EVENT");

    // 4. WorktreesPanel and MaviApproval consume dispatched surface keymap actions
    const worktreesSource = readFileSync(join(here, "WorktreesPanel.svelte"), "utf8");
    const maviApprovalSource = readFileSync(join(here, "mavi", "MaviApproval.svelte"), "utf8");
    expect(worktreesSource).toContain("KEYMAP_ACTION_EVENT");
    expect(maviApprovalSource).toContain("KEYMAP_ACTION_EVENT");
  });

  it("hides empty scope tabs in KeybindingsSettings on Default preset and shows Git Keyboard preset", () => {
    keymapStore.resetToDefaults();
    const { body } = render(KeybindingsSettings, {
      props: { mode: "all" },
    });
    expect(body).toContain("Git Keyboard");
    // Default preset has bindings in global, diff, and leader — not empty terminal/tasks
    expect(body).toContain('data-testid="keybindings-scope-global"');
    expect(body).toContain('data-testid="keybindings-scope-diff"');
    expect(body).toContain('data-testid="keybindings-scope-leader"');
    expect(body).not.toContain('data-testid="keybindings-scope-terminal"');
    expect(body).not.toContain('data-testid="keybindings-scope-tasks"');

    // Adding a terminal-scoped binding makes the Terminal tab appear dynamically
    keymapStore.rebindAction("terminal", "terminal.dock", "Ctrl+Shift+`");
    const { body: withTerminal } = render(KeybindingsSettings, {
      props: { mode: "all" },
    });
    expect(withTerminal).toContain('data-testid="keybindings-scope-terminal"');
    keymapStore.resetToDefaults();
  });

  it("removes APP_KEYMAP_ACTIONS skip list from App.svelte and wires Git workflow actions safely", () => {
    expect(appSource).not.toContain("APP_KEYMAP_ACTIONS");
    expect(appSource).toContain('case "git.quick_commit":');
    expect(appSource).toContain('case "git.discard_changes":');
    expect(appSource).toContain('case "git.fetch":');
    expect(appSource).toContain('case "git.pull":');
    expect(appSource).toContain('case "git.push":');
    expect(appSource).toContain('case "git.stash_save":');
    expect(appSource).toContain('case "git.stash_pop":');
    expect(appSource).toContain('case "git.create_branch":');
    expect(appSource).toContain('case "git.checkout_branch":');
    expect(appSource).toContain('case "git.graph_next":');
    expect(appSource).toContain('case "git.graph_prev":');

    const diffSource = readFileSync(join(here, "DiffViewer.svelte"), "utf8");
    expect(diffSource).toContain('case "git.stage_file":');
    expect(diffSource).toContain('case "git.unstage_file":');
    expect(diffSource).toContain('case "git.stage_hunk":');
    expect(diffSource).toContain('case "git.unstage_hunk":');
    expect(diffSource).toContain('case "git.discard_changes":');
    expect(diffSource).toContain("askConfirm(");

    const shortcutsSource = readFileSync(join(here, "ShortcutsModal.svelte"), "utf8");
    expect(shortcutsSource).toContain("UNIFIED_ACTION_CATALOG");
    expect(shortcutsSource).toContain("keymapStore.resolveGlobal");

    // Inline working-tree guard, MutationOutcome reporting, and awaited lazy palette open
    expect(appSource).toContain('$repoStore.selectionKind === "file"');
    expect(appSource).toContain("$repoStore.statuses.some((s) => s.path === filePath)");
    expect(appSource).toContain("reportFailure(outcome, what)");
    expect(appSource).toContain("runGitShortcutMutation(repoStore.stageFile(");
    expect(appSource).toContain("runGitShortcutMutation(repoStore.unstageFile(");
    expect(appSource).toContain("runGitShortcutMutation(\n                  repoStore.discardChanges(");
    expect(appSource).toContain("runGitShortcutMutation(repoStore.fetch()");
    expect(appSource).toContain("runGitShortcutMutation(repoStore.pull()");
    expect(appSource).toContain("runGitShortcutMutation(repoStore.push()");
    expect(appSource).toContain("runGitShortcutMutation(repoStore.stashSave()");
    expect(appSource).toContain("runGitShortcutMutation(repoStore.stashPop()");
    expect(appSource).toContain("runGitShortcutMutation(\n                repoStore.createBranch(");
    expect(appSource).toContain("await loadCommandPalette();");
    expect(appSource).toContain('openCommandPaletteWithQuery("@")');

    // DiffViewer consumes blocked working-tree file actions instead of falling through to App.svelte
    const diffKeyActionStart = diffSource.indexOf("function runDiffKeyAction(");
    const diffKeyActionEnd = diffSource.indexOf('case "code.goto_definition":', diffKeyActionStart);
    expect(diffKeyActionStart).toBeGreaterThan(-1);
    expect(diffKeyActionEnd).toBeGreaterThan(diffKeyActionStart);
    const diffKeyActionBody = diffSource.slice(diffKeyActionStart, diffKeyActionEnd);
    const stageDiffCase = diffKeyActionBody.slice(
      diffKeyActionBody.indexOf('case "git.stage_file":'),
      diffKeyActionBody.indexOf('case "git.unstage_file":'),
    );
    const unstageDiffCase = diffKeyActionBody.slice(
      diffKeyActionBody.indexOf('case "git.unstage_file":'),
      diffKeyActionBody.indexOf('case "git.stage_hunk":'),
    );
    const discardDiffCase = diffKeyActionBody.slice(
      diffKeyActionBody.indexOf('case "git.discard_changes":'),
    );
    expect(stageDiffCase).toContain("if (stagingBlocked) return true;");
    expect(unstageDiffCase).toContain("if (stagingBlocked) return true;");
    expect(discardDiffCase).toContain("if (stagingBlocked) return true;");
  });
});
