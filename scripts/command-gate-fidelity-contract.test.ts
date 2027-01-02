// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { readCommandsSource } from "./commands-source";

/**
 * The command gate must judge the command that actually runs.
 *
 * A guarded handler builds an argv by hand, hands it to `guard()`, and then
 * calls a `GitWriter` that builds its own argv independently. Nothing made the
 * two agree. `command-policy-contract.test.ts` proves a gate is *present*;
 * this proves the gate was told the truth. Drift here does not fail loudly —
 * the verdict still renders as authoritative while describing a command that
 * never ran, which is the same shape as a check that could not run reading
 * like one that passed.
 *
 * Scope, stated plainly so this is not over-trusted: it is a CONTAINMENT check
 * over literal flags, not a proof of argv equality. Every literal flag the gate
 * declares must appear somewhere in the writer it delegates to. That catches
 * the realistic drift — a writer that stops passing `--force-with-lease` while
 * the gate still promises it — and cannot catch flags assembled at runtime from
 * non-literal values.
 *
 * Commands whose argv is derived rather than literal (`cmd_reset`,
 * `cmd_rebase_interactive`, the worktree and GitHub families) are compared by
 * their own mirror tests instead, and are listed below rather than silently
 * skipped: a skip nobody can see is how this rots into decoration.
 */
const COMMANDS = readCommandsSource();
const WRITER = readFileSync(
  new URL("../src-tauri/src/engine/git_writer.rs", import.meta.url),
  "utf8",
);

/**
 * Guarded commands deliberately outside the literal comparison, and why.
 * A NEW unparseable command fails instead of joining this list quietly.
 */
