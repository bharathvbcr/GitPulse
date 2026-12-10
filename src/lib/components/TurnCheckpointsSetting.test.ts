import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const invoke = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../platform", () => ({ isTauri: () => true }));

const {
  loadTurnCheckpointSettings,
  resetTurnCheckpointsStoreForTests,
  setTurnCheckpointsEnabled,
} = await import("../stores/turnCheckpointsStore");
const { default: TurnCheckpointsSetting } = await import("./TurnCheckpointsSetting.svelte");

const source = readFileSync(new URL("./TurnCheckpointsSetting.svelte", import.meta.url), "utf8");

beforeEach(() => {
  invoke.mockReset();
  resetTurnCheckpointsStoreForTests();
});

describe("TurnCheckpointsSetting", () => {
  it("compiles cleanly without Svelte warnings and uses SettingToggle", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "TurnCheckpointsSetting.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("SettingToggle");
  });

  it("renders off by default with clear opt-in description", () => {
    const { body } = render(TurnCheckpointsSetting, { props: { active: false } });
    expect(body).toContain("Turn checkpoints");
    expect(body).toContain('role="switch"');
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("Off by default");
  });

  it("reflects loaded and saved enabled state from turnCheckpointsStore", async () => {
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_turn_checkpoint_settings") return { enabled: true };
      if (cmd === "cmd_turn_checkpoint_settings_save") {
        return { enabled: (args?.settings as { enabled: boolean })?.enabled ?? false };
      }
      return undefined;
    });

    await loadTurnCheckpointSettings();
    const loaded = render(TurnCheckpointsSetting, { props: { active: false } }).body;
    expect(loaded).toContain('aria-checked="true"');

    await setTurnCheckpointsEnabled(false);
    const saved = render(TurnCheckpointsSetting, { props: { active: false } }).body;
    expect(saved).toContain('aria-checked="false"');
  });
});
