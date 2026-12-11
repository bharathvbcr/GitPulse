/**
 * Live Agent Following projection for the desktop Agent Control Plane.
 *
 * Unifies concurrent coding agents (PTY terminals, agent worktrees, task runs,
 * and Mavi threads) into scannable cards carrying:
 * - real-time active progress (phase, active step, subagents, recency),
 * - structured execution plans (`TodoWrite`, markdown plan steps, subagents),
 * - live modified-file lists (hook events, claims, Mavi edits, collision rows),
 * - deterministic code-change fingerprints (`fp-xxxxxxxx`), and
 * - cross-worktree / cross-agent collision detection insights.
 */

import type { MaviAgentRow } from "../mavi/agentsRows";
import { collectChanges } from "../mavi/changes";
import { threadProgress } from "../mavi/progress";
import type { MaviSummary, ThreadState, ToolItem } from "../mavi/types";
import { identityKey, sameRepo, type PathIdentityOptions } from "../repos/paths";
import { extractPlanSteps } from "../terminal/tokenize";
import {
  collisionKindLabel,
  computeChangeFingerprint,
  detectCollisionInsights,
  normalizeRelativePath,
  type ChangeFingerprint,
  type CollisionCoverage,
  type CollisionInsight,
  type CollisionSeverity,
  type FingerprintAgentInput,
  type LiveModifiedFile,
} from "./changeFingerprint";
import type { TouchedFileRecord } from "./liveFollowStore";
import type { AgentRow, PlaneProbe } from "./plane";
import { isRowActivelyRunning, isRowDone } from "./viewModel";

export type ExecutionPlanStepStatus = "completed" | "in_progress" | "pending" | "blocked";

export interface ExecutionPlanStep {
  readonly id: string;
  readonly label: string;
  readonly activeLabel: string | null;
  readonly status: ExecutionPlanStepStatus;
  readonly source: "todo" | "plan_doc" | "subagent";
}

export interface ExecutionPlan {
  readonly steps: readonly ExecutionPlanStep[];
  readonly completed: number;
  readonly inProgress: number;
  readonly pending: number;
  readonly blocked: number;
  readonly total: number;
  /** 0..100 integer percentage of completed steps. */
  readonly percent: number;
  /** First `in_progress` step, or first `pending` step if none is active. */
  readonly activeStep: ExecutionPlanStep | null;
}

export type LiveFollowPhase = "working" | "needs-action" | "error" | "finished" | "idle" | "on-disk";

export type LiveFollowFilter = "all" | "active" | "colliding" | "plan" | "attention";

export interface LiveSubagentProgress {
  readonly id: string;
  readonly label: string;
  readonly state: string;
  readonly since: number | null;
}

export interface LiveAgentCard {
  readonly id: string;
  readonly source: "plane" | "mavi";
  readonly session: string;
  readonly kind: string;
  readonly launcher: string | null;
  readonly repoPath: string;
  readonly repoLabel: string;
  readonly worktreePath: string;
  readonly checkout: string;
  readonly checkoutPath: string | null;
  readonly phase: LiveFollowPhase;
  readonly phaseLabel: string;
  readonly statusDetail: string | null;
  readonly lastActivityAt: number | null;
  readonly live: boolean;
  readonly plan: ExecutionPlan;
  readonly subagents: readonly LiveSubagentProgress[];
  readonly modifiedFiles: readonly LiveModifiedFile[];
  /** Number of dirty files reported by git that have no individual observed path yet. */
  readonly unlistedDirtyCount: number;
  readonly dirtyKnown: boolean;
  readonly dirtyFiles: number | null;
  readonly fingerprint: ChangeFingerprint;
  readonly collisions: readonly CollisionInsight[];
  readonly collidingPaths: ReadonlySet<string>;
  readonly highestCollisionSeverity: CollisionSeverity | null;
  /** Original backing row for delegating local-first actions. */
  readonly planeRow: AgentRow | null;
  readonly maviRow: MaviAgentRow | null;
}

export interface LiveFollowSummary {
  readonly totalAgents: number;
  readonly activeAgents: number;
  readonly attentionAgents: number;
  readonly collidingAgents: number;
  readonly totalCollisions: number;
  readonly criticalCollisions: number;
  readonly totalModifiedFiles: number;
  readonly planCompleted: number;
  readonly planTotal: number;
}

