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
    // Default preset has bindings in global, diff, tasks, view:* scopes, and leader — not empty terminal
    expect(body).toContain('data-testid="keybindings-scope-global"');
    expect(body).toContain('data-testid="keybindings-scope-diff"');
    expect(body).toContain('data-testid="keybindings-scope-tasks"');
    expect(body).toContain('data-testid="keybindings-scope-view:code"');
    expect(body).toContain('data-testid="keybindings-scope-leader"');
    expect(body).not.toContain('data-testid="keybindings-scope-terminal"');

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
    expect(appSource).toContain("dispatchGitShortcutAction(action, fromLeader, { openCommandPalette })");
    expect(appSource).toContain('case "git.graph_next":');
    expect(appSource).toContain('case "git.graph_prev":');
    expect(appSource).toContain("readPaletteInitialQueryFromEvent(event)");
    expect(appSource).not.toContain('window.dispatchEvent(new CustomEvent("gitpulse:palette", { detail: { initialQuery: "@" } }))');

    const gitShortcutSource = readFileSync(join(here, "..", "keyboard", "gitShortcutActions.ts"), "utf8");
    expect(gitShortcutSource).toContain('case "git.quick_commit":');
    expect(gitShortcutSource).toContain('case "git.discard_changes":');
    expect(gitShortcutSource).toContain('case "git.fetch":');
    expect(gitShortcutSource).toContain('case "git.pull":');
    expect(gitShortcutSource).toContain('case "git.push":');
    expect(gitShortcutSource).toContain('case "git.stash_save":');
    expect(gitShortcutSource).toContain('case "git.stash_pop":');
    expect(gitShortcutSource).toContain('case "git.create_branch":');
    expect(gitShortcutSource).toContain('case "git.checkout_branch":');
    expect(gitShortcutSource).toContain("runGitShortcutMutation(");
    expect(gitShortcutSource).toContain('deps.openCommandPalette("@")');

    const diffSource = readFileSync(join(here, "DiffViewer.svelte"), "utf8");
    expect(diffSource).toContain('case "git.stage_file":');
    expect(diffSource).toContain('case "git.unstage_file":');
    expect(diffSource).toContain('case "git.stage_hunk":');
    expect(diffSource).toContain('case "git.unstage_hunk":');
    expect(diffSource).toContain('case "git.discard_changes":');
    expect(diffSource).toContain("if (isStaged || stagingBlocked) return true;");
    expect(diffSource).toContain("if (!isStaged || stagingBlocked) return true;");
    expect(diffSource).toContain("if (stagingBlocked) return true;");
    expect(diffSource).toContain("await runFileDiscard({ store: repoStore, ask: askConfirm,");

    const shortcutsSource = readFileSync(join(here, "ShortcutsModal.svelte"), "utf8");
    expect(shortcutsSource).toContain("UNIFIED_ACTION_CATALOG");
    expect(shortcutsSource).toContain("keymapStore.resolveGlobal");
  });
});
