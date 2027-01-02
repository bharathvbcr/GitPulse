// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  BEST_OF_N_PROVIDERS,
  type AgreedCampaign,
  type BestOfNCandidateSpec,
  type BestOfNProvider,
  type CampaignDagView,
} from "./client";

const PROGRAM: Record<BestOfNProvider, string> = { claude: "Claude Code", codex: "Codex" };

/**
 * What each program may do unasked. Mirrors how Rust starts Mavi's
 * "preapproved" mode: Claude Code with `--permission-mode dontAsk`, plus, for a
 * race's candidates and a campaign's author steps, a rule that allows edits in
 * the session's own worktree (lane_hooks::WORKTREE_EDIT_ARGS),
 * (workbench::terminal_command::policy), Codex with a workspace-write sandbox
 * and on-request approvals (mavi::codex::codex_policy_for_mode).
 */
const LIMITS: Record<BestOfNProvider, string> = {
  claude:
    "Claude Code does what your settings already allow and refuses the rest; the local command gate still checks its commands.",
  codex:
    "Codex edits files and runs commands in its worktree, and can only ask to go beyond it.",
};

/** Mirrors Rust campaigns::runner::DEFAULT_NODE_TIMEOUT. */
export const CAMPAIGN_STEP_MINUTES = 15;

function programsStarted(providers: readonly string[]) {
  return BEST_OF_N_PROVIDERS.map((provider) => ({
    provider,
    count: providers.filter((p) => p === provider).length,
  })).filter(({ count }) => count > 0);
}

function counted(used: ReturnType<typeof programsStarted>): string {
  return used.map((u) => `${u.count} × ${PROGRAM[u.provider]}`).join(" and ");
}

const UNASKED = "They work without asking you for permission before each step.";
const DENY_WINS = "Your own deny rules still apply.";

/** What ticking the consent box of one race starts. */
export function raceConsentText(candidates: readonly BestOfNCandidateSpec[]): string {
  const used = programsStarted(candidates.map((c) => c.provider));
  return [
    `This starts ${candidates.length} agents at once: ${counted(used)}.`,
    UNASKED,
    ...used.map((u) => LIMITS[u.provider]),
    ...(used.some((u) => u.provider === "claude")
      ? [`Claude Code may also edit files in its own worktree without asking. ${DENY_WINS}`]
      : []),
    "Applies to this race only.",
  ].join(" ");
}

/** What ticking the consent box of one campaign starts. */
export function campaignConsentText(
  campaign: Pick<CampaignDagView, "nodes" | "target_branch"> &
    Partial<Pick<CampaignDagView, "max_parallel">>,
): string {
  const together = Math.min(campaign.max_parallel ?? 1, campaign.nodes.length);
  const claudeAuthors = campaign.nodes.some((n) => n.launcher === "claude" && n.role === "author");
  const used = programsStarted(campaign.nodes.map((n) => n.launcher));
  return [
    `This starts up to ${campaign.nodes.length} agents, ${together > 1 ? `up to ${together}` : "one"} at a time: ${counted(used)}.`,
    `Each may run for ${CAMPAIGN_STEP_MINUTES} minutes. A step that fails stops the campaign, and nothing is run again.`,
    UNASKED,
    ...used.map((u) => LIMITS[u.provider]),
    ...(claudeAuthors
      ? [
          `In author steps Claude Code may also edit files in its own worktree without asking; the verifier step gets no such permission. ${DENY_WINS}`,
        ]
      : []),
    "Waylode commits what an author leaves uncommitted, except with some Git hooks: then you commit it. Nothing lands until you press Land.",
    campaign.target_branch
      ? `Land can only put the result on ${campaign.target_branch}.`
      : "No branch was checked out when this campaign was created, so it cannot start.",
    "Applies to this campaign only.",
  ].join(" ");
}

/** The campaign as shown, which the backend compares with what it would start. */
export function agreedCampaign(
  campaign: Pick<CampaignDagView, "title" | "nodes" | "target_branch">,
): AgreedCampaign {
  return {
    title: campaign.title,
    target_branch: campaign.target_branch ?? null,
    nodes: campaign.nodes.map(({ id, title, launcher, role }) => ({ id, title, launcher, role })),
  };
}
