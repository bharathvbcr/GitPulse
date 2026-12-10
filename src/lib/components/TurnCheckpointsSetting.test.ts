import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TurnCheckpointsSetting from "./TurnCheckpointsSetting.svelte";
import { SETTINGS_CATALOG, matchSettings } from "../ui/settingsCatalog";

const here = dirname(fileURLToPath(import.meta.url));
const modalSource = readFileSync(join(here, "SettingsModal.svelte"), "utf8");
const settingSource = readFileSync(join(here, "TurnCheckpointsSetting.svelte"), "utf8");

describe("TurnCheckpointsSetting", () => {
  it("is registered in SETTINGS_CATALOG under agents and mounted in SettingsModal", () => {
    const entry = SETTINGS_CATALOG.find((item) => item.id === "turn-checkpoints");
    expect(entry?.section).toBe("agents");
    expect(entry?.label).toBe("Record agent turn checkpoints");
    expect(matchSettings("turn checkpoint").settings).toContain("turn-checkpoints");
    expect(matchSettings("rewind").settings).toContain("turn-checkpoints");
    expect(modalSource).toMatch(/data-setting="turn-checkpoints"[^>]*>\s*<TurnCheckpointsSetting/);
  });

  it("renders the SettingToggle label and description", () => {
    const { body } = render(TurnCheckpointsSetting, { props: { active: false } });
    expect(body).toContain("Record agent turn checkpoints");
    expect(body).toContain(
      "Capture a worktree snapshot after each agent turn so you can inspect diffs and restore earlier states.",
    );
    expect(body).toContain('role="switch"');
  });

  it("reads and persists turn checkpoint settings via IPC wrappers", () => {
    expect(settingSource).toContain("getTurnCheckpointSettings");
    expect(settingSource).toContain("saveTurnCheckpointSettings");
    expect(settingSource).toContain("disabled={busy || loading}");
  });
});
