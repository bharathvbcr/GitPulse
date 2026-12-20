import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import ClaimGuardSettings from "./ClaimGuardSettings.svelte";

const source = readFileSync(new URL("./ClaimGuardSettings.svelte", import.meta.url), "utf8");

describe("ClaimGuardSettings", () => {
  it("compiles cleanly without Svelte warnings and uses SettingSegment", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "ClaimGuardSettings.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("SettingSegment");
    expect(source).toContain("getClaimGuardSettings");
    expect(source).toContain("saveClaimGuardSettings");
  });

  it("renders both claim guard segments with Off, Ask (default selected), and Enforce", () => {
    const { body } = render(ClaimGuardSettings, { props: { active: false } });
    expect(body).toContain("Shared worktree claim guard");
    expect(body).toContain('aria-label="Shared worktree claim guard"');
    expect(body).toContain("Cross-worktree claim guard");
    expect(body).toContain('aria-label="Cross-worktree claim guard"');
    expect(body).toContain(">Off<");
    expect(body).toContain(">Ask<");
    expect(body).toContain(">Enforce<");
    const pressed = [...body.matchAll(/aria-pressed="true"[^>]*>\s*([^<]*?)\s*</g)].map(
      (match) => match[1],
    );
    expect(pressed).toEqual(["Ask", "Ask"]);
  });
});
