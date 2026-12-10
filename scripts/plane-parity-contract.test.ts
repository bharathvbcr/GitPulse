import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  canHaveModifiers,
  createSourceFile,
  getModifiers,
  isFunctionDeclaration,
  isIdentifier,
  isInterfaceDeclaration,
  isTypeAliasDeclaration,
  isVariableStatement,
  ScriptTarget,
  SyntaxKind,
} from "typescript";
import { describe, expect, it } from "vitest";
import * as corePlane from "@waylode/core/agents";
import * as desktopPlane from "../src/lib/agents/plane";
import { setSignalledAsksForReader } from "../src/lib/terminal/sessionActivity";

/**
 * Stage 1 parity gate between desktop `src/lib/agents/plane.ts` and shared
 * `packages/waylode-core/src/agents/plane.ts`.
 *
 * `wordDiff`, `paths`, and `vocabulary` are already consolidated in
 * `@waylode/core`. The two `plane.ts` modules still carry a small, known delta
 * (`PlaneSubagent` vs `SubagentSummary`, `CapabilityBadge` / `ApprovalChannel`
 * enrichment, and structural snapshot types) until Stage 2 reconciles them
 * inside `@waylode/core/agents` and deletes `src/lib/agents/plane.ts` along
 * with this temporary contract test.
 *
 * Every allowlisted delta must name an owner and a review date (following the
 * governance pattern in `vitest.config.ts` / `coverage-exclusions-contract`).
 * Adding an unallowlisted export or breaking shared projection/rollup behavior
 * fails CI immediately.
 */

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DESKTOP_PLANE_PATH = path.join(REPO_ROOT, "src", "lib", "agents", "plane.ts");
const CORE_PLANE_PATH = path.join(REPO_ROOT, "packages", "waylode-core", "src", "agents", "plane.ts");

type ExportKind = "const" | "function" | "interface" | "type";

export interface ParityAllowlistEntry {
  readonly name: string;
  readonly owner: string;
  readonly reviewBy: string;
  readonly reason: string;
}

/**
 * Known Stage 1 export deltas (desktop-only).
 * Do not expand without an owner, review date, and Stage 2 reconciliation plan.
 */
const DESKTOP_ONLY_EXPORTS: readonly ParityAllowlistEntry[] = [
  {
    name: "PlaneSubagent",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "Desktop hook-reported subagent shape; reconciled with @waylode/core/protocol SubagentSummary in Stage 2.",
  },
];

/**
 * Known Stage 1 export deltas (core-only).
 * Pure structural snapshot interfaces replacing desktop's `InsightsSnapshot` import.
 */
const CORE_ONLY_EXPORTS: readonly ParityAllowlistEntry[] = [
  {
    name: "PlaneInsightsSnapshot",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "Pure structural snapshot interface replacing desktop InsightsSnapshot import until Stage 2 merge.",
  },
  {
    name: "PlaneLiveSession",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "Pure structural live-session interface replacing desktop InsightsSnapshot import until Stage 2 merge.",
  },
  {
    name: "PlaneWorktreeSummary",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "Pure structural worktree summary interface replacing desktop InsightsSnapshot import until Stage 2 merge.",
  },
];

/**
 * Known Stage 1 projection-output field deltas (core-only fields on projected values).
 * Only these fields are stripped before comparing desktop and core projections.
 */
const CORE_ONLY_ROW_FIELDS: readonly ParityAllowlistEntry[] = [
  {
    name: "approvalChannel",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "CapabilityBadge / ApprovalChannel enrichment on core AgentRow pending Stage 2 desktop adoption.",
  },
  {
    name: "capabilities",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "CapabilitySet enrichment on core AgentRow pending Stage 2 desktop adoption.",
  },
  {
    name: "capabilityBadges",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "CapabilityBadge enrichment on core AgentRow pending Stage 2 desktop adoption.",
  },
  {
    name: "ungated",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "CapabilityBadge ungated convenience flag on core AgentRow pending Stage 2 desktop adoption.",
  },
  {
    name: "queuedSteeringCount",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "CapabilityBadge queued-steering count on core AgentRow pending Stage 2 desktop adoption.",
  },
];

const CORE_ONLY_ROLLUP_FIELDS: readonly ParityAllowlistEntry[] = [
  {
    name: "liveSubagents",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "PlaneSubagent / SubagentSummary rollup count on core AgentRollup pending Stage 2 reconciliation.",
  },
];

const CORE_ONLY_PLANE_FIELDS: readonly ParityAllowlistEntry[] = [
  {
    name: "activeSubagents",
    owner: "bharath",
    reviewBy: "2027-01-31",
    reason: "PlaneSubagent / SubagentSummary total on core AgentPlane pending Stage 2 reconciliation.",
  },
];