export interface LiveFollowSnapshot {
  readonly cards: readonly LiveAgentCard[];
  readonly collisions: readonly CollisionInsight[];
  readonly coverage: CollisionCoverage;
  readonly summary: LiveFollowSummary;
}

export interface LiveFollowMaviEntry {
  readonly row: MaviAgentRow;
  readonly summary: MaviSummary | null;
  readonly timeline: ThreadState | null;
}

export interface LiveFollowInput {
  readonly planeRows: readonly AgentRow[];
  readonly maviEntries: readonly LiveFollowMaviEntry[];
  readonly probes: readonly PlaneProbe[];
  readonly touchedBySession: Readonly<Record<string, readonly TouchedFileRecord[]>>;
  readonly touchedByRepo?: Readonly<Record<string, readonly TouchedFileRecord[]>>;
  readonly previousDigests?: Readonly<Record<string, string>>;
  readonly sessionLastOutput?: ReadonlyMap<string, number>;
  readonly paths: PathIdentityOptions;
}

export const EMPTY_PLAN: ExecutionPlan = {
  steps: [],
  completed: 0,
  inProgress: 0,
  pending: 0,
  blocked: 0,
  total: 0,
  percent: 0,
  activeStep: null,
};

function buildPlan(steps: readonly ExecutionPlanStep[]): ExecutionPlan {
  if (steps.length === 0) return EMPTY_PLAN;
  let completed = 0;
  let inProgress = 0;
  let pending = 0;
  let blocked = 0;
  for (const step of steps) {
    if (step.status === "completed") completed += 1;
    else if (step.status === "in_progress") inProgress += 1;
    else if (step.status === "blocked") blocked += 1;
    else pending += 1;
  }
  const total = steps.length;
  const percent = Math.round((completed / total) * 100);
  const activeStep =
    steps.find((s) => s.status === "in_progress") ??
    steps.find((s) => s.status === "blocked") ??
    steps.find((s) => s.status === "pending") ??
    null;
  return { steps, completed, inProgress, pending, blocked, total, percent, activeStep };
}

function normalizeTodoStatus(raw: unknown): ExecutionPlanStepStatus {
  const value = typeof raw === "string" ? raw.trim().toLowerCase() : "";
  if (value === "completed" || value === "done") return "completed";
  if (value === "in_progress" || value === "in-progress" || value === "running" || value === "active") {
    return "in_progress";
  }
  if (value === "blocked" || value === "failed" || value === "error") return "blocked";
  return "pending";
}

function parseTodoWriteTool(tool: ToolItem): ExecutionPlanStep[] {
  const todos = tool.input.todos;
  if (!Array.isArray(todos)) return [];
  const steps: ExecutionPlanStep[] = [];
  todos.forEach((raw, idx) => {
    if (!raw || typeof raw !== "object") return;
    const item = raw as Record<string, unknown>;
    const content = typeof item.content === "string" ? item.content.trim() : "";
    if (!content) return;
    const id = typeof item.id === "string" && item.id.trim() ? item.id.trim() : `todo-${idx + 1}`;
    const activeLabel =
      typeof item.activeForm === "string" && item.activeForm.trim() ? item.activeForm.trim() : null;
    steps.push({
      id,
      label: content,
      activeLabel,
      status: normalizeTodoStatus(item.status),
      source: "todo",
    });
  });
  return steps;
}

/**
 * Extracts a structured execution plan from a Mavi `ThreadState`.
 *
 * Priority order:
 * 1. Latest `TodoWrite` tool call (canonical structured checklist from Claude/Codex).
 * 2. Markdown numbered/checkbox plan steps parsed from `ExitPlanMode` or the latest
 *    assistant plan block via `extractPlanSteps`.
 * 3. Running foreground subagents / background tasks when no explicit checklist exists.
 */
