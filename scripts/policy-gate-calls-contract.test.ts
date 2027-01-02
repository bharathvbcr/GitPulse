// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { withoutComments } from "./check-schema-parity.mjs";
import { functionBodies, shippedRustFiles, withoutTestItems } from "./rust-source";
import { wallClockBudget } from "../src/lib/testing/wallClock";

/**
 * Every shipped call that asks the policy gate with plain words, and why.
 *
 * Waylode asks about a command in one of two ways. A `HostCommand` on a route
 * (the app's, a listed tool's) goes to Manvi as Waylode's own command. Plain
 * words go there without that, and are judged as anybody's command line is.
 * Manvi answers some commands differently in the two cases: the app's Stash was
 * asked about with plain words and was refused, while the same command on the
 * app's route is allowed.
 *
 * So each call with plain words is listed here, by file and function, with its
 * kind and a reason. The list and the source must agree in both directions. A
 * new call is either built as a `HostCommand` and asked about on its route, or
 * it gets a row that says why plain words are right.
 *
 * What this reads is the source under `src-tauri/src` that the build ships, and
 * the command line tool in `crates/waylode-worktree`. The test does not ask Manvi
 * anything, so a row's kind and reason are statements by its author.
 *
 * It goes by name and looks at one call at a time. So a review still has to look
 * at three things: a function used under another name, a name that a function
 * uses for something of its own, and a new caller of a function that is listed
 * here, whose reason may not hold for that caller.
 */

type Kind =
  /** Waylode's own command; it needs no route. */
  | "own"
  /** Waylode's own command; a route makes no difference to it. */
  | "either-way"
  /** Text from an agent, a repository or a person's keyboard. */
  | "foreign"
  /** It has no route, by decision or because nothing calls it yet. */
  | "unrouted"
  /** The gate's own functions. */
  | "entry";

const KINDS: Kind[] = ["own", "either-way", "foreign", "unrouted", "entry"];

/** Function, or the tool or subcommand where one function handles many; how it asks; how often; kind; reason. */
type Row = [where: string, form: string, count: number, kind: Kind, reason: string];