const ALL_ALLOWLIST_ENTRIES: readonly ParityAllowlistEntry[] = [
  ...DESKTOP_ONLY_EXPORTS,
  ...CORE_ONLY_EXPORTS,
  ...CORE_ONLY_ROW_FIELDS,
  ...CORE_ONLY_ROLLUP_FIELDS,
  ...CORE_ONLY_PLANE_FIELDS,
];

function extractExports(source: string, fileName: string): Map<string, ExportKind> {
  const parsed = createSourceFile(fileName, source, ScriptTarget.Latest, true);
  const exports = new Map<string, ExportKind>();
  for (const stmt of parsed.statements) {
    const mods = canHaveModifiers(stmt) ? getModifiers(stmt) : undefined;
    const isExport = mods?.some((m) => m.kind === SyntaxKind.ExportKeyword);
    if (!isExport) continue;
    if (isFunctionDeclaration(stmt) && stmt.name) {
      exports.set(stmt.name.text, "function");
    } else if (isInterfaceDeclaration(stmt)) {
      exports.set(stmt.name.text, "interface");
    } else if (isTypeAliasDeclaration(stmt)) {
      exports.set(stmt.name.text, "type");
    } else if (isVariableStatement(stmt)) {
      for (const decl of stmt.declarationList.declarations) {
        if (isIdentifier(decl.name)) exports.set(decl.name.text, "const");
      }
    }
  }
  return exports;
}

function diffExports(
  desktop: ReadonlyMap<string, ExportKind>,
  core: ReadonlyMap<string, ExportKind>,
  desktopAllow: readonly ParityAllowlistEntry[],
  coreAllow: readonly ParityAllowlistEntry[],
): string[] {
  const desktopAllowed = new Set(desktopAllow.map((e) => e.name));
  const coreAllowed = new Set(coreAllow.map((e) => e.name));
  const issues: string[] = [];

  for (const [name, kind] of desktop) {
    const coreKind = core.get(name);
    if (!coreKind) {
      if (!desktopAllowed.has(name)) {
        issues.push(`unallowlisted desktop-only export: ${name} (${kind})`);
      }
    } else if (coreKind !== kind) {
      issues.push(`export kind mismatch for ${name}: desktop=${kind}, core=${coreKind}`);
    }
  }

  for (const [name, kind] of core) {
    if (!desktop.has(name) && !coreAllowed.has(name)) {
      issues.push(`unallowlisted core-only export: ${name} (${kind})`);
    }
  }

  for (const entry of desktopAllow) {
    if (!desktop.has(entry.name) || core.has(entry.name)) {
      issues.push(`stale desktop-only allowlist entry: ${entry.name}`);
    }
  }

  for (const entry of coreAllow) {
    if (!core.has(entry.name) || desktop.has(entry.name)) {
      issues.push(`stale core-only allowlist entry: ${entry.name}`);
    }
  }

  return issues;
}

function validateAllowlist(entries: readonly ParityAllowlistEntry[], nowMs: number): string[] {
  const issues: string[] = [];
  for (const entry of entries) {
    if (!entry.owner.trim()) {
      issues.push(`${entry.name}: missing owner`);
    }
    if (!/^\d{4}-\d{2}-\d{2}$/.test(entry.reviewBy)) {
      issues.push(`${entry.name}: invalid reviewBy date "${entry.reviewBy}"`);
    } else {
      const due = new Date(`${entry.reviewBy}T00:00:00Z`);
      if (Number.isNaN(due.getTime())) {
        issues.push(`${entry.name}: unparseable reviewBy date "${entry.reviewBy}"`);
      } else if (due.getTime() <= nowMs) {
        issues.push(`${entry.name}: reviewBy date ${entry.reviewBy} has passed`);
      }
    }
    if (entry.reason.trim().length < 20) {
      issues.push(`${entry.name}: reason must explain why the delta is temporarily allowlisted`);
    }
  }
  return issues;
}

const CORE_ONLY_ROW_KEYS = new Set(CORE_ONLY_ROW_FIELDS.map((e) => e.name));
const CORE_ONLY_ROLLUP_KEYS = new Set(CORE_ONLY_ROLLUP_FIELDS.map((e) => e.name));
const CORE_ONLY_PLANE_KEYS = new Set(CORE_ONLY_PLANE_FIELDS.map((e) => e.name));

function normalizeCoreRollup(rollup: corePlane.AgentRollup): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(rollup)) {
    if (CORE_ONLY_ROLLUP_KEYS.has(k)) continue;
    out[k] = v;
  }
  return out;
}