export function extractExecutionPlanFromTimeline(timeline: ThreadState | null | undefined): ExecutionPlan {
  if (!timeline) return EMPTY_PLAN;

  // 1. Latest TodoWrite tool call wins (it holds the full authoritative checklist).
  let latestTodos: ExecutionPlanStep[] = [];
  for (const item of timeline.items) {
    if (item.kind === "tool" && item.name === "TodoWrite") {
      const parsed = parseTodoWriteTool(item);
      if (parsed.length > 0) latestTodos = parsed;
    }
  }
  if (latestTodos.length > 0) return buildPlan(latestTodos);

  // 2. Fallback: structured plan text in ExitPlanMode or assistant items
  for (let i = timeline.items.length - 1; i >= 0; i -= 1) {
    const item = timeline.items[i];
    if (item.kind === "tool" && item.name === "ExitPlanMode") {
      const planText =
        typeof item.input.plan === "string"
          ? item.input.plan
          : typeof item.result === "string"
            ? item.result
            : "";
      const parsed = extractPlanSteps(planText);
      if (parsed.length > 0) {
        return buildPlan(
          parsed.map((step, idx) => ({
            id: `plan-${idx + 1}`,
            label: step.text,
            activeLabel: null,
            status: idx === 0 && !timeline.ended ? "in_progress" : "pending",
            source: "plan_doc",
          })),
        );
      }
    }
  }

  // 3. Fallback: active subagents / background tasks from threadProgress
  const progress = threadProgress(timeline);
  if (progress.items.length > 0) {
    return buildPlan(
      progress.items.map((work) => ({
        id: work.id,
        label: work.label,
        activeLabel: work.label,
        status: "in_progress",
        source: "subagent",
      })),
    );
  }

  return EMPTY_PLAN;
}

/** Extracts execution plan steps for a PTY/worktree/task `AgentRow`. */
export function extractExecutionPlanFromRow(row: AgentRow, planText?: string | null): ExecutionPlan {
  if (planText) {
    const parsed = extractPlanSteps(planText);
    if (parsed.length > 0) {
      return buildPlan(
        parsed.map((step, idx) => ({
          id: `plan-${idx + 1}`,
          label: step.text,
          activeLabel: null,
          status: idx === 0 && row.presence === "live" ? "in_progress" : "pending",
          source: "plan_doc",
        })),
      );
    }
  }
  if (row.activeSubagents.length > 0) {
    return buildPlan(
      row.activeSubagents.map((sub) => {
        const st = sub.state.trim().toLowerCase();
        const status: ExecutionPlanStepStatus =
          st === "done" || st === "completed" || st === "finished"
            ? "completed"
            : st === "error" || st === "failed" || st === "blocked"
              ? "blocked"
              : "in_progress";
        return {
          id: `sub:${sub.agentId}`,
          label: sub.detail?.trim() || sub.event?.trim() || `Subagent ${sub.agentId}`,
          activeLabel: sub.detail?.trim() || null,
          status,
          source: "subagent",
        };
      }),
    );
  }
  return EMPTY_PLAN;
}

function mergeModifiedFiles(lists: readonly (readonly LiveModifiedFile[])[]): LiveModifiedFile[] {
  const byPath = new Map<string, LiveModifiedFile>();
  for (const list of lists) {
    for (const file of list) {
      const norm = normalizeRelativePath(file.path);
      if (!norm) continue;
      const prev = byPath.get(norm);
      if (!prev) {
        byPath.set(norm, { ...file, path: norm });
      } else {
        byPath.set(norm, {
          path: norm,
          status: file.status ?? prev.status,
          added: file.added !== null ? Math.max(prev.added ?? 0, file.added) : prev.added,
          removed: file.removed !== null ? Math.max(prev.removed ?? 0, file.removed) : prev.removed,
          artifact: prev.artifact && file.artifact,
          source: prev.source === "mavi" || file.source === "mavi" ? "mavi" : prev.source === "hook" || file.source === "hook" ? "hook" : file.source,
          touchCount: Math.max(prev.touchCount, file.touchCount),
          lastTouchedAt:
            prev.lastTouchedAt !== null && file.lastTouchedAt !== null
              ? Math.max(prev.lastTouchedAt, file.lastTouchedAt)
              : prev.lastTouchedAt ?? file.lastTouchedAt,
          symbols:
            file.symbols && file.symbols.length > 0
              ? [...new Set([...(prev.symbols ?? []), ...file.symbols])].sort()
              : prev.symbols,
          contendedLines:
            prev.contendedLines && prev.contendedLines.length > 0
              ? prev.contendedLines
              : file.contendedLines,
        });
      }
    }
  }
  return [...byPath.values()].sort((a, b) => {
    // Non-artifacts first, then most recently touched, then alphabetical
    if (a.artifact !== b.artifact) return a.artifact ? 1 : -1;
    const tDiff = (b.lastTouchedAt ?? 0) - (a.lastTouchedAt ?? 0);
    if (tDiff !== 0) return tDiff;
    return a.path.localeCompare(b.path);
  });
}

