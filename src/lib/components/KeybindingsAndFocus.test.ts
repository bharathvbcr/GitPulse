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
});