function normalizeCoreRow(row: corePlane.AgentRow): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(row)) {
    if (CORE_ONLY_ROW_KEYS.has(k)) continue;
    if (k === "children") {
      out[k] = (v as corePlane.AgentRow[]).map(normalizeCoreRow);
    } else if (k === "rollup") {
      out[k] = normalizeCoreRollup(v as corePlane.AgentRollup);
    } else {
      out[k] = v;
    }
  }
  return out;
}

function normalizeCorePlane(plane: corePlane.AgentPlane): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(plane)) {
    if (CORE_ONLY_PLANE_KEYS.has(k)) continue;
    if (k === "rows" || k === "roots") {
      out[k] = (v as corePlane.AgentRow[]).map(normalizeCoreRow);
    } else {
      out[k] = v;
    }
  }
  return out;
}

function makeWorktree(overrides: Partial<corePlane.PlaneWorktreeSummary> & { path: string }): corePlane.PlaneWorktreeSummary {
  return {
    branch: "main",
    is_detached: false,
    is_main: false,
    dirty_files: 0,
    agent_kind: "",
    session_slug: "",
    operation_kind: "",
    operation_ok: true,
    ...overrides,
  };
}

function makeProbeSnapshot(overrides: Partial<corePlane.PlaneInsightsSnapshot> = {}): corePlane.PlaneInsightsSnapshot {
  return {
    worktrees: {
      ok: true,
      error: "",
      truncated: false,
      items: [],
      ...overrides.worktrees,
    },
    agents: {
      ok: true,
      sessions: 0,
      truncated: false,
      live: { worktrees: [] },
      ...overrides.agents,
    },
    collisions: {
      ok: true,
      error: "",
      unscanned_worktrees: 0,
      failed_worktrees: 0,
      truncated: false,
      items: [],
      ...overrides.collisions,
    },
  };
}

