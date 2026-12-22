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

  // The hook asks about a declared claim in every mode
  // (`cross_worktree_claim_guard_enforces_live_claims…` in hooks/mod.rs), so the
  // Off choice must not promise an edit without a prompt.
  it("says that a declared claim still asks when the guard is off", () => {
    const { body } = render(ClaimGuardSettings, { props: { active: false } });
    expect(body.replace(/<[^>]*>/g, "").replace(/\s+/g, " ")).toContain(
      "Off does neither. Whatever is chosen, Waylode still asks before an edit to a file that an agent in another worktree has declared as its own.",
    );
    expect(body).not.toContain("without prompting");
  });
});
