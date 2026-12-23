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

  // The hook asks about a declared claim whichever guard is chosen
  // (`cross_worktree_claim_guard_enforces_live_claims…` in hooks/mod.rs), with
  // two exceptions: `declared_claim_escalates_to_ask_and_disjoint_symbols…` and
  // `bypassPermissions`.
  it("says when a declared claim is asked about although the guard is off", () => {
    const { body } = render(ClaimGuardSettings, { props: { active: false } });
    const words = body.split(/<[^>]*>/).join("").replace(/\s+/g, " ");
    expect(words).toContain(
      "Off does neither. A file that an agent in another worktree has declared as its own is asked about even then, unless both have named the symbols they change and these differ, or your agent runs without permission prompts.",
    );
    expect(body).not.toContain("without prompting");
  });
});