/** By file below `src-tauri/src`; the command line tool's files are under `waylode-worktree/`. */
const LIST: Record<string, Row[]> = {
  "campaigns/runner.rs": [
    ["land_campaign", "plain_args", 1, "own", "git merge, before a verified campaign is landed."],
  ],
  "ci_local.rs": [
    ["finish_run", "guard_command_allowing", 1, "foreign", "The repository's own CI steps, each declared as allowed."],
  ],
  "cli/proposals.rs": [
    ["(top level)", "HostRoute::PersonsOwn", 1, "unrouted", "Landing or dropping a parked proposal. An agent can run `wl` too, so it is judged as anybody's, and a refusal names the app and the MCP tool."],
  ],
  "cli/provenance.rs": [
    ["set_config_gated", "HostRoute::PersonsOwn", 1, "unrouted", "git config of a provenance setting. An agent can run `wl` too, so it is judged as anybody's, and a refusal says how a person sets it."],
  ],
  "commands/analysis.rs": [
    ["cmd_tuning_apply", "guard", 1, "own", "Every planned tuning line has a HostCommand; this arm is for a line that has none."],
    ["cmd_hygiene_execute", "guard", 1, "either-way", "Clears a package cache with the package manager's own command; not a git command."],
  ],
  "commands/forge.rs": [
    ["cmd_github_create_issue", "guard", 1, "either-way", "gh, not git."],
    ["cmd_github_checkout_pr", "guard", 1, "own", "gh pr checkout."],
    ["cmd_github_pr_create_check", "guard", 1, "either-way", "A GitLab or Bitbucket request sent over HTTPS, named as a forge CLI's line and asked before its branch is pushed; not git."],
    ["run_non_github_pr_action", "guard", 6, "either-way", "The same, for a confirmed create, approval, note or merge there, one line per request and each asked before it is sent."],
    ["guard_confirmed_pr_line", "guard", 1, "either-way", "gh, not git: a pull request action, and gh pr create asked before its branch is pushed."],
    ["cmd_github_pr_sync_refs", "guard", 1, "own", "git fetch --no-tags."],
    ["cmd_github_trigger_workflow", "guard", 1, "own", "gh workflow run."],
    ["cmd_github_rerun_run", "guard", 1, "own", "gh run rerun."],
    ["cmd_github_cancel_run", "guard", 1, "own", "gh run cancel."],
    ["cmd_github_set_default_remote", "guard", 1, "own", "gh repo set-default."],
    ["cmd_firebase_backends", "guard", 1, "either-way", "firebase, not git."],
    ["cmd_firebase_rollouts", "guard", 1, "either-way", "firebase, not git."],
    ["cmd_firebase_create_rollout", "guard", 1, "either-way", "firebase, not git."],
  ],
  "commands/history.rs": [
    ["cmd_rebase_interactive", "guard", 1, "own", "git rebase -i, then cherry-pick, commit --amend and branch -f, one line per step."],
    ["cmd_cherry_pick", "guard", 1, "own", "git cherry-pick."],
    ["cmd_revert", "guard", 1, "own", "git revert."],
    ["cmd_bisect_start", "guard", 1, "own", "git bisect start."],
    ["cmd_reset", "guard", 1, "own", "git reset in the mode the person chose."],
    ["cmd_set_commit_note", "guard", 1, "own", "git notes add, or git notes remove when the text is blank."],
    ["cmd_remove_commit_note", "guard", 1, "own", "git notes remove."],
  ],
  "commands/intel.rs": [
    ["cmd_forge_post_note", "guard", 1, "either-way", "A note sent over HTTPS, named as a forge CLI's line; not git."],
  ],
  "commands/knowledge.rs": [
    ["guard_move", "guard", 1, "own", "git mv."],
  ],
  "commands/policy.rs": [
    ["guard", "guard_command", 1, "entry", "What the commands call for plain words."],
    ["guard_background", "guard_command", 1, "entry", "The same, for a command nobody clicked."],
    ["guard_naming_rule", "guard_command_naming_rule", 1, "entry", "The same as guard, for the pull request and issue actions."],
    ["guard_with_ticket", "guard_ticketed_command_naming_rule", 1, "entry", "The same, with the ticket signed for the action."],
  ],
  "commands/refs.rs": [
    ["cmd_checkout_branch", "guard", 1, "own", "git switch."],
    ["cmd_checkout_detached", "guard", 1, "own", "git switch --detach."],
    ["cmd_create_branch", "guard", 1, "own", "git branch."],
    ["cmd_delete_branch", "guard", 1, "own", "git branch -d or -D."],
    ["cmd_rename_branch", "guard", 1, "own", "git branch -m."],
    ["cmd_set_upstream", "guard", 1, "own", "git branch --set-upstream-to or --unset-upstream."],
    ["cmd_force_move_branch", "guard", 1, "own", "git branch -f."],
    ["cmd_create_orphan_branch", "guard", 1, "own", "git switch --orphan."],
    ["cmd_create_tag", "guard", 1, "own", "git tag."],
    ["cmd_delete_tag", "guard", 1, "own", "git tag -d."],
    ["cmd_push_tag", "guard", 1, "own", "git push of one tag."],
    ["cmd_delete_remote_tag", "guard", 1, "own", "git push --delete of one tag."],
    ["cmd_publish_release", "guard", 2, "own", "git tag, then git push of that tag."],
  ],
  "commands/remote.rs": [
    ["cmd_fetch", "guard", 1, "own", "git fetch."],
    ["cmd_auto_fetch", "guard_background", 1, "own", "git fetch on a timer."],
    ["cmd_pull", "guard", 1, "own", "git pull, or the fetch that moves a branch nobody has checked out."],
    ["cmd_push", "guard", 1, "own", "git push without force; a forced one goes on the app's route."],
  ],
  "commands/staging.rs": [
    ["cmd_stage_selective_patch", "guard", 1, "own", "git apply --cached."],
    ["cmd_unstage_selective_patch", "guard", 1, "own", "git apply --cached."],
    ["cmd_discard_selective_patch", "guard", 1, "own", "git apply."],
    ["cmd_undo_selective_discard", "guard", 1, "own", "git apply -R."],
    ["cmd_commit", "guard", 1, "own", "git commit."],
    ["cmd_quick_commit", "guard", 2, "own", "git add --all, then git commit."],
  ],
  "commands/worktrees.rs": [
    ["worktree_merge_batch_guarded_with_mode", "plain_line", 1, "own", "git branch -d or -D once it has landed."],
  ],
  "engine/batch_land.rs": [
    ["coordinate_batch_land", "plain_line", 1, "own", "git merge of each lane, asked about on the caller's route."],
    ["headless_gate", "guard_argv", 1, "unrouted", "A landing from the command line tool, for whoever typed it: no route by decision."],
  ],
  "engine/best_of_n.rs": [
    ["create_race", "HostRoute::Unmarked", 1, "unrouted", "Only tests call it; the app starts a race on its own route."],
    ["promote_winner", "HostRoute::Unmarked", 1, "unrouted", "Only tests call it; the app promotes a winner on its own route."],
    ["promote_winner_on", "plain_args", 1, "own", "git merge."],
    ["commit_lane_leftovers", "plain_args", 2, "own", "git add, then git commit --only."],
    ["delete_winner_branch", "plain_line", 1, "own", "git branch -d or -D."],
  ],
  "daemon/handlers.rs": [
    ["handle_campaign_start", "HostRoute::Unmarked", 1, "unrouted", "Headless daemon campaign start/resume has no GUI window route by decision; explicit human consent is enforced via CampaignConsent."],
    ["handle_campaign_land", "HostRoute::Unmarked", 1, "unrouted", "Headless daemon campaign landing has no GUI window route by decision; explicit human consent is enforced via CampaignConsent."],
  ],
  "engine/deadbranch.rs": [
    ["restore_backup_with_gate", "plain_line", 1, "own", "git branch for each branch in the backup."],
  ],
  "engine/git_writer.rs": [
    ["judge_notes_command", "guard_command", 1, "own", "git fetch and git push of the provenance notes, asked as the app's fetch and push are."],
    ["change_index_with", "plain_line", 1, "own", "git add, or git reset --quiet with paths."],
    ["set_executable_mode_with", "plain_line", 1, "own", "git update-index --cacheinfo, one line per file, all judged before the first runs."],
    ["set_index_flag_with", "plain_line", 1, "own", "git update-index that sets or clears assume-unchanged or skip-worktree, every chunk judged before the first runs."],
    ["rollback_inner", "plain_args", 1, "own", "git merge --abort or git reset --merge."],
    ["merge_branch", "plain_args", 1, "own", "git merge."],
    ["squash_merge_locked", "plain_args", 2, "own", "git merge --squash, then git commit."],
  ],
  "engine/land_queue.rs": [
    ["new", "HostRoute::Unmarked", 1, "unrouted", "The default of a request; the app, the tools and Best-of-N each set their own."],
    ["batch_route", "HostRoute::Unmarked", 1, "unrouted", "A batch whose requests came different ways has no route of its own."],
    ["run_speculative_prefix", "HostRoute::Unmarked", 2, "unrouted", "Nobody asked for this landing: it is built ahead of the queue."],
  ],
  "engine/retired_lane.rs": [
    ["delete_lane_branch", "plain_args", 1, "own", "git branch -D."],
  ],
  "engine/stash.rs": [
    ["apply_oid_with_gate", "plain_args", 1, "own", "git reset --hard HEAD, the way back when a stash does not apply."],
  ],
  "engine/worktree.rs": [
    ["teardown_failed_fork", "plain_args", 1, "own", "git branch -D of the branch it had just made."],
    ["merge_and_teardown_configured", "plain_args", 1, "own", "git branch -d or -D."],
    ["in_checkout_merge", "plain_args", 2, "own", "git merge --ff-only, then git merge."],
    ["squash_merge_with_message_locked", "plain_args", 2, "own", "git merge --squash, then git commit."],
    ["merge_worktree_pipeline", "HostRoute::Unmarked", 1, "unrouted", "For the command line tool's merge, which has no route by decision."],
    ["merge_worktree_pipeline_verified", "guard_command", 2, "own", "git merge, and git branch -d or -D."],
    ["add_sparse_worktree_zero_copy_optional_branch", "plain_args", 2, "own", "git checkout -q HEAD, and git branch -D when the worktree could not be set up."],
  ],
  "engine/conflict_service.rs": [
    ["(top level)", "HostRoute::PersonsOwn", 1, "unrouted", "Writing settled conflicts to a checkout and its index, for `wl conflict` and waylode_resolve_conflicts. Neither is on the owner's list of marked tools, and a refusal names the app."],
  ],
  "engine/worktree_tool.rs": [
    ["route_for", "HostRoute::PersonsOwn", 4, "unrouted", "A place or a base a caller chose, or the worktree tools off: judged as anyone's is, and a refusal says why."],
  ],
  "engine/worktree_hooks.rs": [
    ["run_repo_hooks", "guard_argv", 1, "foreign", "The commands of the repository's own hooks file."],
    ["run_repo_hooks_with", "plain_line", 1, "foreign", "The commands of the repository's own hooks file."],
  ],
  "github/orchestrate.rs": [
    ["guard", "guard_command_naming_rule", 1, "either-way", "gh, not git: a plan from the app's panel, from wl pr execute or from an agent's tool."],
    ["guard_with_ticket", "guard_ticketed_command_naming_rule", 1, "either-way", "The same, with the plan's ticket when there is one."],
  ],
  "github/pr_worktree.rs": [
    ["open_pull_request_worktree", "plain_args", 2, "own", "git remote -v, then the git config read of the chosen remote."],
    ["update_in_worktree", "plain_args", 2, "own", "git fetch, then git merge --ff-only FETCH_HEAD."],
    ["fetch_staging", "plain_args", 1, "own", "git fetch."],
    ["view_pull_request", "plain_line", 1, "own", "gh pr view."],
    ["head_oid", "plain_args", 1, "own", "git rev-parse."],
    ["ref_exists", "plain_args", 1, "own", "git for-each-ref."],
    ["ref_object", "plain_args", 1, "own", "git for-each-ref."],
    ["delete_ref", "plain_args", 1, "own", "git for-each-ref."],
    ["rollback", "plain_args", 1, "own", "git branch -D of the branch it had just made."],
  ],
  "harness/host_route.rs": [
    ["guard_idle", "judge_marked", 1, "entry", "The removal of an idle worktree, on its own route."],
    ["judge", "judge_marked", 1, "entry", "A command on its route."],
    ["guard", "judge_marked", 1, "entry", "A command on its route, a refusal turned into an error."],
  ],
  "harness/mod.rs": [
    ["guard_command_naming_rule", "guard_ticketed_command_naming_rule", 1, "entry", "The gate for plain words, a refusal naming its rule."],
    ["guard_ticketed_command_naming_rule", "judge_marked_with_ticket", 1, "entry", "The same, with a ticket when there is one."],
    ["guard_command_with_ticket", "judge_marked_with_ticket", 1, "entry", "The gate for plain words that carry an approval ticket."],
    ["guard_command", "guard_command_allowing", 1, "entry", "The gate for plain words."],
    ["guard_command_allowing", "judge_marked", 1, "entry", "The same, with a declared allowlist."],
    ["guard_argv", "judge_marked", 1, "entry", "The same, for a gate closure."],
    ["judge_command", "judge_marked", 1, "entry", "The same, answering with the verdict."],
    ["judge_marked", "judge_marked_with_ticket", 1, "entry", "What they end in, with no ticket."],
    ["judge_marked_with_ticket", "check_own_command", 1, "entry", "What they all end in."],
    ["judge_marked_with_ticket", "check_command_with_ticket", 1, "entry", "The same, for a line that carries a ticket."],
    ["check_command_in_scope", "command_in_scope", 1, "entry", "A verdict on a command line, for a shell at the root of the checkout."],
    ["check_agent_command_in_scope", "command_in_scope", 1, "entry", "The same for an agent's line, holding it to its task's own list."],
    ["command_in_scope", "check_agent_command_on", 1, "entry", "What the agent's line ends in."],
    ["command_in_scope", "check_command_on", 1, "entry", "What any other line ends in."],
  ],
  "harness/policy.rs": [
    ["check_command", "check_command_allowing", 1, "entry", "A verdict on a command line."],
    ["check_command_allowing", "check_command_on", 1, "entry", "The same, with a declared allowlist."],
    ["evaluate_policy_dry_run", "check_command_in_scope", 1, "foreign", "A command line somebody typed to see its verdict; it is not run."],
  ],
  "harness/steward.rs": [
    ["execute_single_hygiene_target", "guard_command", 1, "unrouted", "Manvi's steward has no route by decision."],
  ],
  "hooks/mod.rs": [
    ["judge_command", "check_agent_command_in_scope", 1, "foreign", "An agent's shell command, from its hook."],
    ["judge_command", "check_command_on", 1, "foreign", "The same, outside a repository."],
    ["serve_gate", "judge_command", 1, "foreign", "An agent's shell command, from its hook."],
    ["command_gate_decided", "judge_command", 1, "foreign", "An agent's shell command, from its hook."],
  ],
  "hooks/worktree.rs": [
    ["answer", "judge_command", 1, "unrouted", "A removal Claude Code asks for is judged as anyone's is."],
    ["discard", "plain_line", 1, "own", "git branch -D of the branch it had just made."],
    ["delete_branch", "plain_line", 1, "own", "git branch -d or -D."],
  ],
  "mcp/a2a.rs": [
    ["handle_agent_register", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["handle_agent_deregister", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["handle_agent_send", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["handle_claim_transfer", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
  ],
  "mcp/handoff_tools.rs": [
    ["gate", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["open_repo", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
  ],
  "mcp/mod.rs": [
    ["delete_pruned_branch", "guard_command", 1, "own", "git branch -D once the worktree is gone and its commit is kept."],
    ["waylode_worktree_create", "guard_command", 1, "foreign", "The command an agent asks to run in the new worktree."],
    ["waylode_worktree_isolate", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_worktree_claim", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_worktree_release", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_worktree_send_message", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_inbox_post", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_inbox_withdraw", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_inbox_answer", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_kickoff_agent", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_campaign_create", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_campaign_cancel", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["waylode_worktree_overlay_sync", "guard_command", 1, "own", "git status."],
    ["waylode_pr_create", "guard_command", 1, "unrouted", "An agent's gh pr create."],
    ["waylode_pr_create", "guard_command_with_ticket", 1, "unrouted", "The same, with the approval ticket the agent was given."],
    ["waylode_pr_review", "guard_command", 1, "unrouted", "An agent's gh pr review."],
    ["waylode_pr_review", "guard_command_with_ticket", 1, "unrouted", "The same, with the approval ticket the agent was given."],
    ["waylode_pr_merge", "guard_command", 1, "unrouted", "An agent's gh pr merge."],
    ["waylode_pr_merge", "guard_command_with_ticket", 1, "unrouted", "The same, with the approval ticket the agent was given."],
    ["waylode_pr_sync", "guard_command", 1, "own", "git fetch --no-tags."],
    ["handle_session_teardown", "guard_command", 1, "own", "Checks that the gate answers; the tool's own checks decide."],
    ["handle_worktree_merge_batch", "guard_command", 1, "own", "git branch -D once it has landed."],
    ["handle_worktree_commit", "guard_command", 6, "own", "git add and git commit, for all files or the named ones; a commit that names its paths asks about staging them as well."],
  ],
  "storage/hygiene/global.rs": [
    ["perform", "guard_command", 2, "unrouted", "The cleaner, on its timer and from Run now. An idle worktree Waylode made has a route of its own."],
  ],
  "terminal/console_context.rs": [
    ["preview_terminal_policy", "check_command_in_scope", 1, "foreign", "A command somebody is typing into the console; it is not run."],
  ],
  "terminal/mod.rs": [
    ["run_terminal_inner", "guard_command", 1, "foreign", "A command somebody typed into the console."],
  ],
  "waylode-worktree/main.rs": [
    ["Create", "guard_command", 1, "foreign", "The command line of --exec, as somebody typed it."],
    ["Isolate", "guard_command", 1, "own", "Checks that the gate answers; the subcommand's own checks decide."],
    ["Prune", "guard_command", 1, "unrouted", "git worktree remove, for whoever typed it: no route by decision."],
    ["Build", "guard_command", 1, "foreign", "cargo with the arguments somebody typed."],
    ["CheckpointRestore", "guard_command", 1, "unrouted", "git read-tree --reset -u, for whoever typed it: no route by decision."],
  ],
  "workbench.rs": [
    ["request", "HostRoute::Unmarked", 1, "unrouted", "Phones and runners have no route by decision; the window brings its own."],
  ],
  "workbench/agent_worktree.rs": [
    ["reclaim_unshed", "guard_argv", 1, "unrouted", "Nobody is watching, and nothing says Waylode made this worktree."],
    ["reclaim_unshed", "guard_command", 1, "own", "git branch -d."],
    ["finish_removal", "guard_command", 1, "own", "git branch -d."],
  ],
  "workbench/verify_status.rs": [
    ["run", "guard_command", 1, "either-way", "gh, not git."],
  ],
};

/** The crate roots below a crate's `src`, as its `Cargo.toml` names them. */
function crateRoots(manifest: string): string[] {
  const binaries = manifest.split(/^(?=\[)/m).filter((section) => section.startsWith("[[bin]]"));
  return ["lib.rs", ...binaries.map((section) => /^path = "src\/([^"]+)"$/m.exec(section)?.[1] ?? "(no path)")];
}

/** A crate by its folder: its `src`, and the roots below it. */
function crate(folder: string) {
  const at = (name: string) => fileURLToPath(new URL(`../${folder}/${name}`, import.meta.url));
  return { src: at("src/"), roots: crateRoots(readFileSync(at("Cargo.toml"), "utf8")) };
}
const APP = crate("src-tauri");
const TOOL = crate("crates/waylode-worktree");

/** The names that take plain words, or stand for having no route. */
const FORMS =
  /\b(?:guard_ticketed_command_naming_rule|guard_command_naming_rule|guard_command_with_ticket|guard_command_allowing|guard_command|guard_background|judge_command|judge_marked_with_ticket|judge_marked|check_command_with_ticket|check_agent_command_in_scope|check_command_in_scope|command_in_scope|check_command_allowing|check_agent_command_on|check_command_on|check_own_command|(?:harness|policy)::check_command|plain_args|plain_line|HostRoute::(?:Unmarked|PersonsOwn|default))\b/g;
/** `commands/` has a `guard` for plain words, and a `guard_argv` that is on the app's route. */
const IN_COMMANDS = /(?<![\w.])guard(?=\s*[(,)])|\bharness::guard_argv\b/g;
/** Everywhere else `guard_argv` is the harness's, which has no route. */
const ELSEWHERE = /\bguard_argv\b/g;

/** The functions that handle many tools or subcommands, and how an arm names its own. */
const ARMS: Record<string, RegExp> = {
  handle_tool_call: /"(waylode_\w+)"\s*=>/g,
  execute_subcommand: /\bSubcommand::(\w+)\s*(?:\{[^{}]*\}|\([^()]*\))?\s*=>/g,
};

interface Call {
  file: string;
  where: string;
  form: string;
}

/** Every call with plain words in `files`: shipped Rust text by the path that `LIST` uses. */
function plainCalls(files: Map<string, string>): Call[] {
  const found: Call[] = [];
  for (const [file, text] of files) {
    const patterns = [FORMS, file.startsWith("commands/") ? IN_COMMANDS : ELSEWHERE];
    if (!patterns.some((pattern) => text.search(pattern) >= 0)) continue;
    // The same length, so a place in one is the same place in the other.
    const named = withoutComments(text);
    const code = withoutComments(text, true);
    const bodies = functionBodies(code);
    const imports = [...code.matchAll(/\buse\s[^;]*;/g)].map((match) => [match.index, match.index + match[0].length]);
    for (const pattern of patterns) {
      for (const match of code.matchAll(pattern)) {
        const at = match.index;
        const form = match[0].replace(/^(?:harness|policy)::/, "");
        if (/\bfn\s+$/.test(code.slice(Math.max(0, at - 20), at))) continue;
        if (imports.some(([start, end]) => at >= start && at < end)) {
          // An import is not a call, unless it gives the function another name.
          if (/^\s+as\b/.test(code.slice(at + match[0].length))) found.push({ file, where: "(import)", form });
          continue;
        }
        const body = bodies.filter(({ start, end }) => at > start && at < end).pop();
        const arm = body && ARMS[body.name] ? [...named.slice(body.start, at).matchAll(ARMS[body.name])].pop() : undefined;
        // A parameter or variable of this name is somebody else's: its caller is read where it is made.
        // One with its module in front is neither, and a variable ends with its arm.
        const before = code.slice(Math.max(0, at - 20), at);
        if (/\blet\s+(?:mut\s+)?$/.test(before)) continue;
        const parameter = new RegExp(`\\b${form}\\s*:`);
        const variable = new RegExp(`\\blet\\s+(?:mut\\s+)?${form}\\b`);
        const from = (body?.start ?? 0) + (arm?.index ?? 0);
        if (body && !/::\s*$/.test(before) && (parameter.test(body.signature) || variable.test(code.slice(from, at)))) continue;
        found.push({ file, where: arm?.[1] ?? body?.name ?? "(top level)", form });
      }
    }
  }
  return found;
}

/** Where the calls and the list disagree, one line each. */
function disagreements(calls: Call[], list: Record<string, Row[]>): string[] {
  const counted = new Map<string, number>();
  for (const { file, where, form } of calls) {
    const key = `${file} ${where} ${form}`;
    counted.set(key, (counted.get(key) ?? 0) + 1);
  }
  const problems: string[] = [];
  const listed = new Set<string>();
  for (const [file, rows] of Object.entries(list)) {
    for (const [where, form, count, kind, reason] of rows) {
      const key = `${file} ${where} ${form}`;
      if (listed.has(key)) problems.push(`${key}: listed twice`);
      listed.add(key);
      if (!KINDS.includes(kind) || reason.trim() === "") problems.push(`${key}: needs a kind and a reason`);
      const actual = counted.get(key) ?? 0;
      if (actual === 0) problems.push(`${key}: listed, but no such call is there any more; remove the row`);
      else if (actual !== count) problems.push(`${key}: listed with ${count}, found ${actual}`);
    }
  }
  for (const [key, count] of counted) {
    if (!listed.has(key)) {
      problems.push(
        `${key}: ${count} call(s) with plain words and no row. Ask on a route with a HostCommand, or add a row that says why not`,
      );
    }
  }
  return problems.sort();
}

/** Reads all shipped Rust source: 6 s on a coverage runner, where the default limit is 5 s. */
const WHOLE_SOURCE_MS = wallClockBudget(30_000);

describe("calls to the policy gate with plain words", () => {
  it("are the listed ones, each as often as listed", () => {
    const files = shippedRustFiles(APP.src, APP.roots);
    expect(files.size).toBeGreaterThan(500);
    const tool = shippedRustFiles(TOOL.src, TOOL.roots);
    expect([...tool.keys()]).toContain("main.rs");
    for (const [name, text] of tool) files.set(`waylode-worktree/${name}`, text);
    expect(disagreements(plainCalls(files), LIST)).toEqual([]);
  }, WHOLE_SOURCE_MS);
});

describe("the crate roots", () => {
  it("are every binary of the manifest and of src/bin", () => {
    for (const { src, roots } of [APP, TOOL]) {
      expect(roots).toContain("main.rs");
      const binaries = readdirSync(`${src}bin/`).filter((name) => name.endsWith(".rs"));
      expect(roots.filter((root) => root.startsWith("bin/")).sort()).toEqual(binaries.map((name) => `bin/${name}`).sort());
    }
  });

  it("show a binary without a path", () => {
    expect(crateRoots('[lib]\nname = "x"\n[[bin]]\nname = "a"\npath = "src/a.rs"\n[[bin]]\nname = "b"\n')).toEqual([
      "lib.rs",
      "a.rs",
      "(no path)",
    ]);
  });
});

describe("the check goes red", () => {
  const sample = (body: string) =>
    new Map([["commands/sample.rs", `pub async fn cmd_sample(repo: String) {\n${body}\n}\n`]]);
  const once = sample("    let policy = guard(&repo, &refs)?;");
  const list: Record<string, Row[]> = {
    "commands/sample.rs": [["cmd_sample", "guard", 1, "own", "A sample."]],
  };

  it("not for a call that is listed", () => {
    expect(disagreements(plainCalls(once), list)).toEqual([]);
  });

  it("for a call that is not listed", () => {
    expect(disagreements(plainCalls(once), {})).toEqual([
      expect.stringMatching(/^commands\/sample\.rs cmd_sample guard: 1 call\(s\) with plain words and no row/),
    ]);
  });

  it("for a row whose call is gone", () => {
    const routed = sample("    let policy = guard_argv(&repo, &command.line())?;");
    expect(disagreements(plainCalls(routed), list)).toEqual([
      expect.stringMatching(/^commands\/sample\.rs cmd_sample guard: listed, but no such call/),
    ]);
  });

  it("for a second call in a listed function", () => {
    const twice = sample("    guard(&repo, &first)?;\n    guard(&repo, &second)?;");
    expect(disagreements(plainCalls(twice), list)).toEqual([
      "commands/sample.rs cmd_sample guard: listed with 1, found 2",
    ]);
  });

  it("for a row without a reason, and for one listed twice", () => {
    const [row] = list["commands/sample.rs"];
    expect(disagreements(plainCalls(once), { "commands/sample.rs": [[...row.slice(0, 4), " "] as Row] })).toEqual([
      "commands/sample.rs cmd_sample guard: needs a kind and a reason",
    ]);
    expect(disagreements(plainCalls(once), { "commands/sample.rs": [row, row] })).toEqual([
      "commands/sample.rs cmd_sample guard: listed twice",
    ]);
  });
});

describe("what counts as a call", () => {
  const calls = (file: string, text: string) =>
    plainCalls(new Map([[file, withoutTestItems(text)]])).map(({ where, form }) => `${where} ${form}`);

  it("is every way to ask with plain words or without a route", () => {
    const text = `
fn all(repo: &str) {
    crate::harness::guard_command(repo, &["git", "status"])?;
    harness::guard_command_allowing(repo, &argv, &allowed)?;
    words.iter().map(crate::harness::judge_command);
    gate(&GateArgv::plain_args(&["merge", "x"]))?;
    gate(&GateArgv::plain_line(&line))?;
    crate::harness::guard_argv(repo, argv)?;
    land(HostRoute::Unmarked);
    HostRoute::PersonsOwn(text).guard(repo, argv)?;
    harness::check_command_in_scope(lane, repo, line);
    policy::check_command_on(lane, repo, line, None, &[]);
    crate::harness::check_command(repo, line, None);
    crate::repository_trust::check_command(&mut process)?;
}
use crate::harness::guard_command as ask;`;
    expect(calls("engine/sample.rs", text).sort()).toEqual([
      "(import) guard_command",
      "all HostRoute::PersonsOwn",
      "all HostRoute::Unmarked",
      "all check_command",
      "all check_command_in_scope",
      "all check_command_on",
      "all guard_argv",
      "all guard_command",
      "all guard_command_allowing",
      "all judge_command",
      "all plain_args",
      "all plain_line",
    ]);
    expect(calls("commands/sample.rs", "fn a() { run(repo, guard); guard_argv(repo, x); harness::guard_argv(repo, x); }")).toEqual([
      "a guard",
      "a guard_argv",
    ]);
  });

  it("is not a definition, an import, a comment, a string, another function's gate or a lock", () => {
    const text = `
use crate::harness::{guard_command, PolicyVerdict};
fn guard_command() {}
// guard_command(repo, argv)
fn a() { let s = "guard_command(repo)"; }
fn b(judge_command: impl Fn(&str)) { judge_command("x"); }`;
    expect(calls("engine/sample.rs", text)).toEqual([]);
    expect(calls("commands/sample.rs", "fn a() { let guard = lock(); drop(guard); }\nfn b() { route.guard(repo, argv); }")).toEqual([]);
  });

  it("is told apart by tool in the one function that handles many", () => {
    const text = `
fn handle_tool_call(name: &str) {
    match name {
        "waylode_one" => { guard_command(repo, x)?; }
        "waylode_two" => { guard_command(repo, y)?; }
    }
}`;
    expect(calls("mcp/mod.rs", text)).toEqual(["waylode_one guard_command", "waylode_two guard_command"]);
  });

  it("is told apart by subcommand in the one function that runs them, also after a variable of the same name", () => {
    const text = `
fn execute_subcommand(cmd: Subcommand) {
    if matches!(cmd, Subcommand::Three { .. }) {}
    match cmd {
        Subcommand::One { repo, exec: Some(line) } => { let guard_argv = vec![line]; harness::guard_command(&repo, &guard_argv)?; }
        Subcommand::Two(plan) => { harness::guard_argv(&plan.repo, args)?; }
        Subcommand::Three => run(|| harness::guard_command(repo, x)),
        Subcommand::Four { .. } => { guard_argv(&repo, args)?; }
    }
}`;
    expect(calls("waylode-worktree/main.rs", text)).toEqual([
      "One guard_command",
      "Three guard_command",
      "Two guard_argv",
      "Four guard_argv",
    ]);
  });

  it("is not in a test, and everything after a test-only item is still read", () => {
    const text = `
struct Queue {
    #[cfg(test)]
    seam: Option<Box<dyn Fn(u8, u8)>>,
}
impl Queue {
    fn made() -> Self {
        Self {
            #[cfg(all(test, unix))]
            seam: None,
        }
    }
    fn ask(&self, #[cfg(test)] seam: [u8; 2]) {
        #[cfg(test)]
        if let Some(gate) = &self.seam {
            return guard_command(repo, x);
        }
        guard_command(repo, y);
    }
}
#[cfg(test)]
fn helper<A, B>(a: A, b: B) { guard_command(repo, x); }
#[cfg(test)]
mod tests { fn t() { guard_command(repo, x); } }
fn after() { guard_command(repo, z); }`;
    expect(calls("engine/sample.rs", text)).toEqual(["ask guard_command", "after guard_command"]);
  });
});