function touchedRecordsToFiles(records: readonly TouchedFileRecord[] | undefined): LiveModifiedFile[] {
  if (!records || records.length === 0) return [];
  return records.map((rec) => ({
    path: rec.path,
    status: rec.artifact ? "plan" : "M",
    added: null,
    removed: null,
    artifact: rec.artifact,
    source: "hook",
    touchCount: rec.touchCount,
    lastTouchedAt: rec.lastTouchedAt,
  }));
}

function snapshotFilesForWorktree(
  worktreePath: string,
  sessionId: string | null,
  taskRunId: string | null,
  probes: readonly PlaneProbe[],
  pathOpts: PathIdentityOptions,
): LiveModifiedFile[] {
  if (!worktreePath) return [];
  const wtKey = identityKey(worktreePath, pathOpts) || worktreePath;
  const out: LiveModifiedFile[] = [];

  for (const probe of probes) {
    const snap = probe.snapshot;
    if (!snap) continue;

    for (const item of snap.collisions.items) {
      const involved = item.worktrees.some(
        (party) => (identityKey(party.path, pathOpts) || party.path) === wtKey,
      );
      if (!involved) continue;
      out.push({
        path: item.path,
        status: "M",
        added: null,
        removed: null,
        artifact: false,
        source: "collision",
        touchCount: 1,
        lastTouchedAt: null,
        symbols: item.entity?.shared_symbols,
        contendedLines: item.entity?.contended_lines,
      });
    }

    for (const shared of snap.collisions.shared_worktrees) {
      if ((identityKey(shared.path, pathOpts) || shared.path) !== wtKey) continue;
      for (const filePath of shared.files) {
        out.push({
          path: filePath,
          status: "M",
          added: null,
          removed: null,
          artifact: false,
          source: "collision",
          touchCount: 1,
          lastTouchedAt: null,
        });
      }
    }

    for (const claim of snap.collisions.file_claims ?? []) {
      const claimWtKey = identityKey(claim.worktree, pathOpts) || claim.worktree;
      const matchesWt = claimWtKey === wtKey;
      const matchesSession = Boolean(sessionId && claim.session_id && claim.session_id === sessionId);
      const matchesRun = Boolean(taskRunId && claim.run_id && claim.run_id === taskRunId);
      if (!matchesWt && !matchesSession && !matchesRun) continue;
      out.push({
        path: claim.path,
        status: claim.source === "declared" ? "plan" : "M",
        added: null,
        removed: null,
        artifact: false,
        source: "claim",
        touchCount: 1,
        lastTouchedAt: claim.ts_ms || null,
      });
    }
  }

  return out;
}

function planeRowPhase(row: AgentRow): { phase: LiveFollowPhase; label: string } {
  if (row.attentionUrgency === "error" || row.attention.includes("error")) {
    return { phase: "error", label: row.attentionLabel || "Error" };
  }
  if (
    row.attentionUrgency === "blocking" ||
    row.attention.some((r) => r === "needs-you" || r === "pending" || r === "blocked" || r === "signalled")
  ) {
    return { phase: "needs-action", label: row.attentionLabel || "Needs action" };
  }
  if (isRowActivelyRunning(row)) {
    return { phase: "working", label: "Working" };
  }
  if (isRowDone(row)) {
    return { phase: "finished", label: row.attentionLabel || "Finished" };
  }
  if (row.presence === "live") {
    return { phase: "idle", label: "Idle" };
  }
  return { phase: "on-disk", label: row.presence === "exited" ? "Exited" : "On disk" };
}

function maviRowPhase(row: MaviAgentRow): { phase: LiveFollowPhase; label: string } {
  if (row.status === "failed") return { phase: "error", label: row.attention || "Failed" };
  if (row.status === "needs_you") return { phase: "needs-action", label: row.attention || "Needs you" };
  if (row.status === "working" || row.presence === "Working") return { phase: "working", label: "Working" };
  if (row.status === "review") return { phase: "finished", label: row.attention || "Ready to review" };
  if (row.live) return { phase: "idle", label: row.presence || "Idle" };
  return { phase: "on-disk", label: row.presence || "Not running" };
}

