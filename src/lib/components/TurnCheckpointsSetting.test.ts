import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TurnCheckpointsSetting from "./TurnCheckpointsSetting.svelte";
import { turnCheckpointCaptureAvailability } from "../ui/platformCopy";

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
    // The platform note's wording is owned by src/lib/ui/platformCopy.ts.
    expect(source).toContain("turnCheckpointCaptureAvailability");
    expect(turnCheckpointCaptureAvailability("linux")).toContain("macOS only");
  });

  it("renders off-by-default toggle with turn checkpoint description", () => {
    const { body } = render(TurnCheckpointsSetting, { props: { active: false } });
    expect(body).toContain("Capture agent turn checkpoints");
    expect(body).toContain('role="switch"');
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("refs/gitpulse/turns/");
  });
});
