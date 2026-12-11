import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import LeaderHud from "./LeaderHud.svelte";
import KeybindingsSettings from "./KeybindingsSettings.svelte";
import ProfilesSettingsSection from "./settings/ProfilesSettingsSection.svelte";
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

  it("renders KeybindingsSettings in editor mode without duplicate export/import controls", () => {
    const { body } = render(KeybindingsSettings, {
      props: { mode: "editor" },
    });
    expect(body).toContain("Keybindings &amp; Leader HUD");
    expect(body).toContain("Vim Triage");
    expect(body).not.toContain("Dotfiles Config Export / Import");
    expect(body).not.toContain('data-testid="config-export-copy"');
  });

  it("renders unified workspace export and import controls in ProfilesSettingsSection", () => {
    const { body } = render(ProfilesSettingsSection, {
      props: { part: "portable" },
    });
    expect(body).toContain("Portable Workspace Export &amp; Import");
    expect(body).toContain('data-testid="workspace-export-generate"');
    expect(body).toContain('data-testid="workspace-export-copy"');
    expect(body).toContain('data-testid="workspace-export-download"');
    expect(body).toContain('data-testid="tools-export-generate"');
    expect(body).toContain('data-testid="workspace-import-apply"');
    expect(body).toContain('data-testid="workspace-import-file"');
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
});
