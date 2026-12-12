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
    // 474 with cmd_get_commit_signing_config (active commit-signing config read).
    // 475 with the two turn-checkpoint settings commands:
    // cmd_turn_checkpoint_settings and cmd_turn_checkpoint_settings_save.
    // 478 with the per-repository checkpoint policy and selective restore:
    // cmd_turn_checkpoint_policy, cmd_turn_checkpoint_policy_save and
    // cmd_restore_turn_checkpoint_files.
    // 481 with the three staged browser live-preview editor commands:
    // cmd_browser_apply_edit_batch, cmd_browser_reset_edits, cmd_browser_save_edit_manifest.
    // 482 with cmd_ai_pre_review.
    // 485 with cmd_get_offline_mode, cmd_set_offline_mode, and cmd_fetch_remote_image.
    // 499 after merging the integration lanes: the scanner over the combined
    // crate (both lanes' commands, including ones whose count bumps were not
    // recorded above) reports 499.
    // lane0's own count bumps, recorded on that lane against 473:
    // 475 with the six multi-forge account/context commands (cmd_remote_context,
    // cmd_forge_account_*, cmd_forge_accounts_list) replacing cmd_github_context
    // and the three cmd_forge_discover/_load_context/_post_note commands.
    // 477 with the two GitHub PR review thread commands:
    // cmd_github_pr_review_threads and cmd_github_pr_thread_action.
    // 479 with cmd_github_pr_files and cmd_github_pr_file_patch.
    // 480 with cmd_tracker_save_token for storing Linear/Jira API tokens in OS Keychain.
    // 482 with the forge-agnostic stack sync commands cmd_forge_pr_action and cmd_forge_pr_body.
    // 515 after merging integration lane0 on top of 499: the scanner over the
    // combined crate reports 515 (499 + lane0's 16 net new commands).
    // pairD lane count bumps, recorded on that lane against 473:
    // 476 with Mavi's three rate-limit recovery commands: resume, cancel, set_auto_resume.
    // 477 with cmd_mavi_backends for Mavi multi-backend capability discovery.
    // 478 with cmd_mavi_harnesses for the unified Mavi harness registry.
    // 480 with cmd_mavi_cached_events and cmd_mavi_forget_cache (Mavi replay cache).
    // 481 with cmd_runner_discover_hosts (SSH config and Tailscale host discovery).
    // 548 after merging integration lane pairD on top of 515: the scanner over the
    // combined crate reports 548.
    // 550 with #181's GitHub pending-review commands: cmd_github_pr_review_state
    // and cmd_github_pr_review_mutation.
    // 551 with #567's read-only cmd_preview_turn_checkpoint_restore.
    // 552 with #627's cmd_host_load_cancel_launch (cancel a CLI/MCP ticket in
    // the cross-process launch lease pool; #627's enqueue command was not taken).
    // 553 with #960's cmd_mcp_inspector_stats (MCP inspector latency & per-tool stats).
    // 555 with #964's cmd_spend_breaker_waive and cmd_spend_breaker_revoke_waiver.
    // 560 with #968's five Bisect workspace commands: cmd_bisect_start, _mark,
    // _run, _replay and _reset.
    // 565 with #978's five Patch Drawer commands: cmd_patch_preview_export,
    // _export_folder, _open_session, _close_session and _apply_session.
    // cmd_agent_connect_resolve_conflict (#168's Agent Connect duplicate conflict
    // fix) is already part of the counts above; #168's own bump recorded it as 474
    // against 473.
    // 582 recounted with the scanner over the combined integration crate after
    // #172's follow-up (its cmd_mavi_harnesses, which its own bump recorded as
    // 474 against 473, was already counted above); several merged PRs added
    // commands without recording a bump, so this is a recount, not a sum.
    // 586 recounted after the b2l1 side lane: #1028's cmd_runner_check_target
    // and #1092's read-only cmd_mavi_history (both recorded on that lane), plus
    // cmd_mavi_revert_hunk and #1138's cmd_replace_content (no bump recorded).
    // b2l2 side lane count bumps, recorded on that lane against 565:
    // 568 with #1161's competitor worktree hook importer and inline editor
    // commands: cmd_detect_competitor_hooks, cmd_import_competitor_hooks, and
    // cmd_save_worktree_hooks.
    // 570 with #1197's desktop wayloded supervisor commands (cmd_wayloded_supervise,
    // cmd_wayloded_status).
    // 571 with #1216's cmd_manvi_cancel_action (OS-level cancellation for Manvi actions).
    // 572 with #1154's cmd_github_list_repos (GitHub repository picker in the clone modal).
    // 600 recounted with the scanner after merging the b2l2 side lane on top of
    // 586: that lane adds 14 net new commands (596 on the lane against 582),
    // including the 7 recorded above and #1196's MCP registry / workspace
    // import commands, which recorded no bump.
    // b2l0 side lane count bumps, recorded on that lane against 565:
    // 566 with #1016's cmd_github_pr_commit_diff (per-commit diff in PR Files tab).
    // 567 with #1021's cmd_terminal_supervision_replay (supervision replay buffer).
    // 569 with #1027's paginated reflog (cmd_get_reflog_page).
    // 571 with #1046's cmd_list_turn_checkpoint_files and cmd_diff_turn_checkpoint_file.
    // 572 with #1167's cmd_read_markdown_media (sandboxed local Markdown media).
    // 575 with #1022's cmd_github_pr_timeline, cmd_github_run_jobs and
    // cmd_github_job_log (PR timeline and CI job/step inspector).
    // 610 after merging the b2l0 side lane on top of 600: that lane adds 10
    // net new commands (575 on the lane against 565), recorded above.
    // b3l0 side lane count bumps, recorded on that lane against 565:
    // 566 with cmd_manvi_cancel_action (Coverage run Stop / OS-level cancel),
    // already counted above through #1216. The lane also adds #1244's
    // cmd_mavi_set_model and cmd_mavi_set_effort (live model/effort control)
    // and #1254's cmd_rebase_plan_commits (interactive rebase range), which
    // recorded no bump: 613 after merging the b3l0 side lane on top of 610.
    // This is the annotated-command count `bun run check:ipc` reports.
    expect(found.size).toBe(613);
    expect(found.has("cmd_manvi_cancel_action")).toBe(true);
    expect(found.has("cmd_github_list_repos")).toBe(true);
    for (const waylodedCmd of ["cmd_wayloded_supervise", "cmd_wayloded_status"]) {
      expect(found.has(waylodedCmd)).toBe(true);
    }
    expect(found.has("cmd_github_pr_timeline")).toBe(true);
    expect(found.has("cmd_github_run_jobs")).toBe(true);
    expect(found.has("cmd_github_job_log")).toBe(true);
    expect(found.has("cmd_read_markdown_media")).toBe(true);
    expect(found.has("cmd_list_turn_checkpoint_files")).toBe(true);
    expect(found.has("cmd_diff_turn_checkpoint_file")).toBe(true);
    expect(found.has("cmd_get_reflog_page")).toBe(true);
    expect(found.has("cmd_terminal_supervision_replay")).toBe(true);
    expect(found.has("cmd_github_pr_commit_diff")).toBe(true);
    expect(found.has("cmd_mavi_set_model")).toBe(true);
    expect(found.has("cmd_mavi_set_effort")).toBe(true);
    expect(found.has("cmd_rebase_plan_commits")).toBe(true);
    expect(found.has("cmd_turn_checkpoint_settings")).toBe(true);
    for (const hookCmd of [
      "cmd_detect_competitor_hooks",
      "cmd_import_competitor_hooks",
      "cmd_save_worktree_hooks",
    ]) {
      expect(found.has(hookCmd)).toBe(true);
    }
    expect(found.has("cmd_turn_checkpoint_settings_save")).toBe(true);
    for (const editCmd of [
      "cmd_browser_apply_edit_batch",
      "cmd_browser_reset_edits",
      "cmd_browser_save_edit_manifest",
    ]) {
      expect(found.has(editCmd)).toBe(true);
    }
    for (const offlineCmd of ["cmd_get_offline_mode", "cmd_set_offline_mode", "cmd_fetch_remote_image"]) {
      expect(found.has(offlineCmd)).toBe(true);
    }
    for (const rlCmd of [
      "cmd_mavi_rate_limit_resume",
      "cmd_mavi_rate_limit_cancel",
      "cmd_mavi_rate_limit_set_auto_resume",
    ]) {
      expect(found.has(rlCmd)).toBe(true);
    }
    for (const isoCmd of [
      "cmd_isolation_probe_backends",
      "cmd_isolation_audit_devcontainer",
      "cmd_isolation_get_policy",
      "cmd_isolation_set_policy",
      "cmd_isolation_enforce_floor",
      "cmd_isolation_reconcile_lanes",
      "cmd_isolation_egress_log",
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
    expect(found.has("cmd_mavi_backends")).toBe(true);
    expect(found.has("cmd_mavi_harnesses")).toBe(true);
    expect(found.has("cmd_mavi_summarize")).toBe(true);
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
    expect(found.has("cmd_agent_connect_resolve_conflict")).toBe(true);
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
    // Thirteen methods are multiplexed today. The count is a floor so a new
    // method does not fail here; every declared method must still be invoked.
    expect(real.hostWorkbench?.declaredCount).toBeGreaterThanOrEqual(13);
    expect(real.hostWorkbench?.invokedCount).toBe(real.hostWorkbench?.declaredCount);
    expect(real.hostWorkbench?.missing).toEqual([]);
    expect(real.hostWorkbench?.orphans).toEqual([]);
    expect(real.hostWorkbench?.unimplemented).toEqual([]);
    expect(real.hostWorkbench?.unwiredConsumerModules).toEqual([]);
    expect(real.hostWorkbench?.unwiredConsumerMethods).toEqual([]);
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
    expect(drift.hostWorkbench?.unwiredConsumerModules).toHaveLength(1);
    const text = formatReport(drift, "lib.rs");
    expect(text).toContain("missing workbench methods:");
    expect(text).toContain("orphaned workbench methods:");
    expect(text).toContain("unimplemented workbench methods:");
    expect(text).toContain("unwired workbench methods:");

    // An unwired hostRequest consumer module alone fails runContractCheck,
    // and wiring a production importer makes the check pass.
    const unwiredDir = await mkdtemp(path.join(tmpdir(), "gp-workbench-unwired-"));
    tempDirs.push(unwiredDir);
    const unwiredSrcDir = path.join(unwiredDir, "src-tauri", "src");
    const unwiredWorkbenchDir = path.join(unwiredDir, "src", "lib", "workbench");
    await mkdir(unwiredSrcDir, { recursive: true });
    await mkdir(unwiredWorkbenchDir, { recursive: true });
    await writeFile(
      path.join(unwiredSrcDir, "lib.rs"),
      "fn main() {\n  tauri::generate_handler![commands::cmd_workbench_request];\n}\n",
    );
    await writeFile(
      path.join(unwiredSrcDir, "workbench.rs"),
      '#[tauri::command]\npub fn cmd_workbench_request() {}\nfn dispatch(m: &str) { if m == "a.one" {} }\n',
    );
    await writeFile(
      path.join(unwiredWorkbenchDir, "hostRequest.ts"),
      'export type HostWorkbenchMethod = "a.one";\nexport async function hostRequest(m: HostWorkbenchMethod) { return invoke("cmd_workbench_request", { method: m }); }\n',
    );
    await writeFile(
      path.join(unwiredWorkbenchDir, "deadConsumer.ts"),
      'import { hostRequest } from "./hostRequest";\nexport async function unused() { return hostRequest("a.one"); }\n',
    );

    const unwired = runContractCheck({
      libPath: path.join(unwiredSrcDir, "lib.rs"),
      srcDirs: [path.join(unwiredDir, "src")],
    });
    expect(unwired.ok).toBe(false);
    expect(unwired.hostWorkbench?.missing).toEqual([]);
    expect(unwired.hostWorkbench?.orphans).toEqual([]);
    expect(unwired.hostWorkbench?.unimplemented).toEqual([]);
    expect(unwired.hostWorkbench?.unwiredConsumerModules).toHaveLength(1);
    expect(unwired.hostWorkbench?.unwiredConsumerModules[0]).toContain("deadConsumer.ts");
    expect(unwired.hostWorkbench?.unwiredConsumerMethods).toHaveLength(1);
    expect(unwired.hostWorkbench?.unwiredConsumerMethods[0]?.method).toBe("a.one");
    expect(unwired.violations).toHaveLength(1);
    expect(unwired.violations[0]).toMatch(/^workbench-unwired:/);
    expect(formatReport(unwired, "lib.rs")).toContain("unwired workbench methods:");

    await writeFile(
      path.join(unwiredDir, "src", "App.svelte"),
      '<script lang="ts">\nimport { unused } from "./lib/workbench/deadConsumer";\nvoid unused;\n</script>\n',
    );
    const wired = runContractCheck({
      libPath: path.join(unwiredSrcDir, "lib.rs"),
      srcDirs: [path.join(unwiredDir, "src")],
    });
    expect(wired.ok).toBe(true);
    expect(wired.hostWorkbench?.unwiredConsumerModules).toEqual([]);
    expect(wired.hostWorkbench?.unwiredConsumerMethods).toEqual([]);
    expect(wired.violations).toEqual([]);
  });
});
