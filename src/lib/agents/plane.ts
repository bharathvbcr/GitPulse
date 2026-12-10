/**
 * Thin desktop adapter over `@waylode/core/agents`.
 *
 * Forwards desktop's module-global `bellAsks` preference from
 * `sessionActivity.ts` and maps desktop `PlaneSubagent` inputs without
 * breaking existing desktop callers or tests.
 */

import {
  AGENT_COLUMNS,
  ATTENTION_REASONS,
  MAX_AGENT_REPOS,
  MAX_AGENT_ROWS,
  NOTIFICATION_REASONS,
  UNREAD_REASONS,
  applyAgentFilter as coreApplyAgentFilter,
  applyAgentTree as coreApplyAgentTree,
  countAgentRows as coreCountAgentRows,
  flattenAgentTree as coreFlattenAgentTree,
  isAgentFilter,
  liveAgentCount,
  planeHeadline as corePlaneHeadline,
  plural,
  projectAgentPlane as coreProjectAgentPlane,
  rollupSummary as coreRollupSummary,
  scopeToRepository as coreScopeToRepository,
  terminalInScope,
  uniqueRowId,
  type AgentColumnKey,
  type AgentFilter,
  type AgentOrigin,
  type AgentPlane as CoreAgentPlane,
  type AgentPresence,
  type AgentRollup as CoreAgentRollup,
  type AgentRow as CoreAgentRow,
  type AttentionReason,
  type GapKind,
  type PlaneProbe as CorePlaneProbe,
  type PlaneTask,
  type PlaneTerminal as CorePlaneTerminal,
  type ProbeGap,
  type TaskProbe,
} from "@waylode/core/agents";
import type { SubagentSummary } from "@waylode/core/protocol";
import { identityKey as coreIdentityKey } from "@waylode/core/paths";
import type { InsightsSnapshot } from "../insights/types";
import { identityKey as desktopIdentityKey, type PathIdentityOptions } from "../repos/paths";
import { asksForReader } from "../terminal/sessionActivity";

export {
  AGENT_COLUMNS,
  ATTENTION_REASONS,
  MAX_AGENT_REPOS,
  MAX_AGENT_ROWS,
  NOTIFICATION_REASONS,
  UNREAD_REASONS,
  isAgentFilter,
  liveAgentCount,
  plural,
  terminalInScope,
  uniqueRowId,
  type AgentColumnKey,
  type AgentFilter,
  type AgentOrigin,
  type AgentPresence,
  type AttentionReason,
  type GapKind,
  type PlaneTask,
  type ProbeGap,
  type TaskProbe,
};

export interface PlaneProbe extends Omit<CorePlaneProbe, "snapshot"> {
  snapshot: InsightsSnapshot | null;
}

/** One live subagent reported under a session via hook `subagent` + `agent_id`. */
export interface PlaneSubagent {
  agentId: string;
  state: string;
  event: string | null;
  detail: string | null;
  changedMs: number | null;
}

export interface PlaneTerminal extends Omit<CorePlaneTerminal, "activeSubagents"> {
  /** Live hook-reported subagents tracked under this session (`HubSessionState.active_subagents`). */
  activeSubagents?: readonly PlaneSubagent[];
}

export interface PlaneInput {
  probes: readonly PlaneProbe[];
  terminals: readonly PlaneTerminal[];
  /** Null when the caller is not watching task attempts at all. */
  tasks: TaskProbe | null;
  paths: PathIdentityOptions;
  /** Optional explicit bell override; defaults to desktop's `asksForReader("signalled")`. */
  bellAsks?: boolean;
}

export interface AgentRollup extends Omit<CoreAgentRollup, "liveSubagents"> {
  liveSubagents?: number;
}

export interface AgentRow extends Omit<
  CoreAgentRow,
  | "children"
  | "rollup"
  | "activeSubagents"
  | "approvalChannel"
  | "capabilities"
  | "capabilityBadges"
  | "ungated"
  | "queuedSteeringCount"
> {
  children: AgentRow[];
  rollup: AgentRollup;
  /** Hook-reported active subagents owned by this session (`HubSessionState.active_subagents`). */
  activeSubagents: PlaneSubagent[];
  approvalChannel?: CoreAgentRow["approvalChannel"];
  capabilities?: CoreAgentRow["capabilities"];
  capabilityBadges?: CoreAgentRow["capabilityBadges"];
  ungated?: CoreAgentRow["ungated"];
  queuedSteeringCount?: CoreAgentRow["queuedSteeringCount"];
}

export interface AgentPlane extends Omit<CoreAgentPlane, "rows" | "roots" | "activeSubagents"> {
  rows: AgentRow[];
  roots: AgentRow[];
  activeSubagents?: number;
}

export interface AgentTreeEntry {
  row: AgentRow;
  /** 1 for a root. */
  level: number;
  posInSet: number;
  setSize: number;
  expandable: boolean;
  expanded: boolean;
}

function cleanText(value: string, max: number): string {
  const text = value.replace(/[\u0000-\u001f\u007f]/g, " ").replace(/\s+/g, " ").trim();
  return text.length <= max ? text : `${text.slice(0, max - 1)}…`;
}