const PHASE_RANK: Record<LiveFollowPhase, number> = {
  error: 0,
  "needs-action": 1,
  working: 2,
  finished: 3,
  idle: 4,
  "on-disk": 5,
};

const SEVERITY_RANK: Record<CollisionSeverity, number> = {
  critical: 0,
  high: 1,
  medium: 2,
  low: 3,
};

function highestSeverity(collisions: readonly CollisionInsight[]): CollisionSeverity | null {
  if (collisions.length === 0) return null;
  let best = collisions[0].severity;
  for (const c of collisions) {
    if (SEVERITY_RANK[c.severity] < SEVERITY_RANK[best]) best = c.severity;
  }
  return best;
}

/**
 * Projects all concurrent agents (plane rows + Mavi threads), live touched files,
 * and repository insight probes into a unified Live Agent Following snapshot.
 */
export function projectLiveFollow(input: LiveFollowInput): LiveFollowSnapshot {
  const {
    planeRows,
    maviEntries,
    probes,
    touchedBySession,
    previousDigests = {},
    sessionLastOutput,
    paths,
  } = input;

  interface DraftCard {
    readonly id: string;
    readonly source: "plane" | "mavi";
    readonly session: string;
    readonly kind: string;
    readonly launcher: string | null;
    readonly repoPath: string;
    readonly repoLabel: string;
    readonly worktreePath: string;
    readonly checkout: string;
    readonly checkoutPath: string | null;
    readonly phase: LiveFollowPhase;
    readonly phaseLabel: string;
    readonly statusDetail: string | null;
    readonly lastActivityAt: number | null;
    readonly live: boolean;
    readonly plan: ExecutionPlan;
    readonly subagents: readonly LiveSubagentProgress[];
    readonly modifiedFiles: readonly LiveModifiedFile[];
    readonly unlistedDirtyCount: number;
    readonly dirtyKnown: boolean;
    readonly dirtyFiles: number | null;
    readonly fingerprint: ChangeFingerprint;
    readonly planeRow: AgentRow | null;
    readonly maviRow: MaviAgentRow | null;
  }

  const drafts: DraftCard[] = [];

  for (const row of planeRows) {
    const id = `plane:${row.id}`;
    const hookFiles = row.sessionId ? touchedRecordsToFiles(touchedBySession[row.sessionId]) : [];
    const snapFiles = snapshotFilesForWorktree(
      row.worktreePath || row.checkoutPath || "",
      row.sessionId,
      row.taskRunId,
      probes,
      paths,
    );
    const modifiedFiles = mergeModifiedFiles([hookFiles, snapFiles]);
    const codeFileCount = modifiedFiles.filter((f) => !f.artifact).length;
    const unlistedDirtyCount =
      row.dirtyKnown && row.dirtyFiles !== null && row.dirtyFiles > codeFileCount
        ? row.dirtyFiles - codeFileCount
        : 0;
    const fingerprint = computeChangeFingerprint(modifiedFiles, previousDigests[id] ?? null);
    const { phase, label: phaseLabel } = planeRowPhase(row);
    const lastOutput = row.sessionId ? sessionLastOutput?.get(row.sessionId) ?? null : null;
    const lastActivityAt = row.attentionAt ?? lastOutput;
    const plan = extractExecutionPlanFromRow(row);
    const subagents: LiveSubagentProgress[] = row.activeSubagents.map((sub) => ({
      id: sub.agentId,
      label: sub.detail?.trim() || sub.event?.trim() || `Subagent ${sub.agentId}`,
      state: sub.state,
      since: sub.changedMs,
    }));

    drafts.push({
      id,
      source: "plane",
      session: row.session,
      kind: row.kind,
      launcher: row.launcher,
      repoPath: row.repoPath,
      repoLabel: row.repoLabel,
      worktreePath: row.worktreePath,
      checkout: row.checkout,
      checkoutPath: row.checkoutPath,
      phase,
      phaseLabel,
      statusDetail: row.attentionDetail,
      lastActivityAt,
      live: row.presence === "live",
      plan,
      subagents,
      modifiedFiles,
      unlistedDirtyCount,
      dirtyKnown: row.dirtyKnown,
      dirtyFiles: row.dirtyFiles,
      fingerprint,
      planeRow: row,
      maviRow: null,
    });
  }

  function resolveRepoPathForWorktree(worktreePath: string): { repoPath: string; repoLabel: string } | null {
    if (!worktreePath) return null;
    const wtKey = identityKey(worktreePath, paths) || worktreePath;
    for (const probe of probes) {
      const snapRepo = probe.snapshot?.repo_path || probe.path;
      const snapKey = identityKey(snapRepo, paths) || snapRepo;
      if (wtKey === snapKey || wtKey.startsWith(`${snapKey}/`)) {
        return { repoPath: snapRepo, repoLabel: probe.label };
      }
      if (probe.snapshot) {
        for (const wt of probe.snapshot.worktrees.items) {
          const itemKey = identityKey(wt.path, paths) || wt.path;
          if (wtKey === itemKey || wtKey.startsWith(`${itemKey}/`)) {
            return { repoPath: snapRepo, repoLabel: probe.label };
          }
        }
      }
    }
    return null;
  }

  for (const entry of maviEntries) {
    const { row, summary, timeline } = entry;
    const id = `mavi:${row.key}`;
    const root = row.root ?? "";
    const resolvedRepo = resolveRepoPathForWorktree(root);
    const repoPath = resolvedRepo?.repoPath ?? root;
    const repoLabel = resolvedRepo?.repoLabel ?? row.where;

    const timelineFiles: LiveModifiedFile[] = timeline
      ? collectChanges(timeline, root || null, { kind: "thread" }).map((fc) => ({
          path: fc.path,
          status: fc.code ?? fc.latestState,
          added: fc.added,
          removed: fc.removed,
          artifact: false,
          source: "mavi",
          touchCount: Math.max(1, fc.edits.length),
          lastTouchedAt: row.lastActivityAt || null,
        }))
      : [];

    const summaryFiles: LiveModifiedFile[] = (summary?.touched ?? []).map((p) => ({
      path: p,
      status: "M",
      added: null,
      removed: null,
      artifact: false,
      source: "mavi",
      touchCount: 1,
      lastTouchedAt: summary?.last_activity_ms ?? (row.lastActivityAt || null),
    }));

    const hookFiles = touchedRecordsToFiles(touchedBySession[row.key]);
    const modifiedFiles = mergeModifiedFiles([timelineFiles, summaryFiles, hookFiles]);
    const codeFileCount = modifiedFiles.filter((f) => !f.artifact).length;
    const unlistedDirtyCount =
      row.edited !== null && row.edited > codeFileCount ? row.edited - codeFileCount : 0;
    const fingerprint = computeChangeFingerprint(modifiedFiles, previousDigests[id] ?? null);
    const { phase, label: phaseLabel } = maviRowPhase(row);
    const plan = extractExecutionPlanFromTimeline(timeline);
    const progress = threadProgress(timeline);
    const subagents: LiveSubagentProgress[] = progress.items.map((work) => ({
      id: work.id,
      label: work.label,
      state: work.kind,
      since: work.since,
    }));

    drafts.push({
      id,
      source: "mavi",
      session: row.title,
      kind: "manvi",
      launcher: "manvi",
      repoPath,
      repoLabel,
      worktreePath: root,
      checkout: row.where,
      checkoutPath: root || null,
      phase,
      phaseLabel,
      statusDetail: timeline?.activity ?? null,
      lastActivityAt: summary?.last_activity_ms ?? (row.lastActivityAt || null),
      live: row.live,
      plan,
      subagents,
      modifiedFiles,
      unlistedDirtyCount,
      dirtyKnown: row.edited !== null,
      dirtyFiles: row.edited,
      fingerprint,
      planeRow: null,
      maviRow: row,
    });
  }

  // Run cross-worktree & cross-agent collision detection across all cards + probes
  const fingerprintInputs: FingerprintAgentInput[] = drafts.map((d) => ({
    id: d.id,
    label: d.session,
    repoPath: d.repoPath,
    repoLabel: d.repoLabel,
    worktreePath: d.worktreePath,
    branch: d.checkout || null,
    kind: d.kind,
    files: d.modifiedFiles,
    fingerprint: d.fingerprint,
  }));

  const { collisions, coverage } = detectCollisionInsights(fingerprintInputs, probes, paths);

  // Attach relevant collisions back onto each card
  const cards: LiveAgentCard[] = drafts.map((draft) => {
    const wtKey = draft.worktreePath ? identityKey(draft.worktreePath, paths) || draft.worktreePath : "";
    const cardCollisions = collisions.filter((c) => {
      if (draft.repoPath && !sameRepo(c.repoPath, draft.repoPath, paths)) return false;
      return c.parties.some(
        (p) =>
          p.agentId === draft.id ||
          (wtKey !== "" && (identityKey(p.worktreePath, paths) || p.worktreePath) === wtKey),
      );
    });
    const collidingPaths = new Set(cardCollisions.map((c) => c.path));
    return {
      ...draft,
      collisions: cardCollisions,
      collidingPaths,
      highestCollisionSeverity: highestSeverity(cardCollisions),
    };
  });

  // Sort cards for maximum scannability: critical collisions -> error/needs-action -> working -> finished -> idle -> on-disk
  cards.sort((a, b) => {
    const aCrit = a.highestCollisionSeverity === "critical" ? 0 : a.collisions.length > 0 ? 1 : 2;
    const bCrit = b.highestCollisionSeverity === "critical" ? 0 : b.collisions.length > 0 ? 1 : 2;
    if (aCrit !== bCrit) return aCrit - bCrit;
    const phaseDiff = PHASE_RANK[a.phase] - PHASE_RANK[b.phase];
    if (phaseDiff !== 0) return phaseDiff;
    const actDiff = (b.lastActivityAt ?? 0) - (a.lastActivityAt ?? 0);
    if (actDiff !== 0) return actDiff;
    return a.repoLabel.localeCompare(b.repoLabel) || a.session.localeCompare(b.session) || a.id.localeCompare(b.id);
  });

  const uniqueFiles = new Set<string>();
  let activeAgents = 0;
  let attentionAgents = 0;
  let collidingAgents = 0;
  let planCompleted = 0;
  let planTotal = 0;

  for (const card of cards) {
    if (card.live) activeAgents += 1;
    if (card.phase === "error" || card.phase === "needs-action") attentionAgents += 1;
    if (card.collisions.length > 0) collidingAgents += 1;
    planCompleted += card.plan.completed;
    planTotal += card.plan.total;
    for (const file of card.modifiedFiles) {
      if (!file.artifact) uniqueFiles.add(`${card.repoPath}\0${file.path}`);
    }
  }

  return {
    cards,
    collisions,
    coverage,
    summary: {
      totalAgents: cards.length,
      activeAgents,
      attentionAgents,
      collidingAgents,
      totalCollisions: collisions.length,
      criticalCollisions: collisions.filter((c) => c.severity === "critical").length,
      totalModifiedFiles: uniqueFiles.size,
      planCompleted,
      planTotal,
    },
  };
}

