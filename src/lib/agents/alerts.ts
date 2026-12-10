/**
 * Unified urgent agent alerts across PTY terminal sessions, the header Agents
 * plane, and live Mavi threads.
 */

import { displayName, identityKey, isCaseInsensitiveFs, sameRepo, type PathIdentityOptions } from "../repos/paths";
import { activityAttentionLabel, activityToAgentStatus, type SessionActivity } from "../terminal/sessionActivity";
import type { TerminalSessionRecord } from "../terminal/sessionRegistry";
import { cleanTabName, isGenericLauncherTitle, launcherLabel, stripTitleSpinner, type LauncherKind } from "../terminal/tabs";
import { STATUS_LABEL, targetLabel, type ThreadRecord, type ThreadStatus } from "../mavi/threads";
import type { MaviSummary } from "../mavi/types";
import type { AgentPlane, AgentRow, AttentionReason } from "./plane";

export interface AlertCheckoutTab {
  path: string;
  label?: string;
}

export type AgentAlertSeverity = "danger" | "warn";
export type AgentAlertSource = "terminal" | "plane" | "mavi";

export interface AgentAlert {
  id: string;
  source: AgentAlertSource;
  severity: AgentAlertSeverity;
  label: string;
  detail: string | null;
  agentName: string;
  launcher: LauncherKind | null;
  repoPath: string;
  repository: string;
  checkoutName: string | null;
  sessionId: string | null;
  terminalKey: string | null;
  maviKey: string | null;
  canReveal: boolean;
  isActive: boolean;
  at: number;
}

export interface RepoAlertSummary {
  count: number;
  failedCount: number;
  waitingCount: number;
  severity: AgentAlertSeverity;
  topLabel: string;
  topReason: AttentionReason | null;
}

export interface AgentAlertSnapshot {
  alerts: readonly AgentAlert[];
  total: number;
  failedCount: number;
  waitingCount: number;
  highestSeverity: AgentAlertSeverity | null;
  byRepo: ReadonlyMap<string, RepoAlertSummary>;
}

export interface MaviAlertRecord {
  record: Pick<ThreadRecord, "key" | "title" | "target" | "lastActivityAt" | "sessionId">;
  status: ThreadStatus;
  summary?: Pick<MaviSummary, "phase" | "last_activity_ms"> | null;
}

export interface DeriveAgentAlertsInput {
  plane?: Pick<AgentPlane, "roots"> | null;
  sessions?: readonly Pick<
    TerminalSessionRecord,
    "key" | "repoPath" | "checkout" | "label" | "launcher" | "status" | "sessionId" | "title" | "isActive" | "attention" | "reveal"
  >[];
  activity?: ReadonlyMap<string, SessionActivity>;
  mavi?: readonly MaviAlertRecord[];
  checkouts?: readonly AlertCheckoutTab[];
  paths?: PathIdentityOptions;
}

const PLANE_REASONS: readonly AttentionReason[] = ["error", "needs-you", "pending", "blocked", "signalled"];
const PLANE_LABELS: Partial<Record<AttentionReason, string>> = {
  error: "Failed",
  "needs-you": "Needs you",
  pending: "Waiting",
  blocked: "Blocked",
  signalled: "Asked",
};
const LAUNCHERS = new Set(["shell", "claude", "codex", "manvi", "grok", "agy", "browser"]);

const higher = (a: AgentAlertSeverity, b: AgentAlertSeverity): AgentAlertSeverity =>
  a === "danger" || b === "danger" ? "danger" : "warn";

function asLauncher(raw: string | null | undefined): LauncherKind | null {
  const lower = raw?.trim().toLowerCase();
  return lower && LAUNCHERS.has(lower) ? (lower as LauncherKind) : null;
}

function cleanTitle(title: string | null | undefined, fallback: string, launcher: LauncherKind | null): string {
  const cleaned = title ? stripTitleSpinner(cleanTabName(title, 96)).replace(/^[✳✦★•]+\s+/u, "").trim() : "";
  if (cleaned && (!launcher || !isGenericLauncherTitle(cleaned, launcher))) return cleaned;
  return cleanTabName(fallback, 64) || (launcher ? launcherLabel(launcher) : "Agent");
}

