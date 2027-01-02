// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import type { CampaignNodeView } from "./client";
import { agreedCampaign, CAMPAIGN_STEP_MINUTES, campaignConsentText } from "./raceConsent";

const node = (
  id: string,
  launcher: string,
  role: CampaignNodeView["role"] = "author",
): CampaignNodeView => ({
  id,
  title: `do ${id}`,
  task_id: null,
  depends_on: [],
  launcher,
  role,
  status: "pending",
  error: null,
});

const rust = (path: string) => readFileSync(`src-tauri/src/${path}`, "utf8");

function rustFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return rustFiles(path);
    // Test files call the runner to test it.
    return entry.name.endsWith(".rs") && !/(^|_)tests\.rs$/.test(entry.name) ? [path] : [];
  });
}

describe("campaignConsentText", () => {
  it("says how many agents, with which programs, for how long, and that they do not ask", () => {
    const text = campaignConsentText({
      nodes: [node("a", "claude"), node("b", "claude"), node("c", "codex")],
    });
    expect(text).toContain("This starts up to 3 agents, one at a time: 2 × Claude Code and 1 × Codex.");
    expect(text).toContain("Each may run for 15 minutes.");
    expect(text).toContain("nothing is run again");
    expect(text).toContain("They work without asking you for permission before each step.");
    expect(text).toContain("Nothing lands until you press Land.");
    expect(text).toContain("Applies to this campaign only.");
  });

  it("says how many run side by side when steps are independent", () => {
    const nodes = [node("a", "claude"), node("b", "claude"), node("c", "codex", "verifier")];
    expect(campaignConsentText({ nodes, max_parallel: 2 })).toContain(
      "This starts up to 3 agents, up to 2 at a time:",
    );
    expect(campaignConsentText({ nodes, max_parallel: 1 })).toContain("3 agents, one at a time:");
  });

  it("says that only Claude Code author steps edit without asking", () => {
    const edits = "In author steps Claude Code may also edit files in its own worktree without asking; the verifier step gets no such permission. Your own deny rules still apply.";
    expect(
      campaignConsentText({ nodes: [node("a", "claude"), node("v", "codex", "verifier")] }),
    ).toContain(edits);
    const verifierOnly = campaignConsentText({
      nodes: [node("a", "codex"), node("v", "claude", "verifier")],
    });
    expect(verifierOnly).not.toContain("edit files in its own worktree");
    expect(rust("campaigns/runner.rs")).toContain("req.role == NodeRole::Author,");
  });

  it("names the branch Land can reach, and sends it with the consent", () => {
    const campaign = { title: "T", target_branch: "main", nodes: [node("a", "claude")] };
    expect(campaignConsentText(campaign)).toContain("Land can only put the result on main.");
    expect(agreedCampaign(campaign).target_branch).toBe("main");
    expect(campaignConsentText({ nodes: campaign.nodes, target_branch: null })).toContain(
      "so it cannot start",
    );
  });

  it("states the backend's time limit", () => {
    expect(rust("campaigns/runner.rs")).toContain(
      `DEFAULT_NODE_TIMEOUT: Duration = Duration::from_secs(${CAMPAIGN_STEP_MINUTES} * 60)`,
    );
  });

  it("sends what the person was shown, and nothing that changes while it runs", () => {
    expect(agreedCampaign({ title: "T", nodes: [node("a", "claude")] })).toEqual({
      target_branch: null,
      title: "T",
      nodes: [{ id: "a", title: "do a", launcher: "claude", role: "author" }],
    });
  });
});

describe("who may start or land a campaign", () => {
  it("is only the app's commands and the headless daemon, both with explicit consent", () => {
    const commands = rust("commands/campaigns.rs");
    expect(commands).toContain("CampaignConsent::from_acknowledgement(acknowledged)?");
    expect(commands.match(/route: app_route\(\)/g)).toHaveLength(1);
    expect(commands).toContain("land_campaign(&repo_path, &campaign_id, app_route())");

    const daemon = rust("daemon/handlers.rs");
    expect(daemon.match(/CampaignConsent::from_acknowledgement\(req\.acknowledged\)/g)).toHaveLength(
      2,
    );

    const callers = rustFiles("src-tauri/src")
      .filter((path) =>
        /\.(start_campaign|resume_campaign|land_campaign)\(/.test(readFileSync(path, "utf8")),
      )
      .sort();
    expect(callers).toEqual(
      [
        join("src-tauri/src", "commands", "campaigns.rs"),
        join("src-tauri/src", "daemon", "handlers.rs"),
      ].sort(),
    );
    for (const surface of ["mcp/mod.rs", "bin/wl.rs"]) {
      expect(rust(surface), surface).not.toMatch(
        /start_campaign|resume_campaign|land_campaign|cmd_campaign/,
      );
    }
  });

  it("gates each worktree before it is made and saves before anything is removed", () => {
    const runner = rust("campaigns/runner.rs");
    const gated = runner.indexOf("harness_policy_gate(route, root, &add.args())");
    expect(gated).toBeGreaterThan(-1);
    expect(gated).toBeLessThan(runner.indexOf("add_worktree_extended("));
    expect(runner).toContain("retire_lane(");
    expect(runner).not.toMatch(/remove_worktree\(|delete_branch\(|remove_dir_all/);
    expect(runner).toContain("request.only_from = Some(base);");
  });
});
