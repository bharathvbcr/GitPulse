// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { displayName, identityKey, isCaseInsensitiveFs, type PathIdentityOptions } from "../repos/paths";
import { launcherLabel, type TabKind } from "./tabs";
import type { EffectiveIsolation } from "../isolation/types";
import type { CollisionRisk } from "../insights/types";
import type { AgentOscStatus } from "./commandBlocks";

export interface DockAgentStatus {
  label: string;
  cls: string;
}

export interface DockAgentRow {
  /** Tab id for `here` rows; session registry key for `elsewhere` rows. */
  id: string;
  launcher: TabKind;
  title: string;
  /** Secondary line: checkout/branch for here, "repo/checkout" for elsewhere. */
  detail?: string | null;
  /** OSC status badge, e.g. { label: "Working", cls: "text-accent" }. */
  status?: DockAgentStatus | null;
  /** Needs the reader: e.g. "Waiting", "Failed". Drawn as a warn/danger chip. */
  attention?: string | null;
  active?: boolean;
  unread?: boolean;
  /** Elsewhere rows that cannot be revealed. */
  disabled?: boolean;
  repoPath?: string | null;
  repoName?: string | null;
  checkout?: string | null;
  running?: boolean;
  done?: boolean;
  attentionDetail?: string | null;
  lastActivityAt?: number | null;
  parentSessionId?: string | null;
  childAlias?: string | null;
  /** The isolation the session runs under, when it reported one; drawn only when reduced. */
  isolation?: EffectiveIsolation | null;
}

export type DockAgentFilter = "all" | "running" | "attention" | "done";

export interface DockRepoGroupItem {
  row: DockAgentRow;
  isHere: boolean;
}

export interface DockRepoGroup {
  key: string;
  repoPath: string;
  repoName: string;
  isCurrent: boolean;
  items: DockRepoGroupItem[];
  rows: DockAgentRow[];
  runningCount: number;
  attentionCount: number;
  doneCount: number;
  collapsed: boolean;
}

export type CurrentRepoRef = string | null | undefined | { path?: string | null; name?: string | null };

const RUNNING_STATUS_RE = /^(working|running|starting)$/i;
const DANGER_ATTENTION_RE = /fail|error/i;

function defaultPathOptions(): PathIdentityOptions {
  return { caseInsensitive: isCaseInsensitiveFs() };
}

/** True when a dock agent row represents an actively running (non-blocked, non-done) agent. */
export function isDockAgentRunning(row: DockAgentRow): boolean {
  if (row.attention || row.done) return false;
  if (typeof row.running === "boolean") return row.running;
  const label = row.status?.label?.trim() ?? "";
  return RUNNING_STATUS_RE.test(label);
}

/** Multi-word case-insensitive filter across dock agent row metadata. */
export function filterDockAgents(rows: readonly DockAgentRow[], query: string): DockAgentRow[] {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return [...rows];
  return rows.filter((row) => {
    const kindLabel = row.launcher !== "file" && row.launcher !== "browser" ? launcherLabel(row.launcher) : row.launcher;
    const haystack = [
      row.title,
      row.detail,
      row.repoName,
      row.checkout,
      row.launcher,
      kindLabel,
      row.attention,
      row.attentionDetail,
      row.status?.label,
      row.childAlias,
    ]
      .filter((part): part is string => typeof part === "string" && part.length > 0)
      .join("\n")
      .toLowerCase();
    return tokens.every((token) => haystack.includes(token));
  });
}

/** Filter rows by quick status pill (`all`, `running`, `attention`, `done`). */
export function filterDockAgentsByStatus(rows: readonly DockAgentRow[], filter: DockAgentFilter): DockAgentRow[] {
  if (filter === "running") return rows.filter((row) => isDockAgentRunning(row));
  if (filter === "attention") return rows.filter((row) => Boolean(row.attention));
  if (filter === "done") return rows.filter((row) => Boolean(row.done) && !row.attention);
  return [...rows];
}

/**
 * Secondary subtitle for a dock agent row.
 * When `preferCheckout` is true (grouped by repository), prefers `row.checkout`
 * and falls back to stripping any leading `${repoName} · ` or `${repoName}/`
 * prefix from `row.detail`, returning `null` if nothing distinct remains.
 */