function repoDisplay(
  repoPath: string,
  checkoutPath: string | null | undefined,
  checkouts: readonly AlertCheckoutTab[],
  paths: PathIdentityOptions,
): { repository: string; checkoutName: string | null } {
  const matched = checkouts.find((tab) => sameRepo(tab.path, repoPath, paths));
  const repository = cleanTabName(matched?.label || displayName(repoPath), 64) || "Repository";
  let checkoutName: string | null = null;
  if (checkoutPath && repoPath && !sameRepo(checkoutPath, repoPath, paths)) {
    const leaf = cleanTabName(displayName(checkoutPath), 64);
    const prefix = `${repository}.`;
    checkoutName = leaf.startsWith(prefix) && leaf.length > prefix.length ? leaf.slice(prefix.length) : leaf || null;
  }
  return { repository, checkoutName };
}

export function deriveAgentAlerts(input: DeriveAgentAlertsInput): AgentAlertSnapshot {
  const paths = input.paths ?? { caseInsensitive: isCaseInsensitiveFs() };
  const checkouts = input.checkouts ?? [];
  const sessions = input.sessions ?? [];
  const activity = input.activity ?? new Map<string, SessionActivity>();

  const alertsById = new Map<string, AgentAlert>();
  const idBySessionId = new Map<string, string>();
  const idByKey = new Map<string, string>();
  const termByKey = new Map<string, (typeof sessions)[number]>();
  const termBySessionId = new Map<string, (typeof sessions)[number]>();

  for (const s of sessions) {
    termByKey.set(s.key, s);
    if (s.sessionId) termBySessionId.set(s.sessionId, s);

    const live = s.sessionId ? activity.get(s.sessionId) : undefined;
    const actStatus = activityToAgentStatus(live);
    const rawAtt = cleanTabName(s.attention ?? "", 48) || null;

    let severity: AgentAlertSeverity | null = null;
    let label: string | null = null;
    let detail: string | null = live?.attention?.detail ?? null;

    if (s.status === "error" || actStatus?.state === "error") {
      severity = "danger";
      label = "Failed";
      detail ??= actStatus?.detail ?? null;
    } else if (rawAtt && /^(failed|error|crashed|stopped on an error)\b/i.test(rawAtt)) {
      severity = "danger";
      label = "Failed";
    } else if (actStatus?.state === "blocked") {
      severity = "warn";
      label = activityAttentionLabel(live) ?? "Needs input";
      detail ??= actStatus.detail ?? null;
    } else if (rawAtt) {
      severity = "warn";
      label = rawAtt;
    }
    if (!severity || !label) continue;

    const id = s.sessionId ? `pty:${s.sessionId}` : `term:${s.key}`;
    const launcher = s.launcher ?? "shell";
    const { repository, checkoutName } = repoDisplay(s.repoPath, s.checkout, checkouts, paths);
    alertsById.set(id, {
      id,
      source: "terminal",
      severity,
      label,
      detail,
      agentName: cleanTitle(s.title ?? live?.title, s.label || launcherLabel(launcher), launcher),
      launcher,
      repoPath: s.repoPath,
      repository,
      checkoutName,
      sessionId: s.sessionId ?? null,
      terminalKey: s.key,
      maviKey: null,
      canReveal: typeof s.reveal === "function",
      isActive: Boolean(s.isActive),
      at: live?.attention?.at ?? live?.lastOutputAt ?? 0,
    });
    idByKey.set(s.key, id);
    if (s.sessionId) idBySessionId.set(s.sessionId, id);
  }

  const walk = (rows: readonly AgentRow[]) => {
    for (const row of rows) {
      const reason = PLANE_REASONS.find((r) => row.attention.includes(r)) ?? null;
      if (reason) {
        const severity: AgentAlertSeverity = reason === "error" ? "danger" : "warn";
        const existingId = (row.sessionId ? idBySessionId.get(row.sessionId) : undefined) ?? (row.liveKey ? idByKey.get(row.liveKey) : undefined);
        if (existingId) {
          const existing = alertsById.get(existingId);
          if (existing) {
            const merged = higher(existing.severity, severity);
            alertsById.set(existingId, {
              ...existing,
              severity: merged,
              label: merged === "danger" ? "Failed" : existing.label,
              detail: existing.detail ?? row.attentionDetail ?? null,
              at: Math.max(existing.at, row.attentionAt ?? 0),
            });
          }
        } else {
          const term = (row.liveKey ? termByKey.get(row.liveKey) : undefined) ?? (row.sessionId ? termBySessionId.get(row.sessionId) : undefined);
          const id = row.sessionId ? `pty:${row.sessionId}` : row.liveKey ? `term:${row.liveKey}` : `plane:${row.id}`;
          const launcher = asLauncher(row.launcher ?? term?.launcher ?? row.kind);
          const repoPath = row.repoPath || term?.repoPath || "";
          const { repository, checkoutName } = repoDisplay(repoPath, row.checkoutPath ?? row.worktreePath ?? term?.checkout, checkouts, paths);
          const terminalKey = row.liveKey ?? term?.key ?? null;
          const sessionId = row.sessionId ?? term?.sessionId ?? null;
          alertsById.set(id, {
            id,
            source: term ? "terminal" : "plane",
            severity,
            label: PLANE_LABELS[reason] ?? "Needs you",
            detail: row.attentionDetail ?? (row.attentionLabel || null),
            agentName: cleanTitle(row.session || term?.title, term?.label || (launcher ? launcherLabel(launcher) : row.kind || "Agent"), launcher),
            launcher,
            repoPath,
            repository: row.repoLabel || repository,
            checkoutName,
            sessionId,
            terminalKey,
            maviKey: null,
            canReveal: Boolean((term && typeof term.reveal === "function") || repoPath),
            isActive: Boolean(term?.isActive),
            at: row.attentionAt ?? 0,
          });
          if (terminalKey) idByKey.set(terminalKey, id);
          if (sessionId) idBySessionId.set(sessionId, id);
        }
      }
      if (row.children.length > 0) walk(row.children);
    }
  };
  if (input.plane?.roots?.length) walk(input.plane.roots);

  for (const entry of input.mavi ?? []) {
    if (entry.status !== "failed" && entry.status !== "needs_you") continue;
    const { record } = entry;
    const repoPath = record.target.kind === "local" ? record.target.root : "";
    const resolved = repoPath
      ? repoDisplay(repoPath, repoPath, checkouts, paths)
      : { repository: targetLabel(record.target), checkoutName: null };
    alertsById.set(`mavi:${record.key}`, {
      id: `mavi:${record.key}`,
      source: "mavi",
      severity: entry.status === "failed" ? "danger" : "warn",
      label: STATUS_LABEL[entry.status],
      detail: null,
      agentName: cleanTabName(record.title, 96) || "Mavi thread",
      launcher: null,
      repoPath,
      repository: resolved.repository,
      checkoutName: resolved.checkoutName,
      sessionId: record.sessionId ?? null,
      terminalKey: null,
      maviKey: record.key,
      canReveal: true,
      isActive: false,
      at: entry.summary?.last_activity_ms ?? record.lastActivityAt ?? 0,
    });
  }

  const alerts = Array.from(alertsById.values()).sort((a, b) =>
    a.severity !== b.severity ? (a.severity === "danger" ? -1 : 1) : b.at - a.at || a.id.localeCompare(b.id),
  );

  let failedCount = 0;
  let waitingCount = 0;
  const byRepo = new Map<string, RepoAlertSummary>();
  for (const a of alerts) {
    if (a.severity === "danger") failedCount += 1;
    else waitingCount += 1;
    if (!a.repoPath) continue;
    const key = identityKey(a.repoPath, paths);
    if (!key) continue;
    const cur = byRepo.get(key);
    if (!cur) {
      byRepo.set(key, {
        count: 1,
        failedCount: a.severity === "danger" ? 1 : 0,
        waitingCount: a.severity === "warn" ? 1 : 0,
        severity: a.severity,
        topLabel: a.label,
        topReason: a.severity === "danger" ? "error" : "needs-you",
      });
    } else {
      const sev = higher(cur.severity, a.severity);
      byRepo.set(key, {
        count: cur.count + 1,
        failedCount: cur.failedCount + (a.severity === "danger" ? 1 : 0),
        waitingCount: cur.waitingCount + (a.severity === "warn" ? 1 : 0),
        severity: sev,
        topLabel: cur.severity === "danger" ? cur.topLabel : a.severity === "danger" ? a.label : cur.topLabel,
        topReason: sev === "danger" ? "error" : cur.topReason,
      });
    }
  }

  return {
    alerts,
    total: alerts.length,
    failedCount,
    waitingCount,
    highestSeverity: failedCount > 0 ? "danger" : waitingCount > 0 ? "warn" : null,
    byRepo,
  };
}

export function formatPillAlertSummary(summary: Pick<AgentAlertSnapshot, "total" | "failedCount">): string | null {
  if (summary.total <= 0) return null;
  return summary.total === 1 ? (summary.failedCount === 1 ? "1 failed" : "1 alert") : `${summary.total} alerts`;
}
