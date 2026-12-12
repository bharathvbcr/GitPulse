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
  cmd_stash_save: "handler and writer both use StashSaveOptions::argv; native option tests verify staged and untracked behavior",
  cmd_checkout_branch: "GitWriter::checkout_branch_argv builds the line the gate judges; checkout_branch_judged re-derives it under the repository lock and refuses to run if it differs",
  cmd_create_branch: "GitWriter::create_branch_argv builds the line the gate judges and create_branch runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_delete_branch: "GitWriter::delete_branch_argv builds the line the gate judges and delete_branch (and its ledger journal) runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_rename_branch: "GitWriter::rename_branch_argv builds the line the gate judges and rename_branch runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_create_tag: "GitWriter::create_tag_argv builds the line the gate judges and create_tag runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_delete_tag: "GitWriter::delete_tag_argv builds the line the gate judges and delete_tag runs; commands/parity_tests.rs asserts judged == spawned",
  cmd_publish_release: "create_tag_argv and push_tag_argv build the two lines the gate judges, and create_tag and push_tag_with_policy run them; commands/parity_tests.rs asserts judged == spawned",
  cmd_checkout_detached: "GitWriter::checkout_detached_argv builds the line the gate judges, and checkout_detached runs that same function's argv",
  cmd_hygiene_execute: "hygiene::execute owns the backend plan and gives its exact argv or file boundary to the command gate; native hygiene tests cover denial, changed plans, exact scope and single use",
  cmd_rebase_interactive: "derives the planned sequence; rebase_planned_commands_* mirror tests cover it",
  cmd_stash_action: "argv built from the selected stash OID at runtime",
  cmd_cherry_pick: "shares replay_argv with the writer, so drift is impossible",
  cmd_revert: "shares replay_argv with the writer, so drift is impossible",
  cmd_reset: "shares reset_argv with the writer, so drift is impossible",
  cmd_commit: "GitWriter::commit_argv builds the line the gate judges and commit_inner runs, so signing and signoff flags cannot drift",
  cmd_set_git_identity: "shares GitWriter::identity_argv with set_identity, so the two judged `git config` lines are the lines that run",
  cmd_auto_fetch: "judges git_writer::AUTO_FETCH_ARGV, the same constant GitWriter::auto_fetch runs",
  cmd_commit_graph_write: "GitWriter::commit_graph_write_argv builds the line the gate judges; commit_graph_write refuses any confirmed argv that is not that line and runs it; commands/parity_tests.rs asserts previewed == judged == spawned",
  cmd_tuning_apply: "storage::repo_tuning::change_argv builds each line the gate judges (cmd_tuning_apply judges every previewed argv before any runs); engine::tuning_apply re-plans, refuses any confirmed list that is not what a fresh plan runs, and spawns only lines is_apply_argv accepts",
  cmd_remote_change: "argv varies by RemoteChange variant",
  cmd_submodule_change: "argv varies by SubmoduleChange variant",
  cmd_repo_operation_action: "argv varies by OperationAction variant",
  cmd_github_create_issue: "shells out to gh, not git",
  cmd_github_checkout_pr: "shells out to gh, not git",
  cmd_github_open_pr_worktree: "argv is built in github::pr_worktree and engine::worktree, not git_writer",
  cmd_github_trigger_workflow: "shells out to gh, not git",
  cmd_github_rerun_run: "shells out to gh, not git",
  cmd_github_cancel_run: "shells out to gh, not git",
  cmd_github_pr_action: "shells out to gh, not git; github::pr_action_request builds the one argv the gate judges and run_pr_action_with_stdin executes",
  cmd_github_pr_thread_action: "shells out to gh, not git; github::pr_thread_action_request builds the one argv the gate judges and run_gh_api_stdin executes",
  cmd_github_pr_review_mutation: "shells out to gh api graphql, not git; github::pr_review_mutation_argv builds the one argv the gate judges and run_pr_review_mutation executes",
  cmd_firebase_backends: "shells out to firebase, not git; apphosting::backends_list_argv is the one builder the gate and the executor both read",
  cmd_firebase_rollouts: "shells out to firebase, not git; apphosting::rollouts_list_argv is the one builder the gate and the executor both read",
  cmd_firebase_create_rollout: "shells out to firebase, not git; apphosting::rollout_create_argv is the one builder the gate and the executor both read, and the gate runs before any process is spawned",
  cmd_add_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_remove_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_lock_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_unlock_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_prune_worktree: "worktree argv is built in engine::worktree, not git_writer",
  cmd_worktree_merge_teardown: "worktree merge-teardown argv is built in engine::worktree, not git_writer",
  cmd_deadbranch_clean: "clean_mutation_argv in engine::deadbranch builds each git branch -d/-D and git push --delete; clean_branches_with_gate authorizes every line before the first delete",
  cmd_deadbranch_restore: "restore_backup_with_gate authorizes each git branch <name> <sha> from the backup file before the first restore",
  cmd_undo_op_snapshot: "GitWriter::undo_op_snapshot_with_gate authorizes the CAS git update-ref --stdin (and working-tree reset if HEAD moved) argv before writing any ref",
  cmd_write_file_content: "writes through the sandbox, gated by path not command",
  cmd_create_file: "creates through the sandbox, gated by path not command",
  cmd_discard_changes: "gated by path not command; covered by file-gate-fidelity-contract",
  cmd_discard_selective_patch: "GitWriter::apply_patch_to_worktree_argv builds the line the gate judges and apply_patch_to_worktree runs; guard_file judges the target path with the derived create/modify/delete op; commands/parity_tests.rs asserts judged == spawned",
  cmd_save_conflict: "conflict_session::mutation builds argv once for judging and execution; native conflict gate regressions cover hash-object, update-index and denial",
  cmd_move_path: "GitWriter::move_path hands the gate its MovePlan (the git mv argv, or the untracked delete and write) before executing it, so the judged lines are the lines that run",
  cmd_docs_rename: "docs::rename_doc hands the gate the same MovePlan GitWriter::move_path does, through guard_move, plus every path it will rewrite, each judged with guard_file, before it touches the filesystem",
  cmd_delete_path: "GitWriter::delete_path hands the gate every planned git rm / git clean argv before the first runs",
  cmd_bisect_start: "engine::bisect::start_with builds the git bisect start line and hands it to the gate (the `judge` closure) before it spawns; the handler holds no argv",
  cmd_bisect_mark: "engine::bisect::mark_with builds the git bisect good/bad/skip line and judges it before it spawns",
  cmd_bisect_run: "engine::bisect::run_with builds the git bisect run line from the caller's command and judges it before it spawns",
  cmd_bisect_replay: "engine::bisect::replay_with judges the reset and the replay line, each before it runs",
  cmd_bisect_reset: "engine::bisect::reset_with builds the git bisect reset line and judges it before it spawns",
  cmd_forge_pr_action: "shells out to a forge CLI, not git; github::pr_action_argv or forge::forge_pr_action_argv builds the one argv the gate judges and the executor runs",
  cmd_github_set_default_remote: "github::set_default_github_remote_plan builds the command list; every line is judged, then apply_default_github_remote_plan runs that same list",
  cmd_create_dir: "creates through the sandbox, gated by path not command",
  cmd_patch_apply_session: "execute_patch_apply_session judges GitWriter::apply_patch_argv or apply_mailbox_argv, the builders apply_patch_content and apply_mailbox_content run",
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
}

