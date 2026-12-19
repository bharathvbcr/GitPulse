// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { PolicyVerdict } from "../stores/harnessStore";

/**
 * A record of one guarded action GitPulse performed.
 *
 * When an agent drives the client, actions arrive faster than anyone watches;
 * the journal is what makes "what just happened to my repository" answerable
 * after the fact, including which actions ran with no policy gate at all.
 */
export interface AgentActionEntry {
  /** Stable render/dedup identity; unlike `id`, it is namespaced by source. */
  identity: string;
  id: number;
  ts: number;
  /** Coarse verb: commit, push, rebase, stage, discard, edit, worktree… */
  kind: string;
  /** Human-readable target: branch name, file path, remote… */
  label: string;
  ok: boolean;
  /** The policy decision it ran under, when one exists. */
  verdict: PolicyVerdict | null;
}

/**
 * How many journal entries the UI holds for display.
 *
 * This was the ring-buffer size — the hard limit on how much history existed
 * at all, and everything past it was gone. The durable ledger is now the
 * record, so this is a *display* cap: rows beyond it are on disk and reachable
 * by paging `cmd_ledger_tail`.
 */
export const MAX_AGENT_ACTIONS = 200;

let nextId = 1;

export function makeAgentAction(
  input: { kind: string; label: string; ok: boolean; verdict?: AgentActionEntry["verdict"] },
  now: number = Date.now(),
  repository: string = "",
): AgentActionEntry {
  const { kind, label, ok, verdict = null } = input;
  const id = nextId++;
  return {
    identity: JSON.stringify(["ephemeral", repository, id]),
    id,
    ts: now,
    kind,
    label,
    ok,
    verdict,
  };
}

/** Immutable append that keeps the newest entries past the cap. */
export function appendAction(
  list: AgentActionEntry[],
  entry: AgentActionEntry
): AgentActionEntry[] {
  const next = list.length >= MAX_AGENT_ACTIONS ? list.slice(1) : list.slice();
  next.push(entry);
  return next;
}

/**
 * Merges journal rows from different sources by their stable identity.
 * Timestamps own cross-source ordering because SQLite and ephemeral numeric
 * ids are independent domains.
 */
export function mergeActionEntries(
  existing: AgentActionEntry[],
  incoming: AgentActionEntry[],
  displayCap: number = MAX_AGENT_ACTIONS,
): AgentActionEntry[] {
  if (incoming.length === 0) return existing;
  const seen = new Set(existing.map((entry) => entry.identity));
  const merged = existing.slice();
  for (const entry of incoming) {
    if (seen.has(entry.identity)) continue;
    seen.add(entry.identity);
    merged.push(entry);
  }
  merged.sort((a, b) => {
    const timeOrder = a.ts - b.ts;
    return Number.isFinite(timeOrder) && timeOrder !== 0
      ? timeOrder
      : a.id - b.id || a.identity.localeCompare(b.identity);
  });
  return merged.length > displayCap
    ? merged.slice(merged.length - displayCap)
    : merged;
}
