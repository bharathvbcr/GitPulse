import { mockIPC } from "@tauri-apps/api/mocks";
import { mount } from "svelte";
import "../src/app.css";
import { hostLoadStatusFixture } from "./hostLoadFixture";
import PopoutHost from "./PopoutHost.svelte";
import { spendSummaryFixture } from "./spendFixture";
import { adoptOutput, emitExit, pushOutput } from "./tauriMocks";

export interface PopoutHarnessState {
  resolveRepoCalls: string[];
  diffCalls: Array<{ repoPath: string; filePath: string; isStaged?: boolean }>;
  spawnCalls: Array<{ id: string; repoPath: string; startDir: string | null }>;
  killedIds: string[];
  detachedIds: string[];
  unexpected: string[];
  crashes: string[];
  pushTerminalOutput: (sessionId: string, text: string) => boolean;
  emitTerminalExit: (sessionId: string, exitCode?: number) => Promise<void>;
}

const DEFAULT_REPO = "/workspace/alpha";
const DIFF_FILE = "src/popout-fixture.ts";
const DIFF_PATCH = [
  `diff --git a/${DIFF_FILE} b/${DIFF_FILE}`,
  `--- a/${DIFF_FILE}`,
  `+++ b/${DIFF_FILE}`,
  "@@ -1,3 +1,3 @@",
  " export const mode = 'popout';",
  "-export const status = 'stale';",
  "+export const status = 'synced';",
  " export const ready = true;",
  "",
].join("\n");

const state: PopoutHarnessState = {
  resolveRepoCalls: [],
  diffCalls: [],
  spawnCalls: [],
  killedIds: [],
  detachedIds: [],
  unexpected: [],
  crashes: [],
  pushTerminalOutput: (sessionId, text) => pushOutput(sessionId, text),
  emitTerminalExit: (sessionId, exitCode = 0) =>
    emitExit(sessionId, {
      exit_code: exitCode,
      signal: "",
      error: null,
      reaped: true,
      ended_by_gitpulse: false,
    }),
};

window.addEventListener("error", (event) => {
  state.crashes.push(event.message || String(event.error));
});
window.addEventListener("unhandledrejection", (event) => {
  state.crashes.push(String(event.reason));
});

const sessions = new Map<string, string>();
let spawnSeq = 0;

function fixtureWorktrees(repoPath: string) {
  return [
    {
      path: repoPath,
      name: repoPath.split("/").pop() || "repo",
      branch: "main",
      head: "a".repeat(40),
      is_main: true,
      is_bare: false,
      is_detached: false,
      is_locked: false,
      is_prunable: false,
      dirty_files: 1,
    },
  ];
}