const DERIVED_ARGV = Object.freeze({
  cmd_stage_file: "change_index_with builds and judges the same literal argv before executing; native batch regressions verify scope and denial before any write",
  cmd_unstage_file: "change_index_with shares the path-limited reset plan with the gate; native tests cover unborn branches and preservation of working files",
  cmd_change_index: "change_index_with judges every bounded chunk before the first write; native stress tests inspect exact argv and late gate denial",
  cmd_intent_to_add: "change_index_with builds and judges the same git add -N literal argv before executing; native tests cover selective hunk staging after intent-to-add",
  cmd_set_executable_mode: "set_executable_mode_with judges every git update-index --cacheinfo line before the first write; native tests cover +x/-x flips, unstaged edits and gate denial",
  cmd_set_index_flag: "set_index_flag_with judges every bounded git update-index chunk before the first write; native tests inspect the judged argv and a later chunk's failure",
  cmd_stash_save: "handler and writer both use StashSaveOptions::argv; native option tests verify staged and untracked behavior",
  cmd_checkout_branch: "GitWriter::checkout_branch_argv builds the line the gate judges; checkout_branch_judged re-derives it under the repository lock and refuses to run if it differs",
  cmd_create_branch: "GitWriter::create_branch_argv builds the line the gate judges and create_branch runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_create_orphan_branch: "GitWriter::create_orphan_branch_argv builds the line the gate judges and create_orphan_branch runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_delete_branch: "GitWriter::delete_branch_argv builds the line the gate judges and delete_branch (and its ledger journal) runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_rename_branch: "GitWriter::rename_branch_argv builds the line the gate judges and rename_branch runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_set_upstream: "GitWriter::set_upstream_argv builds the line the gate judges and set_upstream runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_force_move_branch: "GitWriter::force_move_branch_argv builds the line the gate judges and force_move_branch runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_create_tag: "GitWriter::create_tag_argv builds the line the gate judges and create_tag runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_delete_tag: "GitWriter::delete_tag_argv builds the line the gate judges and delete_tag runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_push_tag: "GitWriter::push_tag_argv builds the line the gate judges and push_tag_with_policy runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_delete_remote_tag: "GitWriter::delete_remote_tag_argv builds the line the gate judges and delete_remote_tag runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_set_commit_note: "GitWriter::set_commit_note_argv builds the line the gate judges and set_commit_note runs, the note going to stdin; commands/parity_tests.rs asserts judged == spawned",
  cmd_remove_commit_note: "GitWriter::remove_commit_note_argv builds the line the gate judges and remove_commit_note runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_publish_release: "create_tag_argv and push_tag_argv build the two lines the gate judges, and create_tag_with_policy and push_tag_with_policy run them; commands/parity_tests.rs asserts judged == spawned",
  cmd_checkout_detached: "GitWriter::checkout_detached_argv builds the line the gate judges, and checkout_detached runs that same function's argv",
  cmd_hygiene_execute: "hygiene::execute owns the backend plan and gives its exact argv or file boundary to the command gate; native hygiene tests cover denial, changed plans, exact scope and single use",
  cmd_rebase_interactive: "derives the planned sequence; rebase_planned_commands_* mirror tests cover it",
  cmd_stash_clear: "engine::stash_clear hands the gate each HostCommand value before it runs that same value",
  cmd_stash_bring_back: "engine::stash_clear hands the gate each HostCommand value before it runs that same value",
  cmd_stash_action: "argv built from the selected stash OID at runtime",
  cmd_cherry_pick: "shares replay_argv with the writer, so drift is impossible",
  cmd_revert: "shares replay_argv with the writer, so drift is impossible",
  cmd_bisect_start: "GitWriter::bisect_start_argv builds the git bisect start argv that guard judges and GitWriter::bisect_start runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_reset: "shares reset_argv with the writer, so drift is impossible",
  cmd_set_git_identity: "shares GitWriter::identity_argv with set_identity, so the two judged `git config` lines are the lines that run",
  cmd_auto_fetch: "judges git_writer::AUTO_FETCH_ARGV, the same constant GitWriter::auto_fetch runs",
  cmd_fetch: "GitWriter::fetch_argv builds the exact git fetch argv that guard judges and GitWriter::fetch_with runs",
  cmd_commit_graph_write: "GitWriter::commit_graph_write_argv builds the line the gate judges; commit_graph_write refuses any confirmed argv that is not that line and runs it; commands/parity_tests.rs asserts previewed == judged == spawned",
  cmd_tuning_apply: "storage::repo_tuning::change_argv builds each line the gate judges (cmd_tuning_apply judges every previewed argv before any runs); engine::tuning_apply re-plans, refuses any confirmed list that is not what a fresh plan runs, and spawns only lines is_apply_argv accepts",
  cmd_remote_change: "argv varies by RemoteChange variant",
  cmd_submodule_change: "argv varies by SubmoduleChange variant; a SetUrl that syncs has both its lines judged before the first runs",
  cmd_repo_operation_action: "argv varies by OperationAction variant",
  cmd_github_create_issue: "shells out to gh, not git",
  cmd_github_checkout_pr: "shells out to gh, not git",
  cmd_github_open_pr_worktree: "argv is built in github::pr_worktree and engine::worktree, not git_writer",
  cmd_github_trigger_workflow: "shells out to gh, not git",
  cmd_github_rerun_run: "shells out to gh, not git",
  cmd_github_cancel_run: "shells out to gh, not git",
  cmd_github_set_default_remote: "shells out to gh, not git",
  cmd_github_pr_action: "shells out to gh, not git; github::pr_action_argv builds the argv run_pr_action executes, and the gate judges every github::pr_action_gate_lines: that argv, and for a review sent through the API also the `gh pr review` line that means it",
  cmd_forge_post_note: "posts over HTTPS and runs no process; forge::forge_post_note_argv names the host and project the request goes to",
  cmd_firebase_backends: "shells out to firebase, not git; apphosting::backends_list_argv is the one builder the gate and the executor both read",
  cmd_firebase_rollouts: "shells out to firebase, not git; apphosting::rollouts_list_argv is the one builder the gate and the executor both read",
  cmd_firebase_create_rollout: "shells out to firebase, not git; apphosting::rollout_create_argv is the one builder the gate and the executor both read, and the gate runs before any process is spawned",
  cmd_add_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_remove_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_lock_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_unlock_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_prune_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_move_worktree: "engine::worktree_move builds one HostCommand under the repository's lock, hands its line to the gate and runs the same value",
  cmd_repair_worktree: "engine::worktree_move builds one HostCommand under the repository's lock, hands its line to the gate and runs the same value",
  cmd_worktree_merge_teardown: "worktree merge-teardown argv is built in engine::worktree, not git_writer",
  cmd_deadbranch_clean: "clean_mutation_argv in engine::deadbranch builds each git branch -d/-D and git push --delete; clean_branches_with_gate authorizes every line before the first delete",
  cmd_deadbranch_restore: "restore_backup_with_gate authorizes each git branch <name> <sha> from the backup file before the first restore",
  cmd_restack: "engine::stack_restack::apply hands the gate each HostCommand value before it runs that same value; stack_restack_tests pins their forms and compares shown with run",
  cmd_undo_post_land_restack: "GitWriter::plan_moves builds every argv of the move, the ones that put it back included; the gate judges those HostCommand values and BranchMoves::run runs the same ones",
  cmd_undo_op_snapshot: "GitWriter::undo_op_snapshot_with_gate builds every line it may run (git switch, update-ref --stdin, stash apply) and authorizes all of them before the first change",
  cmd_write_file_content: "writes through the sandbox, gated by path not command",
  cmd_create_file: "creates through the sandbox, gated by path not command",
  cmd_discard_changes: "a file is gated by path not command (covered by file-gate-fidelity-contract); a folder runs engine::discard, which judges every file and the stash argv",
  cmd_discard_changes_batch: "every file is judged by guard_file, and the StashSaveOptions argv that engine::discard runs is judged by guard_argv, before any write; engine/discard_tests.rs asserts the judged line",
  cmd_add_to_gitignore: "writes .gitignore through the sandbox, gated by path not command",
  cmd_discard_selective_patch: "GitWriter::apply_patch_to_worktree_argv builds the git apply argv that guard judges and apply_patch_to_worktree runs, alongside guard_file(..., \"modify\"); commands/parity_tests.rs asserts judged == spawned",
  cmd_undo_selective_discard: "the same builder and writer as cmd_discard_selective_patch, with -R; commands/parity_tests.rs asserts judged == spawned",
  cmd_restore_file_from_commit: "GitWriter::restore_file_from_commit_argv builds the exact git restore argv that guard judges and restore_file_from_commit executes, alongside guard_file(..., \"modify\"); commands/parity_tests.rs asserts judged == spawned",
  cmd_commit: "GitWriter::commit_argv builds the git commit argv that guard judges and GitWriter::commit_inner runs",
  cmd_set_repo_config: "GitWriter::set_repo_config_argv builds the git config --local argv that guard judges and GitWriter::set_repo_config_value executes, for an allowlisted key",
  cmd_unset_repo_config: "GitWriter::unset_repo_config_argv builds the git config --local --unset-all argv that guard judges and GitWriter::unset_repo_config_value executes, for an allowlisted key",
  cmd_launch_mergetool: "GitWriter::launch_mergetool_argv builds the git mergetool argv that guard judges and GitWriter::launch_mergetool executes",
  cmd_save_conflict: "conflict_session::mutation builds argv once for judging and execution; native conflict gate regressions cover hash-object, update-index and denial",
  cmd_move_path: "GitWriter::move_path hands the gate its MovePlan (the git mv argv, or the untracked delete and write) before executing it, so the judged lines are the lines that run",
  cmd_delete_path: "GitWriter::delete_path hands the gate every planned git rm / git clean argv before the first runs",
  cmd_runner_quarantine_accept: "runner::bundle::quarantine_accept hands the gate the one HostCommand update-ref that writes the branch, before it runs that same value; runner_tests pins the judged line",
  cmd_lfs_pull: "engine::lfs::pull_argv builds the git lfs pull argv that run_pull_with hands to the gate before running git_text_network under the repository mutation lock",
  cmd_lfs_track: "engine::lfs::track_argv builds the HostCommand that run_track_with hands to the gate before running the same value under the repository mutation lock",
  cmd_lfs_untrack: "engine::lfs::untrack_argv builds the HostCommand that run_untrack_with hands to the gate before running the same value under the repository mutation lock",
  cmd_lfs_lock: "engine::lfs::lock_argv builds the HostCommand that run_lock_with hands to the gate before running the same value under the repository mutation lock",
  cmd_lfs_unlock: "engine::lfs::unlock_argv builds the HostCommand that run_unlock_with hands to the gate before running the same value under the repository mutation lock",
  cmd_sparse_checkout_set: "engine::sparse_checkout builds set_cone_argv, and disable_argv to undo a failed set, as HostCommand values, hands each to the gate before running git_text under the repository mutation lock and dirty-tree check",
  cmd_sparse_checkout_add: "engine::sparse_checkout builds add_argv, or set_cone_argv when sparse checkout is off, as HostCommand values, hands each to the gate before running git_text under the repository mutation lock and dirty-tree check",
  cmd_sparse_checkout_disable: "engine::sparse_checkout builds disable_argv HostCommand, hands it to the gate before running git_text under the repository mutation lock and dirty-tree check",
});