export function dockRowSecondary(row: DockAgentRow, preferCheckout: boolean): string | null {
  const repoName = row.repoName?.trim() ?? "";
  const repoLower = repoName.toLowerCase();
  if (preferCheckout) {
    const checkout = row.checkout?.trim() ?? "";
    if (checkout && (!repoLower || checkout.toLowerCase() !== repoLower)) {
      return checkout;
    }
  }
  const detail = row.detail?.trim() ?? "";
  if (!detail) return null;
  if (!preferCheckout) return detail;
  if (repoLower) {
    const detailLower = detail.toLowerCase();
    if (detailLower === repoLower) return null;
    for (const sep of [" · ", "/"]) {
      const prefix = `${repoLower}${sep}`;
      if (detailLower.startsWith(prefix)) {
        const rest = detail.slice(prefix.length).trim();
        return rest && rest.toLowerCase() !== repoLower ? rest : null;
      }
    }
  }
  return detail;
}

function triageTier(row: DockAgentRow): number {
  if (row.attention) return DANGER_ATTENTION_RE.test(row.attention) ? 0 : 1;
  if (row.done) return 2;
  if (isDockAgentRunning(row)) return 3;
  return 4;
}

/** Urgency-first ordering for triage mode: failed -> attention -> done -> running -> idle/ended. */
export function sortDockTriageRows(rows: readonly DockAgentRow[]): DockAgentRow[] {
  return [...rows].sort((a, b) => triageTier(a) - triageTier(b));
}

/**
 * Collect every row across `here` and `elsewhere` that needs attention or is done,
 * sorted urgency-first (`failed`/`error` -> other `attention` -> `done`, then
 * most recent `lastActivityAt` descending).
 */
export function collectDockAttentionAndDone(
  here: readonly DockAgentRow[],
  elsewhere: readonly DockAgentRow[],
): DockRepoGroupItem[] {
  const items: DockRepoGroupItem[] = [];
  for (const row of here) {
    if (row.attention || row.done) items.push({ row, isHere: true });
  }
  for (const row of elsewhere) {
    if (row.attention || row.done) items.push({ row, isHere: false });
  }
  return items.sort((a, b) => {
    const tierDiff = triageTier(a.row) - triageTier(b.row);
    if (tierDiff !== 0) return tierDiff;
    const aAt = typeof a.row.lastActivityAt === "number" ? a.row.lastActivityAt : 0;
    const bAt = typeof b.row.lastActivityAt === "number" ? b.row.lastActivityAt : 0;
    return bAt - aAt;
  });
}

function resolveCurrentRepo(currentRepo: CurrentRepoRef): { path: string; name: string } {
  if (typeof currentRepo === "string") {
    const trimmed = currentRepo.trim();
    return { path: trimmed, name: trimmed ? displayName(trimmed) : "" };
  }
  if (currentRepo && typeof currentRepo === "object") {
    const path = currentRepo.path?.trim() ?? "";
    const name = currentRepo.name?.trim() || (path ? displayName(path) : "");
    return { path, name };
  }
  return { path: "", name: "" };
}

function repoNameFromRow(row: DockAgentRow, isHere: boolean, currentName: string): string {
  const explicit = row.repoName?.trim();
  if (explicit) return explicit;
  const path = row.repoPath?.trim();
  if (path) return displayName(path);
  if (isHere) return currentName || "This repository";
  const detail = row.detail?.trim() ?? "";
  if (detail) {
    const slash = detail.indexOf("/");
    const dot = detail.indexOf(" · ");
    if (dot > 0) return detail.slice(0, dot).trim();
    if (slash > 0) return detail.slice(0, slash).trim();
  }
  return "Other repository";
}

/**
 * Group dock agent rows by normalized repository path / name, placing the
 * current repository first followed by other repositories sorted alphabetically.
 */
