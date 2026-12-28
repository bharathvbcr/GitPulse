import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TurnCheckpointsSetting from "./TurnCheckpointsSetting.svelte";

const source = readFileSync(new URL("./TurnCheckpointsSetting.svelte", import.meta.url), "utf8");

describe("TurnCheckpointsSetting", () => {
  it("compiles cleanly without Svelte warnings and uses SettingToggle", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "TurnCheckpointsSetting.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("SettingToggle");
    expect(source).toContain("getTurnCheckpointSettings");
    expect(source).toContain("saveTurnCheckpointSettings");
    // The platform notes' wording is owned by src/lib/ui/platformCopy.ts.
    expect(source).toContain("TURN_CHECKPOINT_AVAILABILITY");
  });

  it("renders off-by-default toggle with turn checkpoint description", () => {
    const { body } = render(TurnCheckpointsSetting, { props: { active: false } });
    expect(body).toContain("Capture agent turn checkpoints");
    expect(body).toContain('role="switch"');
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("refs/gitpulse/turns/");
  });

  it("can be turned on off macOS, and offers Manvi threads only while it is on", () => {
    const switches = (enabled: boolean, mavi: boolean) => {
      const initial = { enabled, supported: true, direct: true, mavi };
      const { body } = render(TurnCheckpointsSetting, { props: { active: false, initial } });
      expect(body).toContain("the agent's hook writes the checkpoint itself");
      return [...body.matchAll(/<button[^>]*role="switch"[^>]*>/g)].map(([tag]) => ({
        on: tag.includes('aria-checked="true"'),
        disabled: /\sdisabled(=""|\s|>)/.test(tag),
      }));
    };
    expect(switches(false, true)).toEqual([
      { on: false, disabled: false },
      { on: false, disabled: true },
    ]);
    expect(switches(true, false)).toEqual([
      { on: true, disabled: false },
      { on: false, disabled: false },
    ]);
    expect(switches(true, true)[1].on).toBe(true);
  });
});