/** Filters `cards` by Live Follow category and optional multi-word search query. */
export function filterLiveFollowCards(
  cards: readonly LiveAgentCard[],
  filter: LiveFollowFilter,
  query: string = "",
): LiveAgentCard[] {
  const byFilter = cards.filter((card) => {
    switch (filter) {
      case "all":
        return true;
      case "active":
        return card.live || card.phase === "working";
      case "colliding":
        return card.collisions.length > 0;
      case "plan":
        return card.plan.total > 0;
      case "attention":
        return card.phase === "error" || card.phase === "needs-action" || card.collisions.length > 0;
    }
  });

  const tokens = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);
  if (tokens.length === 0) return byFilter;

  return byFilter.filter((card) => {
    const haystack = [
      card.session,
      card.repoLabel,
      card.checkout,
      card.kind,
      card.phaseLabel,
      card.statusDetail ?? "",
      card.fingerprint.digest,
      ...card.plan.steps.map((s) => s.label),
      ...card.modifiedFiles.map((f) => f.path),
      ...card.collisions.map((c) => `${c.path} ${collisionKindLabel(c.kind)} ${c.sharedSymbols.join(" ")}`),
    ]
      .join("\n")
      .toLowerCase();
    return tokens.every((token) => haystack.includes(token));
  });
}

export function countLiveFollowFilters(cards: readonly LiveAgentCard[]): Record<LiveFollowFilter, number> {
  return {
    all: cards.length,
    active: cards.filter((c) => c.live || c.phase === "working").length,
    colliding: cards.filter((c) => c.collisions.length > 0).length,
    plan: cards.filter((c) => c.plan.total > 0).length,
    attention: cards.filter((c) => c.phase === "error" || c.phase === "needs-action" || c.collisions.length > 0).length,
  };
}
