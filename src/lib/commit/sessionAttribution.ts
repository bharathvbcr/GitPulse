// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { identityKey, isCaseInsensitiveFs } from "../repos/paths";
import type { CommitSessionContext } from "../stores/repoStore";
import type { TerminalSessionRecord } from "../terminal/sessionRegistry";

/**
 * Per-tab commit session attribution preference:
 * - `"auto"`: default to the active (or sole) terminal session for this checkout,
 *   or remain unattributed when multiple sessions are ambiguous.
 * - `"unattributed"`: explicitly omit `sessionContext` on commits.
 * - any other string: explicit backend `sessionId` selected by the user.
 */
export type CommitSessionSelection = "auto" | "unattributed" | string;

export interface ResolvedCommitSession {
  /** Resolved payload to forward to `cmd_commit` / `cmd_quick_commit`, or `null` when unattributed. */
  context: CommitSessionContext | null;
  /** The terminal session record backing `context`, when matched. */
  selectedSession: TerminalSessionRecord | null;
  /** True when `"auto"` mode sees multiple running sessions with no single active focus. */
  ambiguous: boolean;
  /** Running terminal sessions in this checkout that carry a backend `sessionId`. */
  candidates: TerminalSessionRecord[];
}

/**
 * Filters `records` to sessions running in `repoPath` that carry a backend `sessionId`.
 *
 * Matches either the session's `checkout` (for cross-worktree hosted agents) or
 * its owning `repoPath` using canonical identity keys.
 */
export function sessionsForCheckout(
  records: readonly TerminalSessionRecord[],
  repoPath: string | null,
): TerminalSessionRecord[] {
  if (!repoPath) return [];
  const pathOptions = { caseInsensitive: isCaseInsensitiveFs() };
  const targetKey = identityKey(repoPath, pathOptions);
  const seen = new Set<string>();
  const matched: TerminalSessionRecord[] = [];
  for (const record of records) {
    const sid = record.sessionId?.trim();
    if (!sid || seen.has(sid)) continue;
    const checkoutPath = record.checkout ?? record.repoPath;
    if (
      identityKey(checkoutPath, pathOptions) !== targetKey &&
      identityKey(record.repoPath, pathOptions) !== targetKey
    ) {
      continue;
    }
    seen.add(sid);
    matched.push(record);
  }
  return matched;
}

/** Converts a registered terminal session record into a `CommitSessionContext` payload. */
export function toCommitSessionContext(record: TerminalSessionRecord): CommitSessionContext | null {
  const sessionId = record.sessionId?.trim();
  if (!sessionId) return null;
  const actorKind = record.launcher?.trim() || "agent";
  const summary = record.title?.trim() || record.label?.trim() || null;
  return {
    sessionId,
    actorKind,
    summary,
  };
}

/** Compact human-readable label for a terminal session in the composer attribution picker. */
export function sessionDisplayLabel(record: TerminalSessionRecord): string {
  const title = record.title?.trim();
  const label = record.label?.trim() || record.launcher?.trim() || "Session";
  return title ? `${label} · ${title}` : label;
}

/**
 * Resolves the effective commit `sessionContext` for a checkout tab from the
 * per-tab `selection` and the live `terminalSessions` registry.
 */
export function resolveCommitSession(
  selection: CommitSessionSelection | null | undefined,
  records: readonly TerminalSessionRecord[],
  repoPath: string | null,
): ResolvedCommitSession {
  const candidates = sessionsForCheckout(records, repoPath);
  const normalized = selection?.trim() || "auto";

  if (normalized === "unattributed") {
    return {
      context: null,
      selectedSession: null,
      ambiguous: false,
      candidates,
    };
  }

  if (normalized !== "auto") {
    const explicit = candidates.find((record) => record.sessionId?.trim() === normalized);
    if (explicit) {
      return {
        context: toCommitSessionContext(explicit),
        selectedSession: explicit,
        ambiguous: false,
        candidates,
      };
    }
  }

  if (candidates.length === 0) {
    return {
      context: null,
      selectedSession: null,
      ambiguous: false,
      candidates,
    };
  }

  if (candidates.length === 1) {
    const sole = candidates[0];
    return {
      context: toCommitSessionContext(sole),
      selectedSession: sole,
      ambiguous: false,
      candidates,
    };
  }

  const active = candidates.filter((record) => record.isActive);
  if (active.length === 1) {
    const focused = active[0];
    return {
      context: toCommitSessionContext(focused),
      selectedSession: focused,
      ambiguous: false,
      candidates,
    };
  }

  return {
    context: null,
    selectedSession: null,
    ambiguous: true,
    candidates,
  };
}