const ipcHandler = (cmd: string, args: Record<string, unknown> = {}) => {
  switch (cmd) {
    case "cmd_resolve_repo": {
      const repoPath = String(args.repoPath ?? DEFAULT_REPO);
      state.resolveRepoCalls.push(repoPath);
      return { path: repoPath, name: repoPath.split("/").pop() || "repo", is_bare: false };
    }
    case "cmd_get_status":
      return [
        {
          path: DIFF_FILE,
          is_staged: false,
          status_code: "M",
          is_conflicted: false,
          additions: 1,
          deletions: 1,
        },
      ];
    case "cmd_get_file_diff": {
      const repoPath = String(args.repoPath ?? DEFAULT_REPO);
      const filePath = String(args.filePath ?? DIFF_FILE);
      state.diffCalls.push({ repoPath, filePath, isStaged: Boolean(args.isStaged) });
      return { text: DIFF_PATCH, truncated: false };
    }
    case "cmd_get_commit_diff":
      return { text: DIFF_PATCH, truncated: false };
    case "cmd_get_commit_files":
      return [{ path: DIFF_FILE, status_code: "M", additions: 1, deletions: 1 }];
    case "cmd_get_file_content":
      return "export const status = 'synced';\n";
    case "cmd_get_file_blob":
      return {
        path: String(args.filePath ?? DIFF_FILE),
        is_binary: false,
        is_image: false,
        mime: "text/plain",
        text: "export const status = 'synced';\n",
        base64: null,
        invalid_utf8_bytes: 0,
      };
    case "cmd_get_head_id":
      return "0000000000000000000000000000000000000001";
    case "cmd_list_branches":
    case "cmd_list_worktrees":
      return cmd === "cmd_list_worktrees" ? fixtureWorktrees(String(args.repoPath ?? DEFAULT_REPO)) : [];
    case "cmd_worktree_routes":
    case "cmd_ledger_tail":
    case "cmd_terminal_listening_ports":
    case "cmd_terminal_legacy_hosts":
    case "cmd_codeintel_impact_layered_many":
    case "cmd_devmap_preview_many":
      return [];
    case "cmd_list_tags":
      return { tags: [], truncated: false };
    case "cmd_list_remotes":
      return { remotes: [], truncated: false };
    case "cmd_list_submodules":
      return { submodules: [], truncated: false };
    case "cmd_stash_list":
      return { entries: [], truncated: false };
    case "cmd_get_commit_graph":
      return { nodes: [], edges: [], total_commits: 0, truncated: false };
    case "cmd_get_language_stats":
      return { stats: [], truncated: false };
    case "cmd_branch_stats":
      return { updates: [], capped: false, compute_failures: 0, compared_to: "main" };
    case "cmd_workspace_sync":
      return { repos: [] };
    case "cmd_repo_operation":
    case "cmd_watch_repo":
    case "cmd_unwatch_repo":
    case "cmd_set_recent_menu":
    case "cmd_last_fetch_at":
    case "cmd_note_tab_activated":
    case "cmd_pull_rebase_config":
    case "cmd_tool_capability_refresh":
    case "cmd_worktree_task":
    case "cmd_codeintel_cancel":
    case "cmd_terminal_ack":
    case "cmd_terminal_resize":
    case "cmd_terminal_set_title":
    case "cmd_terminal_write":
    case "cmd_cancel_read":
      return null;
    case "cmd_repository_trust": {
      const repoPath = String(args.repoPath ?? DEFAULT_REPO);
      return {
        path: repoPath,
        git_dir: `${repoPath}/.git`,
        common_dir: `${repoPath}/.git`,
        identity: "popout-fixture",
        scope: "repository",
        worktrees: 1,
      };
    }
    case "cmd_devcouncil_init": {
      const repoPath = String(args.repoPath ?? DEFAULT_REPO);
      return {
        repo: repoPath,
        state_dir: `${repoPath}/.devmap`,
        exclude: { status: "already_ignored", source: "harness" },
        workspace_registry: null,
        workspace_reason: null,
        skipped_untrusted: [],
        skipped_unavailable: [],
        devmap_available: false,
      };
    }
    case "cmd_devmap_maybe_refresh":
      return {
        decision: "skip_unavailable",
        facts: { available: false, is_fresh: false, schema_ok: false, already_building: false },
        reason: null,
      };
    case "cmd_codeintel_status":
      return {
        available: false,
        is_fresh: false,
        freshness_reason: null,
        source_freshness: false,
        analyzer_freshness: false,
        pending_count: 0,
        db_path: null,
        generation_id: null,
        total_files: 0,
        total_symbols: 0,
        total_edges: 0,
        reason: "no code index in popout fixture",
      };
    case "cmd_codeintel_symbols_for_file":
      return {
        available: false,
        head_matches: false,
        file_path: String(args.filePath ?? DIFF_FILE),
        requested_head_sha: String(args.headSha ?? ""),
        items: [],
        reason: "no code index in popout fixture",
      };
    case "cmd_codeintel_impact_at_rung":
      return {
        source_freshness: { fresh: null, reason: "popout fixture" },
        available: false,
        reason: "Not indexed in fixture",
        items: [],
        shown: 0,
        total: 0,
        truncated: false,
      };
    case "cmd_external_tools_status":
      return {
        devmap: {
          tool: "devmap",
          installed: false,
          path: null,
          lookup: "missing",
          version: null,
          reason: "not installed in fixture",
          source_checkout: null,
          install_ready: false,
          install_block: "Fixture does not install tools",
          install_command: "",
        },
        manvi: {
          tool: "manvi",
          installed: false,
          path: null,
          lookup: "missing",
          version: null,
          reason: "not installed in fixture",
          source_checkout: null,
          install_ready: false,
          install_block: "Fixture does not install tools",
          install_command: "",
        },
      };
    case "cmd_apple_intelligence_status":
      return {
        compiled: false,
        state: "unsupported_os",
        reason: "not_compiled",
        detail: "Not built into popout fixture.",
      };
    case "cmd_task_view":
      return { available: false, store_path: "", leases: [], error: "" };
    case "cmd_grants_view":
      return { available: false, path: "", grants: [], error: "" };
    case "cmd_github_context":
      return {
        available: false,
        cli_present: false,
        owner: "",
        repo: "",
        pull_requests: [],
        workflow_runs: [],
        issues: [],
        releases: [],
        warnings: [],
        error: null,
      };
    case "cmd_collision_risk":
      return {
        ok: true,
        error: "",
        overlapping_files: 0,
        worktrees_involved: 0,
        scanned_worktrees: 1,
        unscanned_worktrees: 0,
        failed_worktrees: 0,
        truncated: false,
        items: [],
        shared_worktree_files: 0,
        shared_worktrees: [],
        sessions_ok: true,
        sessions_error: "",
      };
    case "cmd_fleet_snapshot":
      return { repos: [], requested: 1, scanned: 0, anchor_epoch: 0, truncated: true, duration_ms: 0 };
    case "cmd_host_load_status":
      return hostLoadStatusFixture();
    case "cmd_terminal_spawn": {
      const id = `popout-term-${++spawnSeq}`;
      const repoPath = String(args.repoPath ?? DEFAULT_REPO);
      adoptOutput(id, args);
      sessions.set(id, repoPath);
      state.spawnCalls.push({
        id,
        repoPath,
        startDir: typeof args.startDir === "string" ? args.startDir : null,
      });
      setTimeout(() => {
        pushOutput(id, `\u001b[32mpopout terminal ready\u001b[0m\r\n${repoPath} $ `);
      }, 40);
      return { id, cwd: repoPath, shell: "/bin/zsh" };
    }
    case "cmd_terminal_sessions":
      return [...sessions.entries()].map(([id, repo]) => ({
        id,
        shell: "/bin/zsh",
        cwd: repo,
        repo,
        launcher: null,
        run_id: null,
        detached: false,
      }));
    case "cmd_terminal_context": {
      const sessionId = String(args.sessionId ?? "");
      const root = sessions.get(sessionId) ?? DEFAULT_REPO;
      return { process: "zsh", busy: false, jobs: false, cwd: root, repo_dir: "" };
    }
    case "cmd_terminal_kill": {
      const sessionId = String(args.sessionId ?? "");
      sessions.delete(sessionId);
      state.killedIds.push(sessionId);
      return null;
    }
    case "cmd_terminal_detach": {
      const sessionId = String(args.sessionId ?? "");
      const kept = sessions.has(sessionId);
      if (kept) state.detachedIds.push(sessionId);
      return kept;
    }
    case "cmd_terminal_session_ledger":
      return { offers: [], reopenable_count: 0, unreadable_count: 0 };
    case "cmd_terminal_local_hostnames":
      return ["popout-fixture.local"];
    case "cmd_terminal_set_split_child_grid":
      return true;
    case "cmd_terminal_publish_split_groups":
      return { sessions: 0, groups: 0, pruned_publishers: 0, dropped_sessions: 0 };
    case "cmd_terminal_backend":
      return { mode: "local", socket: null, connected: true, protocol: 5 };
    case "cmd_list_repo_files":
      return [DIFF_FILE, "README.md"];
    case "cmd_agent_peers":
      return { ok: true, repo_path: String(args.repoPath ?? DEFAULT_REPO), peers: [], handoffs: [] };
    case "cmd_agent_defaults":
      return {
        defaults: { permission: {} },
        modes: ["inspect", "ask", "edit", "auto_review", "preapproved", "bypass"],
        launchers: ["claude", "codex"],
      };
    case "cmd_custom_launchers_list":
      return [];
    case "cmd_features":
      return { overrides: {} };
    case "cmd_spend_summary":
      return spendSummaryFixture(String(args.repoPath ?? DEFAULT_REPO));
    case "cmd_session_alerts_visible":
      return null;
    default:
      state.unexpected.push(cmd);
      return null;
  }
};

mockIPC(ipcHandler as Parameters<typeof mockIPC>[0], { shouldMockEvents: true });

const initialParams = new URLSearchParams(location.search);
const checkMode = initialParams.get("check") === "1";
const reportUrl = initialParams.get("report") ?? "";

const target = document.getElementById("app");
if (!target) throw new Error("Popout harness root #app is missing");

let hostApi: { setRoute: (search: string) => void; getRoute: () => string } | undefined;

mount(PopoutHost, {
  target,
  props: {
    interactive: !checkMode,
    onReady: (api: { setRoute: (search: string) => void; getRoute: () => string }) => {
      hostApi = api;
    },
  },
});

if (checkMode) {
  const { runPopoutChecks } = await import("./popoutChecks");
  await runPopoutChecks({
    state,
    setRoute: (search: string) => {
      if (!hostApi) throw new Error("PopoutHost did not register route controller");
      hostApi.setRoute(search);
    },
    reportUrl,
  });
}
