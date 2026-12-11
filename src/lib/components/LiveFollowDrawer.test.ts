import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { projectAgentPlane, type AgentRow, type PlaneProbe } from "../agents/plane";
import type { BrokerSnapshot } from "../agents/broker";
import LiveFollowDrawer, { type LiveFollowTarget } from "./LiveFollowDrawer.svelte";

const MAIN = "/repo/main";
const ALPHA = "/repo/main/.claude/worktrees/alpha";

const brokerFixture: BrokerSnapshot = {
  live: true,
  updatedAtMs: Date.now(),
  sessions: [
    {
      key: "claude:pid:900",
      kind: "claude",
      sessionId: "claude-900",
      pid: 900,
      cwd: ALPHA,
      entrypoint: "cli",
      state: "working",
      startedAtMs: Date.now() - 120_000,
      updatedAtMs: Date.now() - 1_000,
      plan: [
        { id: "1", content: "Inspect broker", status: "completed" },
        { id: "2", content: "Render live hunks", activeForm: "Rendering live hunks", status: "in_progress" },
      ],
      files: [
        {
          path: "src/lib/agents/plane.ts",
          added: 2,
          removed: 1,
          binary: false,
          source: "broker_diff",
          updatedAtMs: Date.now() - 500,
          hunks: [
            {
              oldStart: 10,
              oldLines: 2,
              newStart: 10,
              newLines: 3,
              lines: [" line", "-old", "+new", "+added"],
            },
          ],
        },
      ],
      addedLines: 2,
      removedLines: 1,
    },
    {
      key: "codex:pid:901",
      kind: "codex",
      sessionId: "codex-901",
      pid: 901,
      cwd: ALPHA,
      entrypoint: "cli",
      state: "idle",
      startedAtMs: Date.now() - 60_000,
      updatedAtMs: Date.now() - 2_000,
      plan: [
        { id: "c1", content: "Run cargo check", status: "completed" },
      ],
      files: [
        {
          path: "src-tauri/src/mavi/codex.rs",
          added: 3,
          removed: 0,
          binary: false,
          source: "broker_diff",
          updatedAtMs: Date.now() - 2_000,
          hunks: [
            {
              oldStart: 1,
              oldLines: 0,
              newStart: 1,
              newLines: 3,
              lines: ["+fn a() {}", "+fn b() {}", "+fn c() {}"],
            },
          ],
        },
      ],
      addedLines: 3,
      removedLines: 0,
    },
  ],
};

describe("plane.ts broker enrichment + LiveFollowDrawer", () => {
  it("enriches both parent and child rows with broker plan and unified diff hunks", () => {
    const plane = projectAgentPlane({
      probes: [
        {
          path: MAIN,
          label: "GitPulse",
          error: "",
          skipped: false,
          skipReason: "",
          snapshot: {
            repo_path: MAIN,
            branch: "main",
            branch_ok: true,
            deadline_expired: false,
            duration_ms: 4,
            worktrees: {
              ok: true,
              error: "",
              count: 2,
              scanned: 2,
              dirty: 1,
              dirty_unknown: 0,
              blocked: 0,
              blocked_unknown: 0,
              truncated: false,
              items: [
                { path: MAIN, name: "GitPulse", branch: "main", is_detached: false, is_main: true, is_bare: false, dirty_files: 0, agent_kind: "", session_slug: "", operation_kind: "", operation_ok: true },
                { path: ALPHA, name: "alpha", branch: "agent/alpha", is_detached: false, is_main: false, is_bare: false, dirty_files: 1, agent_kind: "claude", session_slug: "alpha", operation_kind: "", operation_ok: true },
              ],
            },
            agents: {
              ok: true,
              sessions: 2,
              kinds: [{ kind: "claude", sessions: 1 }, { kind: "codex", sessions: 1 }],
              truncated: false,
              live: {
                ok: true,
                sessions: 2,
                kinds: [],
                worktrees: [
                  {
                    path: ALPHA,
                    sessions: [
                      { kind: "claude", pid: 900, entrypoint: "cli", status: "busy", cwd: ALPHA, tree: "session:a" },
                      { kind: "codex", pid: 901, entrypoint: "cli", status: "idle", cwd: ALPHA, tree: "session:a", parent_pid: 900 },
                    ],
                  },
                ],
              },
            },
            changes: { ok: true, error: "", files: 1, staged: 0, unstaged: 1, untracked: 0, conflicted: 0, additions: 2, deletions: 1, churn_warnings: 0, churn_overflowed: false, truncated: false },
            collisions: { ok: true, error: "", overlapping_files: 0, worktrees_involved: 0, scanned_worktrees: 2, unscanned_worktrees: 0, failed_worktrees: 0, truncated: false, items: [], shared_worktree_files: 0, shared_worktrees: [], sessions_ok: true, sessions_error: "" },
            ledger: { recording: true, path: "", dropped: 0, error: "", error_code: "" },
            codeintel: { available: false, db_path: "" },
          } as unknown as NonNullable<PlaneProbe["snapshot"]>,
        },
      ],
      terminals: [],
      tasks: null,
      paths: { caseInsensitive: false },
      broker: brokerFixture,
    });

    const parent = plane.rows.find((r: AgentRow) => r.worktreePath === ALPHA);
    expect(parent).toBeDefined();
    expect(parent?.planSteps).toHaveLength(2);
    expect(parent?.modifiedFiles).toHaveLength(1);
    expect(parent?.addedLines).toBe(2);
    expect(parent?.removedLines).toBe(1);

    expect(parent?.children).toHaveLength(1);
    const child = parent!.children![0]!;
    expect(child.planSteps).toHaveLength(1);
    expect(child.modifiedFiles).toHaveLength(1);
    expect(child.modifiedFiles?.[0]!.path).toBe("src-tauri/src/mavi/codex.rs");
  });

  it("renders LiveFollowDrawer with execution plan, modified files, and unified diff hunks", () => {
    const target: LiveFollowTarget = {
      id: "claude:alpha",
      title: "Claude",
      kindLabel: "Claude",
      checkout: "agent/alpha",
      worktreePath: ALPHA,
      state: "working",
      startedAtMs: Date.now() - 120_000,
      entrypoint: "cli",
      plan: brokerFixture.sessions[0]!.plan,
      files: brokerFixture.sessions[0]!.files,
      addedLines: 2,
      removedLines: 1,
      activeSubagents: [],
    };

    const { body } = render(LiveFollowDrawer, {
      props: {
        brokerLive: true,
        target,
        onClose: () => {},
      },
    });

    expect(body).toContain("Live Follow");
    expect(body).toContain("Local broker · live");
    expect(body).toContain("Execution plan (1 of 2)");
    expect(body).toContain("Inspect broker");
    expect(body).toContain("Rendering live hunks");
    expect(body).toContain("Modified files (1)");
    expect(body).toContain("src/lib/agents/plane.ts");
    expect(body).toContain("+2");
    expect(body).toContain("-1");
  });
});