export function groupDockAgentsByRepo(
  here: readonly DockAgentRow[],
  elsewhere: readonly DockAgentRow[],
  currentRepo: CurrentRepoRef = null,
  options: { pathOptions?: PathIdentityOptions; collapsedKeys?: ReadonlySet<string> } = {},
): DockRepoGroup[] {
  const pathOptions = options.pathOptions ?? defaultPathOptions();
  const collapsedKeys = options.collapsedKeys;
  const current = resolveCurrentRepo(currentRepo);
  const currentKey = current.path ? identityKey(current.path, pathOptions) : "";

  const groups = new Map<string, DockRepoGroup>();
  const orderedKeys: string[] = [];

  const addItem = (row: DockAgentRow, isHere: boolean) => {
    const effectivePath = row.repoPath?.trim() || (isHere ? current.path : "");
    const effectiveName = repoNameFromRow(row, isHere, current.name);
    const normalizedPathKey = effectivePath ? identityKey(effectivePath, pathOptions) : "";
    const isCurrent = normalizedPathKey
      ? Boolean(currentKey && normalizedPathKey === currentKey)
      : isHere || Boolean(current.name && effectiveName.toLowerCase() === current.name.toLowerCase());

    const key = normalizedPathKey
      ? `path:${normalizedPathKey}`
      : isCurrent
        ? "current"
        : `name:${effectiveName.toLowerCase()}`;

    let group = groups.get(key);
    if (!group) {
      group = {
        key,
        repoPath: effectivePath,
        repoName: effectiveName,
        isCurrent,
        items: [],
        rows: [],
        runningCount: 0,
        attentionCount: 0,
        doneCount: 0,
        collapsed: collapsedKeys ? collapsedKeys.has(key) : false,
      };
      groups.set(key, group);
      orderedKeys.push(key);
    } else {
      if (!group.repoPath && effectivePath) group.repoPath = effectivePath;
      if (isCurrent && !group.isCurrent) group.isCurrent = true;
    }

    group.items.push({ row, isHere });
    group.rows.push(row);
    if (isDockAgentRunning(row)) group.runningCount += 1;
    if (row.attention) group.attentionCount += 1;
    if (row.done) group.doneCount += 1;
  };

  for (const row of here) addItem(row, true);
  for (const row of elsewhere) addItem(row, false);

  return orderedKeys
    .map((key) => groups.get(key)!)
    .sort((a, b) => {
      if (a.isCurrent !== b.isCurrent) return a.isCurrent ? -1 : 1;
      const byName = a.repoName.localeCompare(b.repoName, undefined, { sensitivity: "base" });
      if (byName !== 0) return byName;
      return a.key.localeCompare(b.key);
    });
}

/** The words added to an OSC 7501 status no local agent CLI was seen to send (spec 004 [T-41]). */
export const NOT_LOCAL_AGENT_SUFFIX = "not a local agent";

/**
 * A tab's OSC 7501 status as its badge. A status no local agent CLI was seen
 * to send (`local === false`) says so: a shell that has `ssh`ed to another
 * host, or a local script, could have written it.
 */
export function oscStatusBadge(status: AgentOscStatus | null | undefined): DockAgentStatus | null {
  if (!status) return null;
  const badge = ((): DockAgentStatus | null => {
    switch (status.state) {
      case "working":
        return { label: "Working", cls: "text-accent" };
      case "blocked":
        return { label: "Input", cls: "text-warn" };
      case "done":
        return { label: "Done", cls: "text-ok" };
      case "error":
        return { label: "Failed", cls: "text-danger" };
      case "idle":
        return { label: "Idle", cls: "text-textMuted" };
      default:
        return null;
    }
  })();
  if (!badge || status.local !== false) return badge;
  return { ...badge, label: `${badge.label} (${NOT_LOCAL_AGENT_SUFFIX})` };
}

/** The attention a tab's OSC 7501 status asks for, marked when no local agent CLI was seen to send it. */
export function oscAttentionLabel(status: AgentOscStatus | null | undefined): string | null {
  if (!status) return null;
  const label = status.state === "blocked" ? "Needs input" : status.state === "error" ? "Failed" : null;
  if (!label || status.local !== false) return label;
  return `${label} (${NOT_LOCAL_AGENT_SUFFIX})`;
}

/**
 * What gates an agent session's tool calls (`gate` in spec 004's data model):
 * `enforced` fails closed and the agent's own user cannot remove it,
 * `advisory` is Waylode's command gate answering the provider's pre-tool hook
 * (it fails open when Waylode cannot answer), and `none` means nothing checks
 * a command or an edit before it runs.
 */
export type GatePosture = "none" | "advisory" | "enforced";