function production(source: string): string {
  const marker = source.search(/#\[cfg\(test\)\]\s*\nmod tests/);
  return marker === -1 ? source : source.slice(0, marker);
}

/** Body of `fn name`, brace-matched from its signature. */
function fnBody(source: string, name: string): string | null {
  const signature = new RegExp(`fn ${name}\\s*[(<]`).exec(source);
  if (!signature) return null;
  const open = source.indexOf("{", signature.index);
  if (open === -1) return null;
  let depth = 0;
  for (let cursor = open; cursor < source.length; cursor += 1) {
    if (source[cursor] === "{") depth += 1;
    else if (source[cursor] === "}") {
      depth -= 1;
      if (depth === 0) return source.slice(open, cursor + 1);
    }
  }
  return null;
}

const PRODUCTION_COMMANDS = production(COMMANDS);
const PRODUCTION_WRITER = production(WRITER);

const flagsIn = (body: string): string[] =>
  [...new Set([...body.matchAll(/"(-[^"\\]*)"/g)].map((match) => match[1]))].sort();

/**
 * Every literal flag a writer can pass, following `Self::`/`GitWriter::`
 * helpers transitively so a private helper holding the flags (as
 * `commit_inner` does) is not mistaken for a writer that lost them.
 */
function writerFlags(name: string, seen = new Set<string>()): string[] {
  if (seen.has(name)) return [];
  seen.add(name);
  const body = fnBody(PRODUCTION_WRITER, name);
  if (!body) return [];
  const nested = [...body.matchAll(/(?:Self|GitWriter)::(\w+)/g)].flatMap((match) =>
    writerFlags(match[1], seen),
  );
  return [...flagsIn(body), ...nested];
}

interface GuardedCommand {
  name: string;
  gateFlags: string[];
  delegates: string[];
  /** The handler builds no argv: it hands its writer the gate itself. */
  handsGate: boolean;
}

/** The gate handed on as a closure that judges exactly the words it is given. */
const HANDS_GATE = /&mut \|args\| \{\s*fold\.record\(guard_argv\(&repo_path, args\)\?\);\s*Ok\(\(\)\)\s*\}/;

/** `name` and every writer function it hands the gate on to. */
function gatedWriters(name: string, seen = new Set<string>()): string[] {
  const body = fnBody(PRODUCTION_WRITER, name);
  if (seen.has(name) || !body) return [];
  seen.add(name);
  const next = [...body.matchAll(/(?:Self|GitWriter)::(\w+)\([^;]*?\bgate\)/g)].map((match) => match[1]);
  return [name, ...next.flatMap((callee) => gatedWriters(callee, seen))];
}

function literalArgvCommands(): { compared: GuardedCommand[]; derived: string[] } {
  const compared: GuardedCommand[] = [];
  const derived: string[] = [];
  for (const match of PRODUCTION_COMMANDS.matchAll(
    /pub async fn (cmd_\w+)\([^)]*\)\s*->\s*Result<Guarded(?:Op)?</gs,
  )) {
    const name = match[1];
    const body = fnBody(PRODUCTION_COMMANDS, name);
    if (!body) continue;
    const delegates = [
      ...new Set([...body.matchAll(/GitWriter::(\w+)/g)].map((d) => d[1])),
    ].filter((delegate) => fnBody(PRODUCTION_WRITER, delegate) !== null);
    // A literal `"git"` in the body, or `HostCommand::git([…])` with its literal
    // words, is what marks a hand-built argv.
    const handsGate = HANDS_GATE.test(body);
    if (!(/"git"|\bHostCommand::git\(/.test(body) || handsGate) || delegates.length === 0) {
      derived.push(name);
      continue;
    }
    compared.push({ name, gateFlags: flagsIn(body), delegates, handsGate });
  }
  return { compared, derived };
}

describe("the command gate judges the command that actually runs", () => {
  const { compared, derived } = literalArgvCommands();

  it("compares a real share of the guarded commands", () => {
    // Vacuity guard: a parser that silently stopped matching would make every
    // comparison below pass while examining nothing.
    // 14 since cmd_checkout_branch moved to a writer-built argv (DERIVED_ARGV),
    // 8 since the branch, tag and release commands moved to shared builders
    // whose judged == spawned equality commands/parity_tests.rs asserts, and
    // 7 since cmd_stash_pop (the last hand-copied literal) was removed,
    // 6 since cmd_restack stopped showing a rebase line in place of the replay it
    // ran (stack_restack_tests compares what it shows with what it runs), and
    // 5 since cmd_fetch moved to GitWriter::fetch_argv (DERIVED_ARGV).
    expect(compared.length, "no guarded commands were parsed for comparison").toBeGreaterThanOrEqual(5);
    for (const anchor of ["cmd_push", "cmd_quick_commit", "cmd_merge_branch"]) {
      expect(compared.map((c) => c.name), `${anchor} must be compared`).toContain(anchor);
    }
  });

  it("leaves no command silently uncompared", () => {
    // Every command not compared must say why. A new one that cannot be parsed
    // fails here instead of quietly falling out of the contract.
    const undocumented = derived.filter((name) => !(name in DERIVED_ARGV));
    expect(
      undocumented,
      `these guarded commands are neither compared nor documented as derived: ${undocumented.join(", ")}`,
    ).toEqual([]);
  });

  it("gates every firebase command before it spawns, on the argv it will spawn", () => {
    // These commands are in DERIVED_ARGV, which exempts them from the literal
    // comparison above — the argv is built in the firebase module, not spelled
    // out in the handler. An exemption from *comparison* must not become an
    // exemption from *ordering*, so the property that actually protects a
    // Google Cloud project is checked here directly: one builder produces the
    // argv, the gate judges exactly that, and nothing is spawned before it.
    const executors: Record<string, string> = {
      cmd_firebase_backends: "load_backends_report",
      cmd_firebase_rollouts: "load_rollouts_report",
      cmd_firebase_create_rollout: "create_rollout",
    };
    for (const [command, executor] of Object.entries(executors)) {
      const body = fnBody(PRODUCTION_COMMANDS, command);
      expect(body, `${command} must exist`).not.toBeNull();
      // The builder's result is whatever name the handler binds it to; what
      // matters is that the gate and the executor receive that one binding.
      const binding = /let (\w+) =\s*(?:crate::firebase::apphosting::)?\w+_argv\(/.exec(body!);
      expect(binding, `${command} must build its argv through one builder`).not.toBeNull();
      const argv = binding![1];
      const built = binding!.index;
      const gated = body!.indexOf("guard(&repo_path, &refs)?");
      const spawned = body!.indexOf(executor);
      expect(gated, `${command} must hand that argv to the write gate`).toBeGreaterThan(-1);
      expect(spawned, `${command} must call ${executor}`).toBeGreaterThan(-1);
      expect(built, `${command} must build argv before gating it`).toBeLessThan(gated);
      expect(gated, `${command} must gate before it spawns`).toBeLessThan(spawned);
      // The gate judges the builder's value and the executor receives that same
      // value, not a rebuild.
      expect(body, `${command} must derive the judged refs from the built argv`).toMatch(
        new RegExp(`let refs[^=]*=\\s*${argv}\\.iter\\(\\)\\.map\\(String::as_str\\)`),
      );
      expect(body!.slice(spawned), `${command} must run ${executor} on the built argv`).toContain(`&${argv}`);
    }
  });

  it("never lets a firebase command reach production without the gate's verdict", () => {
    // `guard(...)?` — the `?` is the whole protection. Written as
    // `let _ = guard(...)` or with the result ignored, a Blocked verdict would
    // be recorded and then deployed anyway.
    for (const command of [
      "cmd_firebase_backends",
      "cmd_firebase_rollouts",
      "cmd_firebase_create_rollout",
    ]) {
      const body = fnBody(PRODUCTION_COMMANDS, command)!;
      expect(body, `${command} must propagate a refusal`).toContain(
        "let policy = guard(&repo_path, &refs)?;",
      );
    }
  });

  it("conflict transactions gate the argv built by their canonical mutation owner", () => {
    const body = fnBody(PRODUCTION_COMMANDS, "cmd_save_conflict");
    expect(body).not.toBeNull();
    expect(body).toContain("save_conflict_folded(");
    expect(body).toContain("guard_file(&repo_path, file, op)");
    expect(body).toContain("guard_argv(&repo_path, argv)");
    // The shared service hands both judges to the native transaction and
    // propagates a refusal from either before it records a verdict.
    expect(fnBody(PRODUCTION_COMMANDS, "save_conflict_folded")).toContain("conflict_service::save_conflict_with_verdict(");
    const service = readFileSync(new URL("../src-tauri/src/engine/conflict_service.rs", import.meta.url), "utf8");
    const folded = fnBody(service, "save_conflict_with_verdict");
    expect(folded).not.toBeNull();
    expect(folded).toContain("conflict_session::save_with_gate");
    expect(folded).toContain("fold.record(judge_file(file, op)?)");
    expect(folded).toContain("fold.record(judge_command(argv)?)");
    const session = readFileSync(new URL("../src-tauri/src/diff/conflict_session.rs", import.meta.url), "utf8");
    const mutation = fnBody(session, "mutation");
    expect(mutation).not.toBeNull();
    expect(mutation).toContain("judge(&command.line())?");
    expect(mutation).toContain("git_with_index(repo, index, &command.args(), input)");
    expect(mutation).toContain("git_with_stdin(repo, &command.args(), input)");
  });

  it("keeps the derived-argv list free of stale entries", () => {
    // An entry for a command that no longer exists (or is now comparable) would
    // let a real gap hide behind a justification that stopped applying.
    const stale = Object.keys(DERIVED_ARGV).filter((name) => !derived.includes(name));
    expect(stale, `stale derived-argv entries: ${stale.join(", ")}`).toEqual([]);
  });

  it("single-file and batch index commands judge the executor's plan", () => {
    for (const name of ["cmd_stage_file", "cmd_unstage_file", "cmd_change_index", "cmd_intent_to_add"]) {
      const body = fnBody(PRODUCTION_COMMANDS, name);
      expect(body).toContain("GitWriter::change_index_with");
      expect(body).toContain("guard_argv(&repo_path, argv)");
    }
    const chmodBody = fnBody(PRODUCTION_COMMANDS, "cmd_set_executable_mode");
    expect(chmodBody).toContain("GitWriter::set_executable_mode_with");
    expect(chmodBody).toContain("guard_argv(&repo_path, argv)");
    const chmodExecutor = fnBody(PRODUCTION_WRITER, "set_executable_mode_with")!;
    expect(chmodExecutor).toContain('"--cacheinfo".to_string()');
    expect(chmodExecutor).toContain("judge(&GateArgv::plain_line(&args))?");
    expect(chmodExecutor).toContain("git_text(&repo, &args)");
    expect(chmodExecutor.indexOf("judge(&GateArgv::plain_line(&args))?")).toBeLessThan(chmodExecutor.indexOf("git_text(&repo, &args)"));
    const executor = fnBody(PRODUCTION_WRITER, "change_index_with")!;
    // One git process applies the whole selection with its paths on stdin, so
    // what runs is not the judged argv verbatim; it is the same pathspec set.
    // Both the judged lines and the stdin are built from the one `paths` list,
    // and every line is judged before git is started.
    expect(executor).toContain("judge(&GateArgv::plain_line(&args))?");
    expect(executor).toContain("git_with_stdin(&repo, &args, &input)");
    expect(executor.indexOf("judge(&GateArgv::plain_line(&args))?")).toBeLessThan(executor.indexOf("git_with_stdin(&repo, &args, &input)"));
    expect(executor.indexOf("judge(&GateArgv::plain_line(&args))?")).toBeLessThan(executor.indexOf("git_text(&repo, &args)"));
    // The judged lines are the bounded chunks of `paths`; the stdin and the
    // argument-form chunks are the two halves of that same list.
    expect(executor).toContain("index_chunks(&prefix, &paths)");
    expect(executor).toContain("paths.iter().partition(");
    expect(executor).toContain("for path in &plain {");
    expect(executor).toContain("input.extend_from_slice(path.as_bytes())");
    expect(executor).toContain("index_chunks(&prefix, &accented)");
    expect(fnBody(PRODUCTION_WRITER, "index_chunks")).toContain("argv.push(path.clone())");
  });

  it("a writer handed the gate runs only argvs it had judged", () => {
    // The handler builds nothing here, so the comparison is inside the writer:
    // every argv variable given to git must be the one given to the gate, and
    // given to the gate first. commands/parity_tests.rs asserts the same thing
    // of the real spawns.
    const handed = compared.filter((command) => command.handsGate);
    expect(handed.map((command) => command.name)).toContain("cmd_merge_branch");
    for (const command of handed) {
      const writers = command.delegates.flatMap((delegate) => gatedWriters(delegate));
      let runs = 0;
      for (const writer of writers) {
        const body = fnBody(PRODUCTION_WRITER, writer)!;
        for (const run of body.matchAll(/git_text\(&?repo, &(\w+)\)/g)) {
          runs += 1;
          const judged = body.search(new RegExp(`\\bgate\\(&GateArgv::plain_args\\(&${run[1]}\\)\\)`));
          expect(judged, `${command.name}: ${writer} runs \`${run[1]}\` without judging it`).toBeGreaterThan(-1);
          expect(judged, `${command.name}: ${writer} runs \`${run[1]}\` before judging it`).toBeLessThan(run.index);
        }
      }
      expect(runs, `${command.name}: no run line was found to compare`).toBeGreaterThan(0);
      if (command.name === "cmd_merge_branch") {
        // The merge itself, and a squash's merge and commit.
        expect(writers).toEqual(["merge_branch", "squash_merge_locked"]);
        expect(runs).toBe(3);
      }
    }
  });

  it("stash save shares its options with the gate", () => {
    expect(fnBody(PRODUCTION_COMMANDS, "cmd_stash_save")).toContain("options.argv(message.as_deref())");
    expect(fnBody(PRODUCTION_WRITER, "stash_save_with")).toContain("options.argv(message)");
  });

  it.each(literalArgvCommands().compared.map((c) => [c.name, c] as const))(
    "%s declares no flag its writer never passes",
    (_name, command) => {
      const writer = new Set(command.delegates.flatMap((delegate) => writerFlags(delegate)));
      const promised = command.gateFlags.filter((flag) => !writer.has(flag));
      expect(
        promised,
        `${command.name} tells the gate ${promised.join(", ")} but ` +
          `${command.delegates.join("/")} never passes it — the verdict describes a command that does not run`,
      ).toEqual([]);
    },
  );
});
