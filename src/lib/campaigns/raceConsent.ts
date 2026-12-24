// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { BEST_OF_N_PROVIDERS, type BestOfNCandidateSpec, type BestOfNProvider } from "./client";

const PROGRAM: Record<BestOfNProvider, string> = { claude: "Claude Code", codex: "Codex" };

/**
 * What each program may do unasked. Mirrors how Rust starts Mavi's
 * "preapproved" mode: Claude Code with `--permission-mode dontAsk`
 * (workbench::terminal_command::policy), Codex with a workspace-write sandbox
 * and on-request approvals (mavi::codex::codex_policy_for_mode).
 */
const LIMITS: Record<BestOfNProvider, string> = {
  claude:
    "Claude Code does what your settings already allow and refuses the rest; the local command gate still checks its commands.",
  codex:
    "Codex edits files and runs commands in its worktree, and can only ask to go beyond it.",
};

/** What ticking the consent box of one race starts. */
export function raceConsentText(candidates: readonly BestOfNCandidateSpec[]): string {
  const used = BEST_OF_N_PROVIDERS.map((provider) => ({
    provider,
    count: candidates.filter((c) => c.provider === provider).length,
  })).filter(({ count }) => count > 0);
  return [
    `This starts ${candidates.length} agents at once: ${used.map((u) => `${u.count} × ${PROGRAM[u.provider]}`).join(" and ")}.`,
    "They work without asking you for permission before each step.",
    ...used.map((u) => LIMITS[u.provider]),
    "Applies to this race only.",
  ].join(" ");
}
