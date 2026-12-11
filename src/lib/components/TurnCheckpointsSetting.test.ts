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
  });

  it("renders the turn checkpoints toggle off by default", () => {
    const { body } = render(TurnCheckpointsSetting, { props: { active: false } });
    expect(body).toContain("Capture turn checkpoints");
    expect(body).toContain("refs/gitpulse/turns/");
    expect(body).toContain('aria-checked="false"');
  });
});
