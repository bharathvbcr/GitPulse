// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFile } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterAll, describe, expect, it } from "vitest";
import { STRESS_TIMEOUT_MS } from "../src/lib/__tests__/perfBudget";
import {
  DEFAULT_LIB_RS,
  DEFAULT_SRC_DIR,
  ORPHAN_ALLOWLIST,
  UNREACHABLE_WRAPPER_ALLOWLIST,
  allowPermissionFor,
  formatReport,
  parseHostWorkbenchMethods,
  runContractCheck,
  scanAnnotatedCommands,
  scanHostRequestCallSites,
} from "./check-ipc-contract.mjs";

const execFileAsync = promisify(execFile);
const scriptPath = fileURLToPath(new URL("./check-ipc-contract.mjs", import.meta.url));

const tempDirs: string[] = [];

afterAll(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

async function makeTempDir(prefix: string) {
  const dir = await mkdtemp(path.join(tmpdir(), `gitpulse-ipc-${prefix}-`));
  tempDirs.push(dir);
  return dir;
}

async function runScript(args: string[]) {
  try {
    const { stdout } = await execFileAsync(process.execPath, [scriptPath, ...args], {
      cwd: path.dirname(scriptPath),
    });
    return { code: 0, stdout };
  } catch (err) {
    const failure = err as { code?: number | null; stdout?: string };
    return { code: failure.code ?? 1, stdout: failure.stdout ?? "" };
  }
}

function countIn(stdout: string, label: string): number {
  return Number(stdout.match(new RegExp(`${label}\\s*:\\s*(\\d+)`))?.[1]);
}

// Every case here runs the real checker over the whole tree. Under
// `--coverage` the checker module is instrumented too, so these cost ~2x and
// vitest's 5 s default starts failing cases that assert nothing about speed.
// Same budget, and same reason, as `vendor-crates` and `enum-variant`.
describe("check:ipc contract", { timeout: 30_000 }, () => {
  it("passes on the current tree and reports both registry sides", async () => {
    const { code, stdout } = await runScript([]);
    expect(code).toBe(0);

    const count = (label: string) => countIn(stdout, label);
    expect(count("registered handlers")).toBeGreaterThan(0);
    expect(count("invoked commands")).toBeGreaterThan(0);
    expect(count("missing commands")).toBe(0);
    expect(count("orphaned handlers")).toBe(0);
    expect(count("allowed Rust-only")).toBe(Object.keys(ORPHAN_ALLOWLIST).length);
    expect(count("unreachable invoked")).toBe(0);
    expect(count("allowed unreachable")).toBe(Object.keys(UNREACHABLE_WRAPPER_ALLOWLIST).length);
    expect(stdout).toMatch(/OK: IPC contract holds/);
  });

  it("fails when the frontend invokes a command the backend never registered", async () => {
    const dir = await makeTempDir("missing");
    // Deliberately outside src/: proves the checker catches drift wherever a
    // scan root points, without touching tracked frontend sources.
    await writeFile(
      path.join(dir, "scratch.ts"),
      'import { invoke } from "@tauri-apps/api/core";\nawait invoke("cmd_does_not_exist");\n',
    );
    const { code, stdout } = await runScript(["--extra-dir", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/cmd_does_not_exist/);
    expect(stdout).toMatch(/FAIL: IPC contract violated/);
  });

  it("fails when a registered handler has no frontend caller", async () => {
    const dir = await makeTempDir("orphan");
    const libSource = await readFile(DEFAULT_LIB_RS, "utf8");
    const seeded = libSource.replace(
      "            cmd_resolve_git_root,",
      "            cmd_resolve_git_root,\n            cmd_zzz_unwired_handler,",
    );
    expect(seeded).toContain("cmd_zzz_unwired_handler");
    const libCopy = path.join(dir, "lib.rs");
    await writeFile(libCopy, seeded);

    const { code, stdout } = await runScript(["--lib", libCopy]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/orphaned handlers\s*:\s*1/);
    expect(stdout).toMatch(/cmd_zzz_unwired_handler/);
  });

  it("resolves same-file const command names, and fails closed on ones it cannot", async () => {
    const resolvable = await makeTempDir("dynamic-ok");
    await writeFile(
      path.join(resolvable, "dynamic.ts"),
      'import { invoke } from "@tauri-apps/api/core";\nconst CMD_RESOLVE = "cmd_resolve_git_root";\nawait invoke(CMD_RESOLVE);\n',
    );
    const ok = await runScript(["--extra-dir", resolvable]);
    expect(ok.code).toBe(0);
    expect(ok.stdout).not.toMatch(/manual-review sites\s*:\s*[1-9]/);

    const unresolvable = await makeTempDir("dynamic-bad");
    await writeFile(
      path.join(unresolvable, "dynamic.ts"),
      'import { invoke } from "@tauri-apps/api/core";\nconst name = computeName();\nawait invoke(name);\n',
    );
    const bad = await runScript(["--extra-dir", unresolvable]);
    expect(bad.code).toBe(1);
    expect(bad.stdout).toMatch(/manual-review sites\s*:\s*1/);
    expect(bad.stdout).toMatch(/could not be resolved locally/);
    // Two full checker runs at ~2.3s each sit right on vitest's 5s default, so
    // this failed intermittently under load — a flaky gate, which is a gate
    // people learn to ignore. Same budget the five-run test above already uses.
  }, STRESS_TIMEOUT_MS);

  it("recognizes invoke calls whose generic argument nests one level deep", async () => {
    // Regression: `invoke<Guarded<string>>("cmd_…")` used to be invisible to
    // the scanner (the old regex could not span the nested `>`), so real call
    // sites silently vanished and their handlers read as orphaned.
    const nested = await makeTempDir("generic-nested");
    await writeFile(
      path.join(nested, "nested.ts"),
      'import { invoke } from "@tauri-apps/api/core";\n'
        + 'interface Guarded<T> { output: T }\n'
        + 'const r = invoke<Guarded<string>>("cmd_github_cancel_run", { runId: 1 });\n'
        + 'const s = await invoke<Guarded<Guarded<string>>>("cmd_github_rerun_run", { runId: 2 });\n'
        + 'const t = await invoke<Guarded<Guarded<string[]>>>("cmd_github_checkout_pr", { number: 3 });\n'
        + 'console.log(r, s, t);\n',
    );
    const ok = await runScript(["--extra-dir", nested]);
    expect(ok.code).toBe(0);
    expect(ok.stdout).not.toMatch(/orphaned handlers\s*:\s*[1-9]/);
    expect(ok.stdout).not.toMatch(/manual-review sites\s*:\s*[1-9]/);

    // One level of nesting is fully scanned: an unregistered command behind
    // a nested-generic invoke still fails loudly as a missing command.
    const tooDeep = await makeTempDir("generic-too-deep");
    await writeFile(
      path.join(tooDeep, "deep.ts"),
      'import { invoke } from "@tauri-apps/api/core";\n'
        + 'type D<A> = A;\n'
        + 'await invoke<D<string>>("cmd_definitely_not_registered_xyz");\n',
    );
    const deep = await runScript(["--extra-dir", tooDeep]);
    expect(deep.code).toBe(1);
    expect(deep.stdout).toMatch(/missing commands\s*:\s*1/);
    expect(deep.stdout).toMatch(/cmd_definitely_not_registered_xyz/);

    // Arbitrarily deep nesting must stay visible too: depth-counted bracket
    // matching, not a fixed nesting budget. An unregistered name behind three
    // levels still fails loudly.
    const triple = await makeTempDir("generic-triple");
    await writeFile(
      path.join(triple, "triple.ts"),
      'import { invoke } from "@tauri-apps/api/core";\n'
        + 'interface Guarded<T> { output: T }\n'
        + 'const t = invoke<Guarded<Guarded<string[]>>>("cmd_definitely_not_registered_triple");\n'
        + 'console.log(t);\n',
    );
    const tripleRun = await runScript(["--extra-dir", triple]);
    expect(tripleRun.code).toBe(1);
    expect(tripleRun.stdout).toMatch(/missing commands\s*:\s*1/);
    expect(tripleRun.stdout).toMatch(/cmd_definitely_not_registered_triple/);

    // Generics may span lines (object-typed payloads read better that way):
    // an unregistered command behind a multi-line generic still fails loudly.
    const multiline = await makeTempDir("generic-multiline");
    await writeFile(
      path.join(multiline, "multiline.ts"),
      'import { invoke } from "@tauri-apps/api/core";\n'
        + 'const res = await invoke<{\n'
        + '  stdout_tail: string;\n'
        + '  exit_code: number | null;\n'
        + '}>("cmd_definitely_not_registered_multiline", {});\n'
        + 'console.log(res);\n',
    );
    const multilineRun = await runScript(["--extra-dir", multiline]);
    expect(multilineRun.code).toBe(1);
    expect(multilineRun.stdout).toMatch(/missing commands\s*:\s*1/);
    expect(multilineRun.stdout).toMatch(/cmd_definitely_not_registered_multiline/);

    // String contents are opaque: a `<` inside a literal must not open a
    // span that blanks later call sites.
    const quoted = await makeTempDir("generic-quoted");
    await writeFile(
      path.join(quoted, "quoted.ts"),
      'import { invoke } from "@tauri-apps/api/core";\n'
        + 'const hint = "use x<y then z>w";\n'
        + 'await invoke("cmd_resolve_git_root", {});\n'
        + 'await invoke("cmd_definitely_not_registered_quoted", {});\n'
        + 'console.log(hint);\n',
    );
    const quotedRun = await runScript(["--extra-dir", quoted]);
    expect(quotedRun.code).toBe(1);
    // Only the genuinely unregistered command fails; the registered one
    // beside it proves the string's stray brackets hid nothing.
    expect(quotedRun.stdout).toMatch(/missing commands\s*:\s*1/);
    expect(quotedRun.stdout).toMatch(/cmd_definitely_not_registered_quoted/);
  }, STRESS_TIMEOUT_MS);

  it("scans this repo's real src and src-tauri paths by default", () => {
    expect(DEFAULT_LIB_RS).toMatch(/[\\/]src-tauri[\\/]src[\\/]lib\.rs$/);
    expect(DEFAULT_SRC_DIR).toMatch(/[\\/]src$/);
  });

  it("fails with a clean usage error when a value flag has no value", async () => {
    let stderr = "";
    try {
      await execFileAsync(process.execPath, [scriptPath, "--lib"], {
        cwd: path.dirname(scriptPath),
      });
      throw new Error("expected nonzero exit");
    } catch (err) {
      const failure = err as { code?: number | null; stderr?: string; message: string };
      if (failure.code === undefined) throw err; // our own sentinel
      expect(failure.code).toBe(2);
      stderr = failure.stderr ?? "";
    }
    expect(stderr).toMatch(/--lib requires a value/);
    // Not a raw Node internals dump.
    expect(stderr).not.toMatch(/paths\[0\]|TypeError/);
  });

  it("does not count lookalike invoke callees as invocation sites", async () => {
    const srcDir = await makeTempDir("anchor-src");
    await writeFile(
      path.join(srcDir, "caller.ts"),
      [
        'import { invoke } from "@tauri-apps/api/core";',
        'function safeInvoke(cmd: string) { return cmd; }',
        'safeInvoke("cmd_phantom");',
        "",
      ].join("\n"),
    );
    // Run against the real tree plus one extra dir whose only "call site"
    // goes through a non-invoke alias. Unanchored matching would record
    // `cmd_phantom` as invoked-but-unregistered and blow up the
    // missing-commands ledger.
    const ok = await runScript(["--extra-dir", srcDir]);
    expect(ok.code).toBe(0);
    expect(ok.stdout).not.toMatch(/missing commands\s*:\s*[1-9]/);

    // Control: the same command through the real invoke DOES trip the check.
    await writeFile(
      path.join(srcDir, "caller.ts"),
      'import { invoke } from "@tauri-apps/api/core";\nawait invoke("cmd_phantom");\n',
    );
    const bad = await runScript(["--extra-dir", srcDir]);
    expect(bad.code).toBe(1);
    expect(bad.stdout).toMatch(/missing commands\s*:\s*1/);
    // Two checker runs, same reason as above.
  }, STRESS_TIMEOUT_MS);
});

describe("report alignment (A3)", () => {
  it("keeps the metric column aligned regardless of how long the lib label is", () => {
    const result = {
      registeredCount: 95,
      invokedCount: 87,
      siteCount: 106,
      productionFiles: 157,
      orphans: [] as string[],
      missing: [] as string[],
      allowedOrphans: [] as string[],
      staleAllowlist: [] as string[],
      unreachable: [] as { command: string; file: string; line: number; reason: string }[],
      allowedUnreachable: [] as {
        command: string;
        file: string;
        line: number;
        reason: string;
        justification: string;
      }[],
      staleUnreachableAllowlist: [] as { command: string; reason: string }[],
      manualReviews: [] as { file: string; line: number; detail: string }[],
      violations: [] as string[],
      unregistered: [] as string[],
      annotatedCount: 95,
      ungranted: [] as string[] | null,
      hostWorkbench: null,
      ok: true,
    };
    const long = formatReport(result, "a/very/deeply/nested/path/to/src-tauri/src/lib.rs".repeat(3));
    const metricLines = long.split("\n").filter((line) => /^ {2}\S/.test(line) && line.includes(": "));
    const columns = metricLines.map((line) => line.indexOf(": "));
    expect(metricLines.length).toBeGreaterThan(3);
    expect(new Set(columns).size).toBe(1);
  });
});

// Same budget as the first block: these tests also scan the real crate and
// frontend tree, which took 5.2 s against the 5 s default on a macOS runner.
describe("annotated but unregistered commands", { timeout: 30_000 }, () => {
  it("finds every #[tauri::command] in the crate, including async and attribute-separated ones", () => {
    const found = scanAnnotatedCommands([
      fileURLToPath(new URL("../src-tauri/src", import.meta.url)),
    ]);
    // Cross-checked three ways against the real crate: the generate_handler!
    // list, a raw attribute count, and this scanner all report the same total.
    // 262 since the git write-path commands (cmd_auto_fetch,
    // cmd_pull_rebase_config, cmd_git_preflight, cmd_cancel_git_hooks,
    // cmd_git_identity, cmd_set_git_identity) arrived, and 265 since the
    // attempt-review commands (cmd_attempt_review, cmd_attempt_review_record,
    // cmd_review_gate_save) joined them, 266 with cmd_exit_request_answer,
    // 267 with cmd_terminal_detach, 269 with cmd_degraded_subsystems and
    // cmd_daemon_status, and 271 with the worktree-hook approval commands
    // (cmd_preview_worktree_hooks, cmd_approve_worktree_hooks), 274 with
    // the verify-status commands (cmd_verify_status_enabled,
    // cmd_verify_status_save, cmd_verify_status_post), 278 with the
    // host-load commands (cmd_host_load_status, cmd_host_load_terminate_orphan,
    // cmd_host_load_settings, cmd_host_load_settings_save), and 279 with
    // cmd_host_load_admit_anyway, 280 with cmd_terminal_incidents, 281
    // with cmd_verify_commit_signature, 282 with cmd_create_file, 283
    // with cmd_terminal_conversations, 284 with cmd_checkout_detached, and
    // 285 with cmd_terminal_backend, and 288 with the Claude key commands
    // (cmd_claude_key_status, cmd_claude_key_save, cmd_claude_key_delete), then
    // 287 when cmd_stash_pop was removed (UI pops go through cmd_stash_action),
    // then 288 with cmd_adopt_ledger (a person adopts a refused ledger), and
    // 291 with the commit-graph write commands (cmd_commit_graph_write_plan,
    // cmd_commit_graph_write, cmd_commit_graph_write_cancel), and 292 with
    // cmd_terminal_transcript (a session's saved output), and 296 with the Diff
    // view's history rail reads (cmd_get_compare_diff, cmd_get_compare_files,
    // cmd_get_commit_notes, cmd_get_commit_bodies), and 299 with the tuning
    // advisor commands (cmd_tuning_plan, cmd_tuning_apply,
    // cmd_tuning_apply_cancel), and 304 with the Agent Inbox commands
    // (cmd_inbox_read, cmd_inbox_post, cmd_worktree_send_message,
    // cmd_inbox_withdraw, cmd_inbox_decompose_task), and 305 with
    // cmd_github_open_pr_worktree, and 311 with the browser session commands
    // (cmd_browser_open, cmd_browser_set_bounds, cmd_browser_set_visible,
    // cmd_browser_navigate, cmd_browser_go, cmd_browser_close), and 312 with
    // cmd_get_accessibility_display (the system Reduce Transparency setting,
    // which WKWebView cannot read), and 313 with cmd_cancel_read (a read whose
    // callers have all gone is stopped), and 316 with cmd_browser_snapshot,
    // cmd_terminal_save_clipboard_image, and cmd_terminal_read_agent_artifact,
    // and 320 with cmd_browser_snapshot_preview, cmd_browser_inspect_point,
    // cmd_terminal_clipboard_files, and cmd_terminal_listening_ports;
    // `bun run check:ipc`
    // prints all three numbers, so a bump made without re-running it will not
    // agree. 321 with cmd_native_rendering_apply (Liquid Glass and the 120 Hz
    // switch), which main added on top of cmd_cancel_read while the terminal
    // overhaul added its seven; the two counts met when the branch merged. And
    // 322 with cmd_terminal_deliver_peer (wakes a quiescent Antigravity CLI
    // terminal session for a peer message), which the A2A branch added, plus
    // cmd_list_op_snapshots and cmd_undo_op_snapshot (op log undo) and the
    // terminal session-ledger handlers on this tree. 331 with
    // cmd_agent_connect_plan and cmd_agent_connect_apply (Connect your agent)
    // and cmd_storage_stale_worktrees (worktree storage), which met when the
    // storage branch took main. 335 with cmd_manvi_use (the Manvi pane's
    // local/cloud switch, from the Manvi-route AI branch) and
    // cmd_host_load_leases, cmd_host_load_idle and cmd_host_load_park (build
    // slots and idle sessions, from the load-leases branch). 336 with
    // cmd_terminal_set_title (a renamed terminal keeps its title across
    // reloads and restarts), from the terminal landing in e8f7bad9c. 340 with
    // the Manvi system steward's cmd_manvi_steward_status, _save, _set_repo
    // and _run_now. 341 with cmd_open_in_editor (Open in editor, at a line).
    // 344 with cmd_terminal_legacy_hosts, _legacy_kill and _legacy_transcript
    // (sessions an earlier version's terminal host still runs).
    // 350 with the idle memory efficiency and main-window hibernation commands
    // (cmd_webview_idle_hint, cmd_main_hibernate, cmd_main_ready,
    // cmd_idle_memory_status, cmd_idle_memory_settings,
    // cmd_idle_memory_settings_save).
    // 355 with the ten cmd_mavi_* handlers (Mavi: agent conversations over
    // Claude Code's stream-json, locally or through ssh) and
    // cmd_mavi_conversation_check (whether a terminal tab's conversation can
    // continue in Mavi, asked before the tab is ended): 344 + the eleven Mavi
    // handlers. 361 with both: 344 + 6 idle + 11 Mavi. 365 with
    // cmd_browser_discover_local_servers, cmd_list_turn_checkpoints,
    // cmd_diff_turn_checkpoint and cmd_github_pr_diff. 367 with
    // cmd_host_relief_status and cmd_host_relief_request_resume (the memory
    // supervisor's published status, and a person's request to resume what it
    // paused). 369 with cmd_host_relief_request_terminate and
    // cmd_host_relief_request_pause (a person's request to end a paused tree,
    // and to pause one of an agent GitPulse did not launch). 370 with
    // cmd_mavi_close_thread_children (forgetting a Mavi thread closes its
    // terminal children). 371 with cmd_mavi_summarize. 374 after removing
    // the 5 dead uninvoked commands from lib.rs/commands. 376 with
    // cmd_peer_inbox_pending and cmd_peer_set_auto_wake (an agy tab pulls the
    // wakes kept for it, and stores its Auto-wake choice). 366 after removing
    // the 10 uncalled codeintel/devmap/workspace IPC slices. 370 after the
    // Antigravity lane's cmd_inbox_answer, cmd_agent_peers, cmd_agent_handoff
    // and cmd_claim_transfer, without its Labs cloud commands. 376 after
    // merging main-dirty-snapshot-3, which adds cmd_mavi_set_mode,
    // cmd_terminal_grant_to_parent and the terminal console/pool commands.
    // 378 with cmd_features and cmd_features_save (feature enablement, spec 005).
    // 382 after merging feat/transparent-logs, which adds
    // cmd_diagnostic_log_files, cmd_diagnostic_log_forward,
    // cmd_diagnostic_set_detailed and cmd_diagnostic_reveal_logs.
    // 390 with cmd_mods_* (6) and cmd_config_{export,import} (2).
    // 391 with cmd_terminal_local_hostnames (this machine's names for the
    // terminal's OSC 7 host check, spec 004 T-04).
    // 398 with the seven cmd_isolation_* runtime isolation commands
    // (feat/isolation-tiers).
    // 410 with the twelve cmd_awake_* Keep Awake commands (feat/mac-lid-closed).
    // 414 with the four trusted-folder commands (inspect, grant, list, revoke).
    // 415 with cmd_terminal_set_split_child_grid (term/lane-i).
    // 416 with cmd_terminal_publish_split_groups (split peers: a panel publishes
    // which terminal sessions share a split, for the A2A `split:mine` scope).
    // 465 after landing the Primary edition train (land/p7b-audit-fixes) on
    // top of that: its 49 commands are campaigns (cmd_campaign_list, _create,
    // _export_replay), the folder/path target commands (cmd_resolve_path_target,
    // cmd_list_folder_files, cmd_get_folder_file_blob), solo spend
    // (cmd_spend_summary, cmd_spend_breakers_save), multi-forge and trackers
    // (cmd_forge_discover, _load_context, _post_note, cmd_tracker_import_linear,
    // _jira), policy dry runs and capability grants (cmd_policy_dry_run,
    // cmd_create/revoke/list_capability_grant(s)), the BYOK runners
    // (cmd_runner_* including the six remote-host approval and Mac sign-in
    // commands, spec 004 T-17/T-54) and provisioning (cmd_provision_*,
    // cmd_get/save_cloud_vms_config), cmd_export_diagnostics_bundle, best-of-N
    // (cmd_best_of_n_list, _start, _promote), cmd_transcript_fts_search,
    // cmd_mcp_inspector_recent, cmd_custom_launchers_list/_save and
    // cmd_workspace_import_preview. 416 + 49 = 465.
    // 473 with the crash dialog's eight commands: pending, resolve, preflight,
    // post, comment, bundle, and the two safe-mode ones.
    // 471 after Stage 3 native GPUI view migration deleted cmd_lappi_settings
    // and cmd_lappi_settings_save (replaced by crates/waylode-gpui-views).
    // 473 with DiffViewer Git LFS commands: cmd_lfs_read_object_preview and cmd_lfs_pull.
    // 474 with single-file historical restore: cmd_restore_file_from_commit.
    // 481 on main;
    // 483 with Best-of-N verify and compare commands: cmd_best_of_n_verify and cmd_best_of_n_compare.
    // 501 with turn checkpoint and claim guard settings commands.
    // 506 with cmd_verify_tag_signature (plus 4 commands added on main).
    // 510 on main; 512 with cmd_lappi_pr_triage_batch and cmd_plan_wave_batch.
    // 514 with Best-of-N cancel and run-recording commands: cmd_best_of_n_cancel and cmd_best_of_n_record_run.
    // 516 with the land-queue plan preview: cmd_list_conflict_proposals and cmd_worktree_merge_queue_plan.
    // 518 with cmd_auto_resolve_conflict and cmd_auto_resolve_all_conflicts;
    // 519 with cmd_github_pr_check_logs on main.
    // 523 with PR orchestration commands: cmd_github_pr_sync_refs,
    // cmd_github_pr_cluster, cmd_github_pr_plan_dry_run, and
    // cmd_github_pr_execute_plan.
    // 524 with cmd_resolve_repo_paths_batch (the boot coordinator's one-call path resolution).
    // 533 with branch force-move and orphan creation (cmd_force_move_branch,
    // cmd_create_orphan_branch) and the repository config panel (cmd_list_repo_config,
    // cmd_set_repo_config, cmd_unset_repo_config, cmd_read_git_exclude, cmd_write_git_exclude).
    // 535 with cmd_fetch_prune_tags_preview (which tags a pruning fetch would delete)
    // and cmd_host_load_history.
    // 540 with cmd_land_queue_status, cmd_post_land_restacks, cmd_undo_post_land_restack,
    // cmd_acknowledge_post_land_restack and cmd_set_post_land_restack.
    // 542 with cmd_plan_restack and cmd_restack_unavailable, asked before a restack by hand.
    // 535 after pruning 7 commands nothing in the UI reached (cmd_research_runtime_status,
    // cmd_docs_rename, cmd_docs_status, cmd_non_standard_ref_inventory,
    // cmd_isolation_resign_and_push_lane, cmd_best_of_n_record_run, cmd_ledger_status).
    // 536 with cmd_isolation_signing_settings, which fills the signing form.
    // 538 with batch discard and the preview before it (cmd_discard_changes_batch,
    // cmd_preview_discard).
    // 541 with the in-process campaign runner (cmd_campaign_start, cmd_campaign_cancel,
    // cmd_campaign_land).
    expect(found.has("cmd_campaign_start")).toBe(true);
    expect(found.has("cmd_campaign_cancel")).toBe(true);
    expect(found.has("cmd_campaign_land")).toBe(true);
    // 544 with the compiler cache's status, switch and clear (cmd_compiler_cache_*).
    // This is the annotated-command count `bun run check:ipc` reports.
    // 538 with cmd_move_worktree, cmd_repair_worktree and cmd_worktree_repair_preview (which
    // folders a repair would write a `.git` file into).
    // 550 with cmd_stash_clear, cmd_stash_backups and cmd_stash_bring_back.
    // 552 with cmd_browser_settings and cmd_browser_settings_save (whether Browser
    // sessions open any website or local addresses only).
    // 553 with cmd_add_to_gitignore (one rule for the checkout's .gitignore).
    // 555 with cmd_discard_selective_patch and cmd_undo_selective_discard.
    // 556 with cmd_open_popout_window.
    // 557 with cmd_mavi_history (a stopped Mavi thread's saved transcript, read
    // without starting an agent).
    // 558 with cmd_github_pr_page (one page of open, closed or merged pull requests).
    // 559 with cmd_github_pr_timeline, a pull request's conversation.
    // 561 with cmd_github_pr_files and cmd_github_pr_file_diff (a pull request diff
    // too large to load whole, read file by file).
    // 562 with cmd_github_pr_threads, the review threads on its diff.
    // 566 with cmd_runner_quarantine_list, _review, _accept and _reject (work brought
    // back from a runner).
    // 567 with cmd_github_set_default_remote (which GitHub repository a fork checkout uses).
    // 568 with cmd_cancel_clone (stops a running clone).
    // 571 with cmd_init_repo, cmd_default_clone_dir and cmd_preview_clone_destination.
    // 572 with cmd_bisect_start.
    // 573 with cmd_commit_template.
    // 574 with cmd_mavi_set_model (a running thread's model).
    // 577 with cmd_integration_token_status, _save and _delete (forge and tracker
    // tokens in the OS credential store).
    // 578 with cmd_mavi_list_commands.
    // 579 with cmd_github_run_failed_jobs (what failed in one workflow run).
    // 580 with cmd_github_pr_viewed_files (the reader's viewed marks on a pull request).
    // 581 with cmd_set_upstream (which remote branch a local branch tracks).
    // 583 with cmd_push_tag and cmd_delete_remote_tag.
    // 584 with cmd_github_issue_texts (the text of issues added to the task board).
    // 585 with cmd_github_pr_search (pull requests GitHub finds for a search).
    // 586 with cmd_github_review_requests (pull requests waiting for your review).
    // 587 with cmd_get_range_files (the files a branch comparison changes).
    // 589 with cmd_stash_files and cmd_stash_file_diff (a stash entry file by file).
    // 590 with cmd_get_file_history (one file's commits, followed through renames, page by page).
    // 596 with work a Mavi thread hands to other threads (cmd_mavi_delegate,
    // cmd_mavi_delegations, cmd_mavi_delegation_message, cmd_mavi_delegation_stop,
    // cmd_mavi_delegation_deliver and cmd_mavi_delegations_forget).
    // 597 with cmd_runner_rename (a runner's label, without removing it).
    // 598 with cmd_github_pr_conversation (a pull request's comments, reviews and threads).
    // 600 with cmd_enterprise_policy_status and cmd_isolation_signing_log (what an
    // organization's policy decides, and what the signer was asked to sign).
    // 601 with cmd_enterprise_console_open (the policy console, in the browser).
    // 606 with cmd_get_file_preview (tables, notebooks and archive listings) and the four
    // cmd_vscode_extensions_* commands (declarative VS Code extensions).
    // 607 with cmd_check_language_guards (layout checks in the file editor).
    expect(found.has("cmd_init_repo")).toBe(true);
    expect(found.has("cmd_cancel_clone")).toBe(true);
    // 611 with the asset viewer's cmd_inspect_asset, cmd_read_asset_bytes,
    // cmd_read_asset_texture and cmd_read_asset_model.
    // 613 with cmd_palette_files and cmd_palette_warm (the palette's file index).
    // 614 with cmd_mavi_delegate_options (what the delegation form may offer).
    // 615 with cmd_github_write_target (where a write from this checkout goes).
    // 614 without cmd_github_pr_conversation: the timeline read serves the tab.
    // 615 with cmd_spend_breakers_get (the spend caps, with no repository or ledger).
    // 616 with cmd_runner_signin (a terminal tab to sign in to a runner's host).
    // 619 with the setup wizard's other tools: look, install, cancel.
    // 621 with cmd_allow_folder_edits and cmd_write_folder_file (saving in a plain folder).
    // 622 with cmd_ai_review (Review with AI on one diff).
    // 625 with cmd_attempt_ai_review and its _start and _settings_save (AI review of agent runs).
    // 626 with cmd_github_manvi_review (a pull request review by Manvi).
    // 627 with cmd_turn_checkpoint_mavi_save (turn checkpoints of local Mavi threads).
    // 630 with cmd_mavi_schedule_resume and _cancel_resume (go on after a usage limit).
    // 631 with cmd_mavi_manvi_status (whether Manvi can run a thread, and on which model).
    // 634 with cmd_github_pr_commits, _pr_compare and _pr_file_content (a pull request's
    // commits, one commit range, and a file's text for context lines).
    // 638 with cmd_settings_folder_* (settings kept in step through a folder).
    // 640 with cmd_mavi_revoke_rule and cmd_mavi_clear_rules (a thread's session rules).
    // 642 with cmd_mavi_mcp_action and cmd_mavi_mcp_context (the MCP panel of a Mavi thread).
    // 643 with cmd_workspace_import_apply (batch repository validation and MCP import).
    // 646 with cmd_mavi_discover_sessions, cmd_mavi_search_sessions and
    // cmd_mavi_delete_session_index (the index of saved conversations, off by default).
    // 649 with cmd_runner_signin_end (closes the connection a sign-in left open),
    // cmd_auto_verify_status and cmd_auto_verify_save (automatic verification).
    // 653 with cmd_github_pr_templates, cmd_github_pr_fill_from_commits,
    // cmd_github_generate_pr_draft and cmd_github_cross_repo_inbox.
    // 654 with cmd_github_pr_create_check (asked before the head branch is pushed).
    expect(found.has("cmd_github_pr_create_check")).toBe(true);
    // 656 with cmd_mavi_list_remote_files and cmd_mavi_read_remote_file (a remote
    // thread's files, off by default).
    // 657 with cmd_push_destination (where a branch is pushed, named before it is).
    expect(found.has("cmd_push_destination")).toBe(true);
    // 658 with cmd_set_auto_resolve_conflicts (settling conflicts by rule, off by default).
    // 659 with cmd_latest_op_snapshot (names the operation that Undo or Redo takes back).
    expect(found.has("cmd_latest_op_snapshot")).toBe(true);
    expect(found.has("cmd_set_auto_resolve_conflicts")).toBe(true);
    // 661 with cmd_mavi_steer and cmd_mavi_reconnect.
    expect(found.has("cmd_mavi_steer")).toBe(true);
    expect(found.has("cmd_mavi_reconnect")).toBe(true);
    // 663 with cmd_set_commit_note and cmd_remove_commit_note (plain Git commit notes).
    expect(found.has("cmd_set_commit_note")).toBe(true);
    expect(found.has("cmd_remove_commit_note")).toBe(true);
    // 667 with sparse-checkout management (cmd_sparse_checkout_status,
    // cmd_sparse_checkout_set, cmd_sparse_checkout_add, cmd_sparse_checkout_disable).
    expect(found.has("cmd_sparse_checkout_status")).toBe(true);
    expect(found.has("cmd_sparse_checkout_set")).toBe(true);
    expect(found.has("cmd_sparse_checkout_add")).toBe(true);
    expect(found.has("cmd_sparse_checkout_disable")).toBe(true);
    // 669 with cmd_intent_to_add and cmd_set_executable_mode.
    expect(found.has("cmd_intent_to_add")).toBe(true);
    expect(found.has("cmd_set_executable_mode")).toBe(true);
    // 670 with cmd_export_archive (git archive, to a path the native panel picks).
    expect(found.has("cmd_export_archive")).toBe(true);
    // 672 with cmd_list_index_flagged_files and cmd_set_index_flag.
    // 678 with Git LFS status, tracking and locking.
    // 679 with cmd_github_manvi_review_branch (pre-open branch review by Manvi).
    // 680 with cmd_mavi_set_effort (a running thread's reasoning effort).
    expect(found.size).toBe(680);
    expect(found.has("cmd_mavi_set_effort")).toBe(true);
    expect(found.has("cmd_github_manvi_review_branch")).toBe(true);
    expect(found.has("cmd_lfs_status")).toBe(true);
    expect(found.has("cmd_lfs_track")).toBe(true);
    expect(found.has("cmd_lfs_untrack")).toBe(true);
    expect(found.has("cmd_lfs_list_locks")).toBe(true);
    expect(found.has("cmd_lfs_lock")).toBe(true);
    expect(found.has("cmd_lfs_unlock")).toBe(true);
    expect(found.has("cmd_list_index_flagged_files")).toBe(true);
    expect(found.has("cmd_set_index_flag")).toBe(true);
    expect(found.has("cmd_mavi_list_remote_files")).toBe(true);
    expect(found.has("cmd_mavi_read_remote_file")).toBe(true);
    expect(found.has("cmd_runner_signin_end")).toBe(true);
    expect(found.has("cmd_mavi_mcp_action")).toBe(true);
    expect(found.has("cmd_mavi_mcp_context")).toBe(true);
    expect(found.has("cmd_workspace_import_apply")).toBe(true);
    expect(found.has("cmd_github_pr_commits")).toBe(true);
    expect(found.has("cmd_github_pr_compare")).toBe(true);
    expect(found.has("cmd_github_pr_file_content")).toBe(true);
    expect(found.has("cmd_set_task_planned_symbols")).toBe(true);
    expect(found.has("cmd_list_conflict_proposals")).toBe(true);
    expect(found.has("cmd_worktree_merge_queue_plan")).toBe(true);
    expect(found.has("cmd_auto_resolve_conflict")).toBe(true);
    expect(found.has("cmd_auto_resolve_all_conflicts")).toBe(true);
    expect(found.has("cmd_verify_tag_signature")).toBe(true);
    expect(found.has("cmd_github_pr_sync_refs")).toBe(true);
    expect(found.has("cmd_github_pr_cluster")).toBe(true);
    expect(found.has("cmd_github_pr_plan_dry_run")).toBe(true);
    expect(found.has("cmd_github_pr_execute_plan")).toBe(true);
    expect(found.has("cmd_get_mergetool_config")).toBe(true);
    expect(found.has("cmd_launch_mergetool")).toBe(true);
    expect(found.has("cmd_bulk_resolve_conflicts")).toBe(true);
    expect(found.has("cmd_turn_checkpoint_settings")).toBe(true);
    expect(found.has("cmd_turn_checkpoint_settings_save")).toBe(true);
    expect(found.has("cmd_claim_guard_settings")).toBe(true);
    expect(found.has("cmd_claim_guard_settings_save")).toBe(true);
    expect(found.has("cmd_lappi_settings")).toBe(true);
    expect(found.has("cmd_lappi_settings_save")).toBe(true);
    expect(found.has("cmd_lappi_pr_triage")).toBe(true);
    expect(found.has("cmd_boot_snapshot")).toBe(true);
    expect(found.has("cmd_lfs_read_object_preview")).toBe(true);
    expect(found.has("cmd_lfs_pull")).toBe(true);
    expect(found.has("cmd_restore_file_from_commit")).toBe(true);
    expect(found.has("cmd_ledger_sync")).toBe(true);
    expect(found.has("cmd_best_of_n_verify")).toBe(true);
    expect(found.has("cmd_best_of_n_compare")).toBe(true);
    expect(found.has("cmd_best_of_n_cancel")).toBe(true);
    for (const isoCmd of [
      "cmd_isolation_probe_backends",
      "cmd_isolation_audit_devcontainer",
      "cmd_isolation_get_policy",
      "cmd_isolation_set_policy",
      "cmd_isolation_signing_settings",
      "cmd_isolation_enforce_floor",
      "cmd_isolation_reconcile_lanes",
      "cmd_isolation_egress_log",
      "cmd_isolation_signing_log",
    ]) {
      expect(found.has(isoCmd)).toBe(true);
    }
    for (const legacy of ["hosts", "kill", "transcript"]) {
      expect(found.has(`cmd_terminal_legacy_${legacy}`)).toBe(true);
    }
    for (const idleCmd of [
      "cmd_webview_idle_hint",
      "cmd_main_hibernate",
      "cmd_main_ready",
      "cmd_idle_memory_status",
      "cmd_idle_memory_settings",
      "cmd_idle_memory_settings_save",
    ]) {
      expect(found.has(idleCmd)).toBe(true);
    }
    expect(found.has("cmd_mavi_start")).toBe(true);
    expect(found.has("cmd_mavi_set_mode")).toBe(true);
    expect(found.has("cmd_mavi_set_model")).toBe(true);
    expect(found.has("cmd_mavi_summarize")).toBe(true);
    expect(found.has("cmd_mavi_discover_sessions")).toBe(true);
    expect(found.has("cmd_mavi_search_sessions")).toBe(true);
    expect(found.has("cmd_mavi_delete_session_index")).toBe(true);
    expect(found.has("cmd_terminal_set_title")).toBe(true);
    for (const steward of ["status", "save", "set_repo", "run_now"]) {
      expect(found.has(`cmd_manvi_steward_${steward}`)).toBe(true);
    }
    expect(found.has("cmd_manvi_use")).toBe(true);
    expect(found.has("cmd_host_load_leases")).toBe(true);
    expect(found.has("cmd_host_load_idle")).toBe(true);
    expect(found.has("cmd_host_load_park")).toBe(true);
    expect(found.has("cmd_agent_connect_plan")).toBe(true);
    expect(found.has("cmd_agent_connect_apply")).toBe(true);
    expect(found.has("cmd_list_op_snapshots")).toBe(true);
    expect(found.has("cmd_undo_op_snapshot")).toBe(true);
    expect(found.has("cmd_terminal_deliver_peer")).toBe(true);
    expect(found.has("cmd_native_rendering_apply")).toBe(true);
    expect(found.has("cmd_browser_snapshot")).toBe(true);
    expect(found.has("cmd_browser_snapshot_preview")).toBe(true);
    expect(found.has("cmd_browser_inspect_point")).toBe(true);
    expect(found.has("cmd_terminal_save_clipboard_image")).toBe(true);
    expect(found.has("cmd_terminal_clipboard_files")).toBe(true);
    expect(found.has("cmd_terminal_read_agent_artifact")).toBe(true);
    expect(found.has("cmd_terminal_listening_ports")).toBe(true);
    expect(found.has("cmd_terminal_incidents")).toBe(true);
    expect(found.has("cmd_terminal_conversations")).toBe(true);
    expect(found.has("cmd_terminal_backend")).toBe(true);
    expect(found.has("cmd_host_load_admit_anyway")).toBe(true);
    expect(found.has("cmd_repository_trust")).toBe(true);
    expect(found.has("cmd_grant_repository_trust")).toBe(true);
    expect(found.has("cmd_revoke_repository_trust")).toBe(true);
    expect(found.has("cmd_codeintel_search")).toBe(true);
    expect(found.has("cmd_codeintel_impact_at_rung")).toBe(true);
    for (const name of ["cmd_cache_inventory", "cmd_hygiene_prepare", "cmd_hygiene_execute", "cmd_hygiene_cancel"]) {
      expect(found.has(name)).toBe(true);
    }
    expect(found.has("cmd_workbench_request")).toBe(true);
    expect(found.has("cmd_workbench_register_repository")).toBe(true);
    expect(found.has("cmd_workbench_launch_terminal")).toBe(true);
    expect(found.has("cmd_stage_file")).toBe(true);
    for (const [, site] of found) {
      expect(site.file).toMatch(/^src-tauri\/src\//);
      expect(site.line).toBeGreaterThan(0);
    }
  });

  it("reports a command that is annotated but absent from generate_handler!", async () => {
    // This compiles cleanly and was invisible to every gate: the registry does
    // not list it so it is not an orphan, and no frontend calls it so it is
    // not missing. It is a dead IPC entry point.
    const dir = await mkdtemp(path.join(tmpdir(), "gp-unregistered-"));
    tempDirs.push(dir);
    const srcDir = path.join(dir, "src-tauri", "src");
    await mkdir(srcDir, { recursive: true });
    await writeFile(
      path.join(srcDir, "lib.rs"),
      "fn main() {\n  tauri::generate_handler![commands::cmd_live];\n}\n",
    );
    await writeFile(
      path.join(srcDir, "commands.rs"),
      [
        "#[tauri::command]",
        "pub fn cmd_live() -> String { String::new() }",
        "",
        "#[tauri::command(async)]",
        "/// a doc comment between the attribute and the fn",
        "pub async fn cmd_dead(repo: String) -> Result<(), String> { let _ = repo; Ok(()) }",
      ].join("\n"),
    );
    const found = scanAnnotatedCommands([srcDir]);
    expect([...found.keys()].sort()).toEqual(["cmd_dead", "cmd_live"]);

    const frontend = path.join(dir, "src");
    await mkdir(frontend, { recursive: true });
    await writeFile(path.join(frontend, "app.ts"), 'invoke("cmd_live");\n');
    const result = runContractCheck({
      libPath: path.join(srcDir, "lib.rs"),
      srcDirs: [frontend],
    });
    expect(result.ok).toBe(false);
    expect(result.unregistered).toEqual(["cmd_dead"]);
    expect(result.violations.join(" ")).toContain("cmd_dead");
    // The text report must name it, not just the JSON.
    expect(formatReport(result, "lib.rs")).toContain("annotated but never registered");
  });

  it("fails an invoked command the capability file does not grant, and says when it could not check", async () => {
    // build.rs puts every registered command into the ACL; without an
    // allow-cmd-* entry Tauri refuses it for the main window. Eleven Labs
    // commands shipped invoked, registered and ungranted.
    const dir = await mkdtemp(path.join(tmpdir(), "gp-ungranted-"));
    tempDirs.push(dir);
    const srcDir = path.join(dir, "src-tauri", "src");
    await mkdir(srcDir, { recursive: true });
    await writeFile(
      path.join(srcDir, "lib.rs"),
      "fn main() {\n  tauri::generate_handler![commands::cmd_granted, commands::cmd_spend_summary];\n}\n",
    );
    await writeFile(
      path.join(srcDir, "commands.rs"),
      "#[tauri::command]\npub fn cmd_granted() {}\n#[tauri::command]\npub fn cmd_spend_summary() {}\n",
    );
    const frontend = path.join(dir, "src");
    await mkdir(frontend, { recursive: true });
    await writeFile(path.join(frontend, "app.ts"), 'invoke("cmd_granted");\ninvoke("cmd_spend_summary");\n');
    const libPath = path.join(srcDir, "lib.rs");

    // No capability file: the grant check did not run, and the report says so.
    const unchecked = runContractCheck({ libPath, srcDirs: [frontend] });
    expect(unchecked.ungranted).toBeNull();
    expect(formatReport(unchecked, "lib.rs")).toMatch(/ungranted commands\s*: not checked/);

    const capabilities = path.join(dir, "src-tauri", "capabilities");
    await mkdir(capabilities, { recursive: true });
    const write = (permissions: unknown[]) =>
      writeFile(path.join(capabilities, "default.json"), JSON.stringify({ identifier: "default", permissions }));

    await write(["core:default", allowPermissionFor("cmd_granted")]);
    const refused = runContractCheck({ libPath, srcDirs: [frontend] });
    expect(refused.ok).toBe(false);
    expect(refused.ungranted).toEqual(["cmd_spend_summary"]);
    expect(refused.violations.join(" ")).toContain('"allow-cmd-spend-summary"');
    expect(formatReport(refused, "lib.rs")).toContain("ungranted commands:");

    await write(["allow-cmd-granted", { identifier: "allow-cmd-spend-summary" }]);
    const granted = runContractCheck({ libPath, srcDirs: [frontend] });
    expect(granted.ungranted).toEqual([]);
    expect(granted.violations.filter((v) => v.startsWith("ungranted:"))).toEqual([]);
  });

  it("reports multiplexed HostWorkbenchMethod sub-commands over cmd_workbench_request and fails on drift", async () => {
    const real = runContractCheck({ libPath: DEFAULT_LIB_RS, srcDirs: [DEFAULT_SRC_DIR] });
    expect(real.hostWorkbench).not.toBeNull();
    expect(real.hostWorkbench?.declaredCount).toBe(1);
    expect(real.hostWorkbench?.invokedCount).toBe(1);
    expect(real.hostWorkbench?.missing).toEqual([]);
    expect(real.hostWorkbench?.orphans).toEqual([]);
    expect(real.hostWorkbench?.unimplemented).toEqual([]);
    expect(real.hostWorkbench?.unwiredConsumerModules).toEqual([]);
    expect(real.hostWorkbench?.unwiredConsumerMethods).toHaveLength(0);
    expect(formatReport(real, "src-tauri/src/lib.rs")).toContain("workbench sub-commands");

    const parsed = parseHostWorkbenchMethods('export type HostWorkbenchMethod = "a.one" | "b.two";');
    expect([...parsed]).toEqual(["a.one", "b.two"]);

    const dir = await mkdtemp(path.join(tmpdir(), "gp-workbench-drift-"));
    tempDirs.push(dir);
    const srcDir = path.join(dir, "src-tauri", "src");
    const workbenchDir = path.join(dir, "src", "lib", "workbench");
    await mkdir(srcDir, { recursive: true });
    await mkdir(workbenchDir, { recursive: true });
    await writeFile(path.join(srcDir, "lib.rs"), "fn main() {\n  tauri::generate_handler![commands::cmd_workbench_request];\n}\n");
    await writeFile(
      path.join(srcDir, "workbench.rs"),
      '#[tauri::command]\npub fn cmd_workbench_request() {}\nfn dispatch(m: &str) { if m == "a.one" {} }\n',
    );
    await writeFile(
      path.join(workbenchDir, "hostRequest.ts"),
      'export type HostWorkbenchMethod = "a.one" | "b.orphan";\nexport async function hostRequest(m: HostWorkbenchMethod) { return m; }\n',
    );
    await writeFile(
      path.join(workbenchDir, "caller.ts"),
      'import { hostRequest } from "./hostRequest";\nexport async function go(dyn: string) {\n  await hostRequest("a.one");\n  await hostRequest("c.missing");\n  await hostRequest(dyn);\n}\n',
    );
    const scanned = scanHostRequestCallSites([path.join(workbenchDir, "caller.ts")]);
    expect([...scanned.invoked.keys()].sort()).toEqual(["a.one", "c.missing"]);
    expect(scanned.manualReviews).toHaveLength(1);

    const drift = runContractCheck({
      libPath: path.join(srcDir, "lib.rs"),
      srcDirs: [path.join(dir, "src")],
    });
    expect(drift.ok).toBe(false);
    expect(drift.hostWorkbench?.missing).toEqual(["c.missing"]);
    expect(drift.hostWorkbench?.orphans).toEqual(["b.orphan"]);
    expect(drift.hostWorkbench?.unimplemented).toEqual(["b.orphan"]);
    expect(drift.hostWorkbench?.manualReviews).toHaveLength(1);
    const text = formatReport(drift, "lib.rs");
    expect(text).toContain("missing workbench methods:");
    expect(text).toContain("orphaned workbench methods:");
    expect(text).toContain("unimplemented workbench methods:");
  });

  it("fails when a HostWorkbenchMethod consumer module has zero production importers", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "gp-workbench-unwired-"));
    tempDirs.push(dir);
    const srcDir = path.join(dir, "src-tauri", "src");
    const workbenchDir = path.join(dir, "src", "lib", "workbench");
    await mkdir(srcDir, { recursive: true });
    await mkdir(workbenchDir, { recursive: true });
    await writeFile(
      path.join(srcDir, "lib.rs"),
      "fn main() {\n  tauri::generate_handler![commands::cmd_workbench_request];\n}\n",
    );
    await writeFile(
      path.join(srcDir, "workbench.rs"),
      '#[tauri::command]\npub fn cmd_workbench_request() {}\nfn dispatch(m: &str) { if m == "dead.method" {} }\n',
    );
    await writeFile(
      path.join(workbenchDir, "hostRequest.ts"),
      'export type HostWorkbenchMethod = "dead.method";\nexport async function hostRequest(m: HostWorkbenchMethod) { return invoke("cmd_workbench_request", { method: m }); }\n',
    );
    await writeFile(
      path.join(workbenchDir, "deadClient.ts"),
      'import { hostRequest } from "./hostRequest";\nexport async function callDead() { return hostRequest("dead.method"); }\n',
    );

    const unwired = runContractCheck({
      libPath: path.join(srcDir, "lib.rs"),
      srcDirs: [path.join(dir, "src")],
    });
    expect(unwired.ok).toBe(false);
    expect(unwired.hostWorkbench?.declaredCount).toBe(1);
    expect(unwired.hostWorkbench?.invokedCount).toBe(1);
    expect(unwired.hostWorkbench?.missing).toEqual([]);
    expect(unwired.hostWorkbench?.orphans).toEqual([]);
    expect(unwired.hostWorkbench?.unimplemented).toEqual([]);
    expect(unwired.hostWorkbench?.unwiredConsumerMethods).toHaveLength(1);
    expect(unwired.hostWorkbench?.unwiredConsumerMethods[0]?.method).toBe("dead.method");
    expect(unwired.hostWorkbench?.unwiredConsumerModules).toHaveLength(1);
    expect(unwired.violations.some((v) => v.startsWith("workbench-unwired:"))).toBe(true);
    expect(formatReport(unwired, "lib.rs")).toContain("unwired workbench methods:");

    // Once a production module imports the consumer, the contract passes.
    await writeFile(
      path.join(dir, "src", "App.svelte"),
      '<script lang="ts">\nimport { callDead } from "./lib/workbench/deadClient";\nvoid callDead;\n</script>\n',
    );
    const wired = runContractCheck({
      libPath: path.join(srcDir, "lib.rs"),
      srcDirs: [path.join(dir, "src")],
      unreachableAllowlist: {},
    });
    expect(wired.ok).toBe(true);
    expect(wired.hostWorkbench?.unwiredConsumerMethods).toEqual([]);
    expect(wired.hostWorkbench?.unwiredConsumerModules).toEqual([]);
  });
});