/**
 * The gate posture of a local session started by `launcher`, or null when
 * this build states none for it. The dock tab and the Agents row both ask
 * here, so the two can never disagree (spec 004 [T-05]).
 *
 * - Claude Code runs Waylode's command gate as its `PreToolUse` hook: advisory.
 * - Antigravity (`agy`) registers no `PreToolUse` hook (`workbench/agy_plugin.rs`:
 *   Antigravity 2.32.1 denies every answer that is not "allow"), so no gate runs.
 *
 * Every other launcher is left unstated: no badge is better than a guessed one.
 */
export function sessionGatePosture(launcher: TabKind): GatePosture | null {
  switch (launcher) {
    case "claude":
      return "advisory";
    case "agy":
      return "none";
    default:
      return null;
  }
}

/** The posture badge for a session, shown only when no gate runs (local Claude gets none). */
export interface GatePostureBadge {
  label: string;
  title: string;
}

export const NO_GATE_LABEL = "No gate";

export function gatePostureBadge(launcher: TabKind): GatePostureBadge | null {
  if (sessionGatePosture(launcher) !== "none") return null;
  return {
    label: NO_GATE_LABEL,
    title:
      "Waylode's command gate does not run for this agent: it has no pre-tool hook, so its commands and edits are not checked before they run. Waylode still records the files it edits.",
  };
}

export const ISOLATION_REDUCED_LABEL = "Isolation reduced";

/**
 * The badge for a session whose isolation is weaker than the policy asked for,
 * or null when it runs as asked (or without isolation at all). The reason is
 * the backend's own (`EffectiveIsolation.degraded_reason`): this never infers
 * a degradation, it only shows one the spawn path reported.
 */
export function isolationReducedBadge(isolation: EffectiveIsolation | null | undefined): GatePostureBadge | null {
  const reason = isolation?.degraded_reason?.trim();
  if (!reason) return null;
  return {
    label: ISOLATION_REDUCED_LABEL,
    title: `This session runs with less isolation than your settings ask for. ${reason}`,
  };
}

function normalizeProviderKey(provider: string, customLauncherLabel?: string | null): string {
  const raw = (provider === "shell" && customLauncherLabel ? customLauncherLabel : provider)
    .trim()
    .toLowerCase();
  if (raw === "antigravity" || raw === "agy") return "agy";
  if (raw === "gemini" || raw === "gemini-cli" || raw === "gemini cli") return "gemini";
  if (raw === "opencode" || raw === "open code" || raw === "open-code") return "opencode";
  if (raw === "cursor") return "cursor";
  if (raw === "codex" || raw === "mavi_codex" || raw === "mavi-codex") return "codex";
  if (raw === "mavi_claude" || raw === "mavi-claude" || raw === "mavi claude") return "mavi_claude";
  if (raw === "claude" || raw === "claude-code" || raw === "claude code") return "claude";
  return raw;
}

/**
 * Providers that lack a blocking pre-edit hook and therefore rely on Waylode's
 * local pre-push gate plus live tab-level file-overlap warnings.
 */
export function providerLacksPreEditHook(
  launcher: TabKind | string,
  customLauncherLabel?: string | null,
): boolean {
  const key = normalizeProviderKey(launcher, customLauncherLabel);
  return key === "agy" || key === "gemini" || key === "opencode";
}

/**
 * Live file-overlap warning badge for providers without blocking pre-edit hooks
 * (Antigravity, Gemini CLI, OpenCode). Returns null when no other agent claims
 * or edits overlapping files, or when the provider runs a native pre-edit hook.
 */
export function tabOverlapWarningBadge(
  launcher: TabKind | string,
  collision: CollisionRisk | null | undefined,
  customLauncherLabel?: string | null,
): GatePostureBadge | null {
  if (!collision || !providerLacksPreEditHook(launcher, customLauncherLabel)) return null;
  const paths: string[] = [];
  const pushUnique = (path: string) => {
    const trimmed = path.trim();
    if (trimmed && !paths.includes(trimmed)) paths.push(trimmed);
  };
  for (const item of collision.items ?? []) pushUnique(item.path);
  for (const shared of collision.shared_worktrees ?? []) {
    for (const file of shared.files ?? []) pushUnique(file);
  }
  for (const claim of collision.file_claims ?? []) pushUnique(claim.path);

  const count = Math.max(
    paths.length,
    collision.overlapping_files ?? 0,
    collision.shared_worktree_files ?? 0,
  );
  if (count <= 0) return null;

  const label = count === 1 ? "1 file overlap" : `${count} file overlaps`;
  const preview = paths.slice(0, 5).join(", ");
  const more = paths.length > 5 ? ` (+${paths.length - 5} more)` : "";
  const detail = preview ? ` Overlapping/claimed files: ${preview}${more}.` : "";
  return {
    label,
    title: `Another agent is editing or claiming files in this repository.${detail} This provider lacks a blocking pre-edit hook; Waylode's local pre-push gate remains active.`,
  };
}