function normalizeDesktopSubagents(list: readonly PlaneSubagent[] | undefined): PlaneSubagent[] {
  if (!list || list.length === 0) return [];
  return list
    .filter((sub) => Boolean(sub.agentId?.trim()))
    .map((sub) => ({
      agentId: cleanText(sub.agentId, 96),
      state: cleanText(sub.state || "working", 32),
      event: sub.event ? cleanText(sub.event, 64) : null,
      detail: sub.detail ? cleanText(sub.detail, 240) : null,
      changedMs: typeof sub.changedMs === "number" && Number.isFinite(sub.changedMs) ? sub.changedMs : null,
    }));
}

function toCoreSubagent(sub: PlaneSubagent, terminal: PlaneTerminal): SubagentSummary {
  const status =
    sub.state === "blocked" ? (sub.event === "error" ? "error" : "needs_you") : sub.state || "working";
  const ts = sub.changedMs ?? 0;
  return {
    agent_id: sub.agentId,
    parent_session_id: terminal.sessionId,
    kind: terminal.launcher ?? terminal.label,
    status,
    label: sub.detail ?? undefined,
    started_at_ms: ts,
    updated_at_ms: ts,
  };
}

function adaptRowToDesktop(row: CoreAgentRow, byKey: ReadonlyMap<string, PlaneSubagent[]>): AgentRow {
  const desktopRow = row as unknown as AgentRow;
  desktopRow.activeSubagents = row.liveKey ? (byKey.get(row.liveKey) ?? []) : [];
  if (row.children.length > 0) {
    desktopRow.children = row.children
      .filter((child) => child.origin !== "subagent")
      .map((child) => adaptRowToDesktop(child, byKey));
  }
  if (row.rollup.subagents > 0) {
    desktopRow.rollup = {
      ...row.rollup,
      descendants: Math.max(0, row.rollup.descendants - row.rollup.subagents),
      live: Math.max(0, row.rollup.live - row.rollup.liveSubagents),
    };
  }
  return desktopRow;
}

export function projectAgentPlane(input: PlaneInput): AgentPlane {
  const subagentsByKey = new Map<string, PlaneSubagent[]>();
  const terminals: CorePlaneTerminal[] = input.terminals.map((terminal) => {
    const cleaned = normalizeDesktopSubagents(terminal.activeSubagents);
    if (cleaned.length > 0) subagentsByKey.set(terminal.key, cleaned);
    return {
      ...terminal,
      activeSubagents: cleaned.length > 0 ? cleaned.map((sub) => toCoreSubagent(sub, terminal)) : undefined,
    };
  });

  const paths: PathIdentityOptions =
    desktopIdentityKey === coreIdentityKey
      ? input.paths
      : {
          ...input.paths,
          resolveIdentityKey: (path, opts) => desktopIdentityKey(path, { caseInsensitive: opts.caseInsensitive }),
        };

  const plane = coreProjectAgentPlane({
    probes: input.probes,
    terminals,
    tasks: input.tasks,
    paths,
    bellAsks: input.bellAsks ?? asksForReader("signalled"),
  });

  for (const root of plane.roots) {
    adaptRowToDesktop(root, subagentsByKey);
  }
  return plane as unknown as AgentPlane;
}

export const applyAgentFilter = coreApplyAgentFilter as unknown as (
  rows: readonly AgentRow[],
  filter: AgentFilter,
) => AgentRow[];

export const applyAgentTree = coreApplyAgentTree as unknown as (
  roots: readonly AgentRow[],
  filter: AgentFilter,
) => AgentRow[];

export const countAgentRows = coreCountAgentRows as unknown as (roots: readonly AgentRow[]) => number;

export const flattenAgentTree = coreFlattenAgentTree as unknown as (
  roots: readonly AgentRow[],
  collapsed: ReadonlySet<string>,
) => AgentTreeEntry[];

export const scopeToRepository = coreScopeToRepository as unknown as (
  rows: readonly AgentRow[],
  scope: string | null,
  paths: PathIdentityOptions,
) => AgentRow[];

export const planeHeadline = corePlaneHeadline as unknown as (plane: AgentPlane, visible: number) => string;

export function rollupSummary(row: AgentRow): { presence: string; attention: string } {
  const { descendants, live, subagents } = row.rollup;
  if (descendants === 0 && subagents === 0) return { presence: "", attention: "" };
  if (subagents === 0) return coreRollupSummary(row as unknown as CoreAgentRow);
  const core = coreRollupSummary({
    ...row,
    rollup: { ...row.rollup, descendants: Math.max(descendants, 1), liveSubagents: row.rollup.liveSubagents ?? 0 },
  } as unknown as CoreAgentRow);
  const presenceParts: string[] = [];
  if (descendants > 0) presenceParts.push(`${live} of ${plural(descendants, "nested row", "nested rows")} live`);
  presenceParts.push(plural(subagents, "active subagent", "active subagents"));
  return { presence: presenceParts.join(" · "), attention: core.attention };
}
