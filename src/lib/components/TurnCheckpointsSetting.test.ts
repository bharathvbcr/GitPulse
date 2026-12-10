import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TurnCheckpointsSetting from "./TurnCheckpointsSetting.svelte";

const source = readFileSync(new URL("./TurnCheckpointsSetting.svelte", import.meta.url), "utf8");

describe("TurnCheckpointsSetting", () => {
  it("compiles cleanly with zero Svelte warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "TurnCheckpointsSetting.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("renders an opt-in switch off by default with refs/gitpulse/turns/ note", () => {
    const { body } = render(TurnCheckpointsSetting, { props: { active: false } });
    expect(body).toContain("Record agent turn checkpoints");
    expect(body).toContain('role="switch"');
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("refs/gitpulse/turns/");
    expect(body).toContain('data-testid="turn-checkpoints-note"');
  });

  it("delegates persistence to getTurnCheckpointSettings and saveTurnCheckpointSettings", () => {
    expect(source).toContain("getTurnCheckpointSettings");
    expect(source).toContain("saveTurnCheckpointSettings");
  });
});