export type GuardStatus = "active" | "fallback" | "unavailable";

export interface ProviderGuardCoverage {
  provider: string;
  label: string;
  loadAdmission: GuardStatus;
  commandGate: GuardStatus;
  preEditCollision: GuardStatus;
  prePushGate: GuardStatus;
  summary: string;
}

/**
 * Authoritative per-provider guard coverage matrix exposed in settings and
 * agent lists so operators can see which guards are active for each agent.
 */
export const PROVIDER_GUARD_COVERAGE: readonly ProviderGuardCoverage[] = [
  {
    provider: "claude",
    label: "Claude Code",
    loadAdmission: "active",
    commandGate: "active",
    preEditCollision: "active",
    prePushGate: "active",
    summary: "Load admission, pre-tool command gate, and pre-edit collision warnings active.",
  },
  {
    provider: "mavi_claude",
    label: "Mavi Claude",
    loadAdmission: "active",
    commandGate: "active",
    preEditCollision: "active",
    prePushGate: "active",
    summary: "Load admission (with host pressure override), command gate, and pre-edit collision warnings active.",
  },
  {
    provider: "codex",
    label: "Codex",
    loadAdmission: "active",
    commandGate: "active",
    preEditCollision: "active",
    prePushGate: "active",
    summary: "Load admission, Codex pre-tool command gate, pre-edit collision warnings, and pre-push gate active.",
  },
  {
    provider: "cursor",
    label: "Cursor",
    loadAdmission: "active",
    commandGate: "active",
    preEditCollision: "active",
    prePushGate: "active",
    summary: "Load admission, Cursor preToolUse command gate, pre-edit collision warnings, and pre-push gate active.",
  },
  {
    provider: "agy",
    label: "Antigravity",
    loadAdmission: "active",
    commandGate: "unavailable",
    preEditCollision: "fallback",
    prePushGate: "active",
    summary: "Load admission active; no blocking pre-tool hook — live tab overlap warnings and pre-push gate active.",
  },
  {
    provider: "gemini",
    label: "Gemini CLI",
    loadAdmission: "active",
    commandGate: "unavailable",
    preEditCollision: "fallback",
    prePushGate: "active",
    summary: "Load admission active; no blocking pre-tool hook — live tab overlap warnings and pre-push gate active.",
  },
  {
    provider: "opencode",
    label: "OpenCode",
    loadAdmission: "active",
    commandGate: "unavailable",
    preEditCollision: "fallback",
    prePushGate: "active",
    summary: "Load admission active; no blocking pre-tool hook — live tab overlap warnings and pre-push gate active.",
  },
];

export function providerGuardCoverage(
  provider: TabKind | string,
  customLauncherLabel?: string | null,
): ProviderGuardCoverage | null {
  const key = normalizeProviderKey(provider, customLauncherLabel);
  return PROVIDER_GUARD_COVERAGE.find((entry) => entry.provider === key) ?? null;
}

function guardStatusLabel(status: GuardStatus, fallbackLabel: string): string {
  if (status === "active") return "Active";
  if (status === "fallback") return fallbackLabel;
  return "Unavailable";
}

export function guardCoverageTooltip(coverage: ProviderGuardCoverage): string {
  return [
    `Load admission: ${guardStatusLabel(coverage.loadAdmission, "Active")}`,
    `Command gate: ${guardStatusLabel(coverage.commandGate, "Fallback")}`,
    `Pre-edit collision: ${guardStatusLabel(coverage.preEditCollision, "Tab warning + pre-push gate")}`,
  ].join(" · ");
}