describe("invoke call-graph reachability", () => {
  async function makeSyntheticProject(prefix: string, commands: string[]) {
    const dir = await makeTempDir(prefix);
    const rustSrc = path.join(dir, "src-tauri", "src");
    const feSrc = path.join(dir, "src");
    await mkdir(rustSrc, { recursive: true });
    await mkdir(path.join(feSrc, "lib"), { recursive: true });
    await writeFile(
      path.join(rustSrc, "lib.rs"),
      `fn main() {\n  tauri::generate_handler![${commands.map((c) => `commands::${c}`).join(", ")}];\n}\n`,
    );
    await writeFile(
      path.join(rustSrc, "commands.rs"),
      commands.map((c) => `#[tauri::command]\npub fn ${c}() {}\n`).join("\n"),
    );
    return { dir, libPath: path.join(rustSrc, "lib.rs"), feSrc };
  }

  it("fails when an invoke() sits in an unimported wrapper module", async () => {
    const { libPath, feSrc } = await makeSyntheticProject("reach-unimported", ["cmd_dead_mod"]);
    await writeFile(
      path.join(feSrc, "lib", "deadClient.ts"),
      [
        'import { invoke } from "@tauri-apps/api/core";',
        'export function callDead() { return invoke("cmd_dead_mod"); }',
      ].join("\n"),
    );

    const res = runContractCheck({ libPath, srcDirs: [feSrc], unreachableAllowlist: {} });
    expect(res.ok).toBe(false);
    expect(res.unreachable).toHaveLength(1);
    expect(res.unreachable[0]?.command).toBe("cmd_dead_mod");
    expect(res.unreachable[0]?.reason).toContain("0 production importers");
    expect(res.violations.some((v) => v.startsWith('unreachable: "cmd_dead_mod"'))).toBe(true);
    expect(formatReport(res, "lib.rs")).toContain("unreachable invoked commands:");
  });

  it("fails when an exported wrapper in a shared client module has zero production callers", async () => {
    const { libPath, feSrc } = await makeSyntheticProject("reach-unused-export", [
      "cmd_live_op",
      "cmd_dead_op",
    ]);
    await writeFile(
      path.join(feSrc, "lib", "client.ts"),
      [
        'import { invoke } from "@tauri-apps/api/core";',
        'export function liveOp(): Promise<{ ok: boolean }> {',
        '  return invoke("cmd_live_op");',
        "}",
        'export function deadOp(): Promise<{ ok: boolean }> {',
        '  return invoke("cmd_dead_op");',
        "}",
      ].join("\n"),
    );
    await writeFile(
      path.join(feSrc, "App.svelte"),
      '<script lang="ts">\nimport { liveOp } from "./lib/client";\nvoid liveOp();\n</script>\n',
    );

    const res = runContractCheck({ libPath, srcDirs: [feSrc], unreachableAllowlist: {} });
    expect(res.ok).toBe(false);
    expect(res.unreachable.map((u) => u.command)).toEqual(["cmd_dead_op"]);
    expect(res.unreachable[0]?.reason).toContain('exported wrapper "deadOp"');
    expect(res.violations.some((v) => v.startsWith('unreachable: "cmd_dead_op"'))).toBe(true);
  });

  it("passes for wired wrappers imported directly, via barrel index.ts, or in Svelte scripts", async () => {
    const { libPath, feSrc } = await makeSyntheticProject("reach-wired", [
      "cmd_direct",
      "cmd_barrel",
      "cmd_svelte",
    ]);
    await mkdir(path.join(feSrc, "lib", "pkg"), { recursive: true });
    await writeFile(
      path.join(feSrc, "lib", "direct.ts"),
      'import { invoke } from "@tauri-apps/api/core";\nexport const callDirect = () => invoke("cmd_direct");\n',
    );
    await writeFile(
      path.join(feSrc, "lib", "pkg", "impl.ts"),
      'import { invoke } from "@tauri-apps/api/core";\nexport function callBarrel() { return invoke("cmd_barrel"); }\n',
    );
    await writeFile(path.join(feSrc, "lib", "pkg", "index.ts"), 'export * from "./impl";\n');
    await writeFile(
      path.join(feSrc, "lib", "Widget.svelte"),
      '<script lang="ts">\nimport { invoke } from "@tauri-apps/api/core";\nvoid invoke("cmd_svelte");\n</script>\n',
    );
    await writeFile(
      path.join(feSrc, "App.svelte"),
      [
        '<script lang="ts">',
        'import { callDirect } from "./lib/direct";',
        'import { callBarrel } from "./lib/pkg";',
        'import Widget from "./lib/Widget.svelte";',
        "void callDirect; void callBarrel; void Widget;",
        "</script>",
      ].join("\n"),
    );

    const res = runContractCheck({ libPath, srcDirs: [feSrc], unreachableAllowlist: {} });
    expect(res.ok).toBe(true);
    expect(res.unreachable).toEqual([]);
    expect(res.allowedUnreachable).toEqual([]);
  });

  it("fails loudly on stale or empty UNREACHABLE_WRAPPER_ALLOWLIST entries", async () => {
    const { libPath, feSrc } = await makeSyntheticProject("reach-stale-allowlist", [
      "cmd_now_wired",
      "cmd_still_staged",
    ]);
    await writeFile(
      path.join(feSrc, "lib", "wired.ts"),
      'import { invoke } from "@tauri-apps/api/core";\nexport function runWired() { return invoke("cmd_now_wired"); }\n',
    );
    await writeFile(
      path.join(feSrc, "lib", "staged.ts"),
      'import { invoke } from "@tauri-apps/api/core";\nexport function runStaged() { return invoke("cmd_still_staged"); }\n',
    );
    await writeFile(
      path.join(feSrc, "App.svelte"),
      '<script lang="ts">\nimport { runWired } from "./lib/wired";\nvoid runWired();\n</script>\n',
    );

    // Valid allowlist entry passes while the wrapper remains unreachable.
    const valid = runContractCheck({
      libPath,
      srcDirs: [feSrc],
      unreachableAllowlist: { cmd_still_staged: "Tracked under staged feature X." },
    });
    expect(valid.ok).toBe(true);
    expect(valid.allowedUnreachable.map((a) => a.command)).toEqual(["cmd_still_staged"]);

    // Entry for a now-reachable command or a deleted command fails as stale.
    const stale = runContractCheck({
      libPath,
      srcDirs: [feSrc],
      unreachableAllowlist: {
        cmd_still_staged: "Tracked under staged feature X.",
        cmd_now_wired: "Stale: now wired.",
        cmd_deleted_cmd: "Stale: deleted.",
      },
    });
    expect(stale.ok).toBe(false);
    expect(stale.staleUnreachableAllowlist.map((s) => s.command)).toEqual([
      "cmd_deleted_cmd",
      "cmd_now_wired",
    ]);
    expect(stale.violations.some((v) => v.includes('unreachable-allowlist: "cmd_now_wired"'))).toBe(
      true,
    );
    expect(
      stale.violations.some((v) => v.includes('unreachable-allowlist: "cmd_deleted_cmd"')),
    ).toBe(true);
  });
});