describe("plane.ts parity contract (Stage 1 gate)", () => {
  describe("allowlist governance", () => {
    it("requires every allowlisted delta to carry an owner, future review date, and reason", () => {
      expect(validateAllowlist(ALL_ALLOWLIST_ENTRIES, Date.now())).toEqual([]);
    });

    it("rejects missing owners, expired dates, and empty reasons", () => {
      const issues = validateAllowlist(
        [
          { name: "BadOwner", owner: "", reviewBy: "2027-01-31", reason: "A real explanation of the delta." },
          { name: "Expired", owner: "bharath", reviewBy: "2025-01-01", reason: "A real explanation of the delta." },
          { name: "ShortReason", owner: "bharath", reviewBy: "2027-01-31", reason: "todo" },
        ],
        Date.UTC(2026, 5, 1),
      );
      expect(issues).toEqual([
        "BadOwner: missing owner",
        "Expired: reviewBy date 2025-01-01 has passed",
        "ShortReason: reason must explain why the delta is temporarily allowlisted",
      ]);
    });
  });

  describe("export surface parity", () => {
    const desktopExports = extractExports(readFileSync(DESKTOP_PLANE_PATH, "utf8"), "desktop-plane.ts");
    const coreExports = extractExports(readFileSync(CORE_PLANE_PATH, "utf8"), "core-plane.ts");

    it("finds the shared export surface across both plane.ts files", () => {
      expect(desktopExports.size).toBeGreaterThanOrEqual(30);
      expect(coreExports.size).toBeGreaterThanOrEqual(30);
    });

    it("has zero unallowlisted symbol deltas or kind mismatches between desktop and core plane.ts", () => {
      expect(diffExports(desktopExports, coreExports, DESKTOP_ONLY_EXPORTS, CORE_ONLY_EXPORTS)).toEqual([]);
    });

    it("fails when either side adds an unallowlisted export, changes a kind, or leaves a stale allowlist entry", () => {
      const a = new Map<string, ExportKind>([
        ["projectAgentPlane", "function"],
        ["ExtraDesktop", "interface"],
      ]);
      const b = new Map<string, ExportKind>([
        ["projectAgentPlane", "const"],
        ["ExtraCore", "type"],
      ]);
      const stale: ParityAllowlistEntry[] = [
        { name: "Gone", owner: "bharath", reviewBy: "2027-01-31", reason: "Stale allowlist entry for self-test." },
      ];
      expect(diffExports(a, b, stale, [])).toEqual([
        "export kind mismatch for projectAgentPlane: desktop=function, core=const",
        "unallowlisted desktop-only export: ExtraDesktop (interface)",
        "unallowlisted core-only export: ExtraCore (type)",
        "stale desktop-only allowlist entry: Gone",
      ]);
    });
  });

  describe("constants and helper parity", () => {
    it("matches exported constants and sets exactly", () => {
      expect(corePlane.MAX_AGENT_REPOS).toBe(desktopPlane.MAX_AGENT_REPOS);
      expect(corePlane.MAX_AGENT_ROWS).toBe(desktopPlane.MAX_AGENT_ROWS);
      expect(corePlane.AGENT_COLUMNS).toEqual(desktopPlane.AGENT_COLUMNS);
      expect(corePlane.ATTENTION_REASONS).toEqual(desktopPlane.ATTENTION_REASONS);
      expect([...corePlane.NOTIFICATION_REASONS]).toEqual([...desktopPlane.NOTIFICATION_REASONS]);
      expect([...corePlane.UNREAD_REASONS]).toEqual([...desktopPlane.UNREAD_REASONS]);
    });

    it("matches pure helper functions", () => {
      expect(corePlane.isAgentFilter("attention")).toBe(desktopPlane.isAgentFilter("attention"));
      expect(corePlane.isAgentFilter("invalid")).toBe(desktopPlane.isAgentFilter("invalid"));

      const used = new Set(["row-1", "row-1#2"]);
      expect(corePlane.uniqueRowId("row-1", used)).toBe(desktopPlane.uniqueRowId("row-1", used));

      const term = { label: "Claude Code", repoPath: "/repo", cwd: "/repo/.claude/worktrees/fix" };
      expect(corePlane.terminalInScope(term)).toBe(desktopPlane.terminalInScope(term));
      const shell = { label: "Shell", repoPath: "/repo", cwd: "/repo" };
      expect(corePlane.terminalInScope(shell)).toBe(desktopPlane.terminalInScope(shell));
    });
  });

  describe("projection and rollup parity", () => {
    const paths = { caseInsensitive: false };

    function assertParity(
      label: string,
      input: {
        probes: corePlane.PlaneProbe[];
        terminals: corePlane.PlaneTerminal[];
        tasks: corePlane.TaskProbe | null;
        bellAsks?: boolean;
      },
    ) {
      setSignalledAsksForReader(Boolean(input.bellAsks));
      try {
        const desktopResult = desktopPlane.projectAgentPlane({
          probes: input.probes as unknown as desktopPlane.PlaneProbe[],
          terminals: input.terminals as unknown as desktopPlane.PlaneTerminal[],
          tasks: input.tasks,
          paths,
        });
        const coreResult = corePlane.projectAgentPlane({
          probes: input.probes,
          terminals: input.terminals,
          tasks: input.tasks,
          paths,
          bellAsks: Boolean(input.bellAsks),
        });

        expect(normalizeCorePlane(coreResult), `${label}: projectAgentPlane`).toEqual(desktopResult);
        expect(corePlane.planeHeadline(coreResult, coreResult.shown), `${label}: planeHeadline`).toBe(
          desktopPlane.planeHeadline(desktopResult, desktopResult.shown),
        );
        expect(corePlane.countAgentRows(coreResult.roots), `${label}: countAgentRows`).toBe(
          desktopPlane.countAgentRows(desktopResult.roots),
        );

        const filters: desktopPlane.AgentFilter[] = [
          "all",
          "attention",
          "notifications",
          "gaps",
          "live",
          "parallel",
        ];
        for (const filter of filters) {
          expect(
            corePlane.applyAgentFilter(coreResult.rows, filter).map(normalizeCoreRow),
            `${label}: applyAgentFilter(${filter})`,
          ).toEqual(desktopPlane.applyAgentFilter(desktopResult.rows, filter));
          expect(
            corePlane.applyAgentTree(coreResult.roots, filter).map(normalizeCoreRow),
            `${label}: applyAgentTree(${filter})`,
          ).toEqual(desktopPlane.applyAgentTree(desktopResult.roots, filter));
        }

        const collapsed = new Set<string>();
        expect(
          corePlane.flattenAgentTree(coreResult.roots, collapsed).map((e) => ({
            ...e,
            row: normalizeCoreRow(e.row),
          })),
          `${label}: flattenAgentTree`,
        ).toEqual(desktopPlane.flattenAgentTree(desktopResult.roots, collapsed));

        for (let i = 0; i < desktopResult.roots.length; i += 1) {
          expect(corePlane.rollupSummary(coreResult.roots[i]), `${label}: rollupSummary[${i}]`).toEqual(
            desktopPlane.rollupSummary(desktopResult.roots[i]),
          );
        }
      } finally {
        setSignalledAsksForReader(false);
      }
    }

    it("agrees on an empty plane", () => {
      assertParity("empty", { probes: [], terminals: [], tasks: null });
    });

    it("agrees on checkout + matching live terminal + collision + dirty count", () => {
      const wtPath = "/repos/app/.claude/worktrees/fix-parity";
      assertParity("checkout+terminal", {
        probes: [
          {
            path: "/repos/app",
            label: "app",
            error: "",
            skipped: false,
            skipReason: "",
            snapshot: makeProbeSnapshot({
              worktrees: {
                ok: true,
                error: "",
                truncated: false,
                items: [
                  makeWorktree({ path: "/repos/app", branch: "main", is_main: true, dirty_files: 0 }),
                  makeWorktree({
                    path: wtPath,
                    branch: "claude/fix-parity",
                    dirty_files: 3,
                    agent_kind: "claude",
                    session_slug: "fix-parity",
                  }),
                ],
              },
              agents: { ok: true, sessions: 1, truncated: false, live: { worktrees: [] } },
              collisions: {
                ok: true,
                error: "",
                unscanned_worktrees: 0,
                failed_worktrees: 0,
                truncated: false,
                items: [{ worktrees: [{ path: wtPath }, { path: "/repos/app" }] }],
              },
            }),
          },
        ],
        terminals: [
          {
            key: "term-1",
            repoPath: "/repos/app",
            label: "Claude Code",
            launcher: "claude",
            title: "Fixing parity",
            status: "running",
            sessionId: "sess-1",
            taskRunId: "",
            continuesRunId: "",
            cwd: wtPath,
            attention: "needs-you",
            attentionUrgency: "blocking",
            attentionEvent: "permission_prompt",
            attentionLabel: "Needs your permission",
            attentionDetail: "Allow bash?",
            attentionAt: 1_700_000_000_000,
          },
        ],
        tasks: null,
      });
    });

    it("agrees on task attempt nesting, continuations, and rollups", () => {
      assertParity("task+continuation", {
        probes: [
          {
            path: "/repos/app",
            label: "app",
            error: "",
            skipped: false,
            skipReason: "",
            snapshot: makeProbeSnapshot({
              worktrees: {
                ok: true,
                error: "",
                truncated: false,
                items: [makeWorktree({ path: "/repos/app", branch: "main", is_main: true, dirty_files: 0 })],
              },
            }),
          },
        ],
        terminals: [
          {
            key: "term-cont",
            repoPath: "/repos/app",
            label: "Codex",
            launcher: "codex",
            title: "Follow-up",
            status: "running",
            sessionId: "sess-2",
            taskRunId: "",
            continuesRunId: "run-42",
            cwd: "/repos/app",
            attention: "error",
            attentionUrgency: "error",
            attentionEvent: "error",
            attentionLabel: "Stopped on an error",
            attentionDetail: "Build failed",
            attentionAt: 1_700_000_001_000,
          },
        ],
        tasks: {
          ok: true,
          unread: false,
          error: "",
          complete: true,
          tasks: [
            {
              runId: "run-42",
              title: "Ship parity gate",
              repoPath: "/repos/app",
              cwd: "/repos/app",
              provider: "codex",
              tone: "active",
              disconnected: false,
              unstarted: false,
              pendingCount: 0,
              pendingMore: false,
            },
          ],
        },
      });
    });

    it("agrees on probe gaps (failed, skipped, unread tasks)", () => {
      assertParity("gaps", {
        probes: [
          {
            path: "/repos/failed",
            label: "failed",
            error: "permission denied",
            skipped: false,
            skipReason: "",
            snapshot: null,
          },
          {
            path: "/repos/skipped",
            label: "skipped",
            error: "",
            skipped: true,
            skipReason: "deadline",
            snapshot: null,
          },
        ],
        terminals: [],
        tasks: {
          ok: false,
          unread: true,
          error: "",
          complete: false,
          tasks: [],
        },
      });
    });

    it("agrees on signalled attention with bellAsks off and on", () => {
      const terminal: corePlane.PlaneTerminal = {
        key: "term-bell",
        repoPath: "/repos/app",
        label: "Claude Code",
        launcher: "claude",
        title: "Waiting",
        status: "running",
        sessionId: "sess-bell",
        taskRunId: "",
        continuesRunId: "",
        cwd: "/repos/app",
        attention: "signalled",
        attentionEvent: null,
        attentionLabel: "Bell",
        attentionDetail: null,
        attentionAt: 1_700_000_002_000,
      };
      assertParity("bell-off", { probes: [], terminals: [terminal], tasks: null, bellAsks: false });
      assertParity("bell-on", { probes: [], terminals: [terminal], tasks: null, bellAsks: true });
    });
  });
});