function literalArgvCommands(): { compared: GuardedCommand[]; derived: string[] } {
  const compared: GuardedCommand[] = [];
  const derived: string[] = [];
  for (const match of PRODUCTION_COMMANDS.matchAll(
    /pub async fn (cmd_\w+)\([^)]*\)\s*->\s*Result<Guarded</gs,
  )) {
    const name = match[1];
    const body = fnBody(PRODUCTION_COMMANDS, name);
    if (!body) continue;
    const delegates = [
      ...new Set([...body.matchAll(/GitWriter::(\w+)/g)].map((d) => d[1])),
    ].filter((delegate) => fnBody(PRODUCTION_WRITER, delegate) !== null);
    // A literal `"git"` in the body is what marks a hand-built argv.
    if (!/"git"/.test(body) || delegates.length === 0) {
      derived.push(name);
      continue;
    }
    compared.push({ name, gateFlags: flagsIn(body), delegates });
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
    // 7 since cmd_stash_pop (the last hand-copied literal) was removed, and
    // 6 since cmd_commit moved to the shared GitWriter::commit_argv builder.
    expect(compared.length, "no guarded commands were parsed for comparison").toBeGreaterThanOrEqual(6);
    for (const anchor of ["cmd_push", "cmd_fetch"]) {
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
    expect(body).toContain("guard(&repo_path, argv)");
    // The folded owner hands both judges to the native transaction and
    // propagates a refusal from either before it records a verdict.
    const folded = fnBody(PRODUCTION_COMMANDS, "save_conflict_folded");
    expect(folded).not.toBeNull();
    expect(folded).toContain("conflict_session::save_with_gate");
    expect(folded).toContain("fold.record(judge_file(file, op)?)");
    expect(folded).toContain("fold.record(judge_command(argv)?)");
    const session = readFileSync(new URL("../src-tauri/src/diff/conflict_session.rs", import.meta.url), "utf8");
    const mutation = fnBody(session, "mutation");
    expect(mutation).not.toBeNull();
    expect(mutation).toContain("judge(&argv)?");
    expect(mutation).toContain("git_with_index(repo, index, &argv[1..], input)");
    expect(mutation).toContain("git_with_stdin(repo, &argv[1..], input)");
  });

  it("keeps the derived-argv list free of stale entries", () => {
    // An entry for a command that no longer exists (or is now comparable) would
    // let a real gap hide behind a justification that stopped applying.
    const stale = Object.keys(DERIVED_ARGV).filter((name) => !derived.includes(name));
    expect(stale, `stale derived-argv entries: ${stale.join(", ")}`).toEqual([]);
  });

  it("single-file and batch index commands judge the executor's plan", () => {
    for (const name of ["cmd_stage_file", "cmd_unstage_file", "cmd_change_index"]) {
      const body = fnBody(PRODUCTION_COMMANDS, name);
      expect(body).toContain("GitWriter::change_index_with");
      expect(body).toContain("guard(&repo_path, argv)");
    }
    const executor = fnBody(PRODUCTION_WRITER, "change_index_with")!;
    // One git process applies the whole selection with its paths on stdin, so
    // what runs is not the judged argv verbatim; it is the same pathspec set.
    // Both the judged lines and the stdin are built from the one `paths` list,
    // and every line is judged before git is started.
    expect(executor).toContain("judge(&args)?");
    expect(executor).toContain("git_with_stdin(&repo, &args, &input)");
    expect(executor.indexOf("judge(&args)?")).toBeLessThan(executor.indexOf("git_with_stdin(&repo, &args, &input)"));
    expect(executor.indexOf("judge(&args)?")).toBeLessThan(executor.indexOf("git_text(&repo, &args)"));
    // The judged lines are the bounded chunks of `paths`; the stdin and the
    // argument-form chunks are the two halves of that same list.
    expect(executor).toContain("index_chunks(&prefix, &paths)");
    expect(executor).toContain("paths.iter().partition(");
    expect(executor).toContain("for path in &plain {");
    expect(executor).toContain("input.extend_from_slice(path.as_bytes())");
    expect(executor).toContain("index_chunks(&prefix, &accented)");
    expect(fnBody(PRODUCTION_WRITER, "index_chunks")).toContain("argv.push(path.clone())");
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
