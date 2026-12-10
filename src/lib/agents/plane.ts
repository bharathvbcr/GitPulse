/**
 * Desktop Agents plane adapter.
 *
 * All projection logic lives in `@waylode/core/agents`. This thin wrapper
 * injects desktop's module-global `bellAsks` preference (`asksForReader("signalled")`)
 * and `identityKey` from `../repos/paths` so existing desktop callers and tests
 * work identically without duplicating projection code.
 */

import {
  projectAgentPlane as coreProjectAgentPlane,
  type AgentPlane,
  type PlaneInput as CorePlaneInput,
  type PlaneProbe as CorePlaneProbe,
} from "@waylode/core/agents";
import type { InsightsSnapshot } from "../insights/types";
import { identityKey } from "../repos/paths";
import { asksForReader } from "../terminal/sessionActivity";

export interface PlaneProbe extends CorePlaneProbe {
  snapshot: InsightsSnapshot | null;
}

export interface PlaneInput extends Omit<CorePlaneInput, "probes"> {
  probes: readonly PlaneProbe[];
}

export {
  AGENT_COLUMNS,
  ATTENTION_REASONS,
  MAX_AGENT_REPOS,
  MAX_AGENT_ROWS,
  NOTIFICATION_REASONS,
  UNREAD_REASONS,
  applyAgentFilter,
  applyAgentTree,
  countAgentRows,
  flattenAgentTree,
  isAgentFilter,
  liveAgentCount,
  planeHeadline,
  plural,
  rollupSummary,
  scopeToRepository,
  terminalInScope,
  uniqueRowId,
  type AgentColumnKey,
  type AgentFilter,
  type AgentOrigin,
  type AgentPlane,
  type AgentPresence,
  type AgentRollup,
  type AgentRow,
  type AgentTreeEntry,
  type AttentionReason,
  type GapKind,
  type PlaneDeps,
  type PlaneInsightsSnapshot,
  type PlaneLiveSession,
  type PlaneSubagent,
  type PlaneSubagentRecord,
  type PlaneTask,
  type PlaneTerminal,
  type PlaneWorktreeSummary,
  type ProbeGap,
  type TaskProbe,
} from "@waylode/core/agents";

/**
 * Projects probes, live terminals, and task attempts into one plane using
 * `@waylode/core/agents`, defaulting `bellAsks` to desktop's
 * `setSignalledAsksForReader` state.
 */
export function projectAgentPlane(input: PlaneInput): AgentPlane {
  return coreProjectAgentPlane(
    {
      ...input,
      bellAsks: input.bellAsks ?? asksForReader("signalled"),
    },
    { identityKey },
  );
}
