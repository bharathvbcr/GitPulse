// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { BestOfNCandidateSpec, BestOfNProvider } from "./client";
import { raceConsentText } from "./raceConsent";

const specs = (...providers: BestOfNProvider[]): BestOfNCandidateSpec[] =>
  providers.map((provider, i) => ({ label: `L${i}`, provider, model: null }));

describe("raceConsentText", () => {
  it("says how many agents start, with which programs, and that they do not ask", () => {
    const text = raceConsentText(specs("claude", "codex", "claude"));
    expect(text).toContain("This starts 3 agents at once: 2 × Claude Code and 1 × Codex.");
    expect(text).toContain("They work without asking you for permission before each step.");
    expect(text).toContain("Claude Code does what your settings already allow and refuses the rest");
    expect(text).toContain("Claude Code may also edit files in its own worktree without asking.");
    expect(text).toContain("Your own deny rules still apply.");
    expect(text).toContain("Codex edits files and runs commands in its worktree");
    expect(text).toContain("Applies to this race only.");
  });

  it("names only the programs that start", () => {
    expect(raceConsentText(specs("claude", "claude"))).toContain("2 agents at once: 2 × Claude Code.");
    expect(raceConsentText(specs("claude", "claude"))).not.toContain("Codex");
    // The command gate covers Claude Code only.
    expect(raceConsentText(specs("codex", "codex"))).not.toMatch(/Claude|command gate|deny rules/);
  });

  it("matches how the app starts them", () => {
    const rust = (path: string) => readFileSync(`src-tauri/src/${path}`, "utf8");
    expect(rust("mavi/mod.rs")).toMatch(/fn for_best_of_n\([\s\S]*?mode: "preapproved"\.to_owned\(\)/);
    expect(rust("mavi/mod.rs")).toMatch(/fn for_best_of_n\([\s\S]*?let worktree_edits = edit_refusal\(/);
    const args = rust("engine/lane_hooks.rs").match(/WORKTREE_EDIT_ARGS: \[&str; 11\] = \[([^\]]*)\];/)?.[1];
    expect([...(args ?? "").matchAll(/"([^"]+)"/g)].map((m) => m[1])).toEqual([
      "--allowedTools",
      "Edit(/**)",
      "--disallowedTools",
      "Edit(.git)",
      "Edit(.devcouncil)",
      "Edit(/.waylode/hooks.*)",
      "Edit(/.waylode/capability-grants.json)",
      "Edit(/.waylode/*-policy.json)",
      "Edit(/.gitpulse/hooks.*)",
      "Edit(/.gitpulse/capability-grants.json)",
      "Edit(/.gitpulse/*-policy.json)",
    ]);
    // The mode everyone else gets is unchanged.
    expect(rust("workbench/terminal_command.rs")).toContain(
      '("claude", "preapproved") => vec!["--permission-mode", "dontAsk"]',
    );
    expect(rust("mavi/codex.rs")).toMatch(
      /"preapproved" \| "auto_review" => Ok\(\(\s*CodexApprovalPolicy::OnRequest,\s*CodexSandboxMode::WorkspaceWrite,/,
    );
  });
});
