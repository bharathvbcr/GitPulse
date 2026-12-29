// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";

/**
 * A mod's CSS may restyle the regions it is given, so a place where a person
 * allows or approves something carries `data-waylode-protected`, which the mod
 * scoper keeps every selector off. This finds such places by what they say, so
 * a new one is not left open because nobody listed it.
 */
const SRC = fileURLToPath(new URL("../..", import.meta.url));

/** What markup that asks a person to allow or approve looks like. */
const ASKS = [
  /role="alertdialog"/,
  /aria-label="(?:Permission request|Question from the agent|Agent requests|Merge review)/,
  /aria-label="[^"]*\bApprov/,
  /data-testid="[^"]*approv[^"]*"/,
  // A button or label that reads as consent, with any words after the verb.
  />\s*(?:Allow|Approve|Trust|Admit)\b[^<]{0,40}<\/(?:button|span)>/,
];

/** Matched, and not protected: each with why no mod can restyle the question. */
const ASKS_ELSEWHERE: Record<string, string> = {
  "lib/components/TaskHandoffForm.svelte": "Admit anyway is answered in a system dialog",
  "lib/components/health/HostLoadSection.svelte": "Admit anyway is answered in a system dialog",
  "lib/components/mavi/MaviNewThread.svelte": "Admit anyway is answered in a system dialog",
  "lib/components/runners/RunnerApprovals.svelte": "every grant is answered in a system dialog",
  "lib/components/github/PullRequestDetail.svelte": "a review is confirmed in PromptModal, which is protected",
  "lib/components/TaskAgentPanel.svelte": "Trust checkout… only asks; the answer is given in PromptModal",
  "lib/components/TrustExtensionBanner.svelte": "Trust this repository only asks; the answer is given in PromptModal",
  "lib/components/settings/ModsSettingsSection.svelte": "inside Settings, which is outside every moddable region",
};

/** The element that holds each question, named by something in its opening tag. */
const PROTECTED: readonly (readonly [string, string])[] = [
  ["lib/components/mavi/MaviApproval.svelte", 'class="mavi-approval gp-card overflow-hidden"'],
  ["lib/components/mavi/MaviQuestion.svelte", 'class="mavi-question gp-card"'],
  ["lib/components/AgentDecisions.svelte", 'class="agent-decisions gp-card"'],
  ["lib/components/TerminalSession.svelte", "data-terminal-acknowledge"],
  ["lib/components/TerminalSession.svelte", 'data-testid="terminal-osc52-ask"'],
  ["lib/components/WorktreesPanel.svelte", 'data-testid="worktree-hooks-consent"'],
  ["lib/components/github/PrOrchestrationPanel.svelte", 'data-testid="pr-orchestrate-approval"'],
  ["lib/components/AttemptReview.svelte", 'data-testid="attempt-review"'],
  ["lib/components/AgentInbox.svelte", 'data-testid="structured-ask-box"'],
  ["lib/components/ManviStewardSettings.svelte", 'data-testid="manvi-steward-claude-consent"'],
  ["lib/components/AutoVerifyQuestion.svelte", 'data-testid="auto-verify-consent"'],
  ["lib/components/files/FileTreePanel.svelte", 'data-testid="explorer-browse-banner"'],
];

function svelteFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return svelteFiles(path);
    return entry.name.endsWith(".svelte") ? [path] : [];
  });
}

const files = new Map(
  svelteFiles(SRC).map((path) => [relative(SRC, path).replaceAll("\\", "/"), readFileSync(path, "utf8")]),
);
const asking = [...files].filter(([, source]) => ASKS.some((mark) => mark.test(source))).map(([name]) => name);

describe("approval prompts are outside what a mod can style", () => {
  it("protects every file that asks for an approval, or says why it need not", () => {
    expect(files.size).toBeGreaterThan(100);
    const open = asking.filter(
      (name) => !(name in ASKS_ELSEWHERE) && !PROTECTED.some(([file]) => file === name),
    );
    expect(open, "mark the prompt data-waylode-protected and list it here").toEqual([]);
  });

  it("keeps no entry for a file that no longer asks", () => {
    for (const name of Object.keys(ASKS_ELSEWHERE)) expect(asking, name).toContain(name);
  });

  it.each(PROTECTED)("marks the element holding the question in %s", (name, anchor) => {
    const source = files.get(name) ?? "";
    const at = source.indexOf(anchor);
    expect(at, anchor).toBeGreaterThan(-1);
    // The opening tag around the anchor: from its `<` to the first line that ends it.
    const start = source.slice(0, at).search(/<[a-zA-Z][^<]*$/);
    const end = at + source.slice(at).search(/>[ \t]*$/m);
    expect(source.slice(start, end + 1)).toContain('data-waylode-protected="true"');
  });
});
