// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  mergeActionEntries,
  type AgentActionEntry,
} from "../agents/activity";
import type { PolicyVerdict } from "../stores/harnessStore";
import type { LedgerEvent } from "./types";

/**
 * Turns durable ledger rows into the journal entries the UI already renders.
 *
 * The journal used to *be* the record: a 200-entry array in browser memory,
 * erased by a reload and blind to anything that happened while the app was
 * closed. It is now a projection — the ledger on disk is the record, and this
 * is one view of it. Everything here is pure so the mapping can be tested
 * without a webview.
 */

/** Verbs the journal already knows, derived from a dotted ledger action. */
export function kindForAction(action: string): string {
  const [family, verb] = action.split(".", 2);
  if (!verb) return family || "action";
  switch (`${family}.${verb}`) {
    case "git.commit":
      return "commit";
    case "git.push":
      return "push";
    case "git.pull":
      return "pull";
    case "git.fetch":
      return "fetch";
    case "git.merge":
      return "merge";
    case "git.rebase":
      return "rebase";
    case "git.checkout":
    case "git.switch":
      return "checkout";
    case "git.branch":
      return "branch";
    case "git.add":
      return "stage";
    case "git.restore":
      return "discard";
    case "git.stash":
      return "stash";
    case "git.worktree":
      return "worktree";
    case "git.cherry_pick":
      return "cherry-pick";
    case "git.revert":
      return "revert";
    case "git.reset":
      return "reset";
    case "git.tag":
      return "tag";
    default:
      // A verb this build does not map still reaches the journal under its own
      // name. Dropping it would make the record quieter than the truth.
      return family === "file" ? "edit" : verb;
  }
}

/**
 * Parses the verdict a row carries.
 *
 * A row with no verdict returns null, which the journal renders as "no policy
 * decision" — deliberately not as an approval. Unparseable JSON returns null
 * for the same reason: a verdict we cannot read is not a verdict that passed.
 */
export function verdictOf(event: LedgerEvent): PolicyVerdict | null {
  if (!event.verdict_json) return null;
  try {
    return JSON.parse(event.verdict_json) as PolicyVerdict;
  } catch {
    return null;
  }
}

/** A human-readable target for the journal line. */
export function labelFor(event: LedgerEvent): string {
  return event.object ?? event.action;
}

/**
 * When the event happened, in epoch milliseconds.
 *
 * `ts_utc` is the append clock: a transcript or reflog row is written when a
 * catch-up pass reads it, which can be days after the call. The source's own
 * time rides in `detail_json.occurred_at` (the event contract has no field for
 * it). A row without one, from an older writer or a source with no clock of
 * its own, or with one that does not parse, is shown at `ts_utc`.
 */
export function eventTimeMs(event: LedgerEvent): number {
  if (event.detail_json) {
    try {
      const detail = JSON.parse(event.detail_json) as { occurred_at?: unknown };
      if (typeof detail.occurred_at === "string") {
        const occurred = Date.parse(detail.occurred_at);
        if (Number.isFinite(occurred)) return occurred;
      }
    } catch {
      // An unreadable detail says nothing about time; fall through.
    }
  }
  return Date.parse(event.ts_utc);
}

/**
 * Rows the ledger keeps for a run's timeline (`runTimeline.ts`) and that are
 * not actions: a response's token counts, a lifecycle change of a session, and
 * what agents send each other, which the agent inbox shows; or for tracing a
 * failure: the inputs a step ran on, a failed tool result (a failed command or
 * edit has a row of its own), a turn that ended because the request to the model
 * failed, and how a replay went, which is an experiment and no failure of the
 * repository. Most arrive on every response, state change and
 * message, so the action journal, which is a list of things done, would be
 * mostly them. A campaign's step has one row when it is over and stays in it.
 */
const TIMELINE_ONLY_ACTIONS: readonly string[] = [
  "session.usage",
  "session.state",
  "session.context",
  "session.tool_error",
  "session.turn_error",
  "agent.message",
  "agent.handoff",
  "agent.statement",
  "trace.replay",
];

/** Whether a row belongs in the action journal. */
export function isJournalEvent(event: LedgerEvent): boolean {
  return !TIMELINE_ONLY_ACTIONS.includes(event.action);
}

/**
 * Projects one durable event into a journal entry.
 *
 * `ok` is false for anything the gate blocked or that ran and failed — the two
 * remain distinguishable through the event's own `outcome`, which the detail
 * view reads.
 */
export function eventToAction(event: LedgerEvent): AgentActionEntry {
  return {
    // SQLite row ids are only monotonic inside one repository, and ephemeral
    // UI rows use the same number domain. The durable ULID plus repository is
    // the identity; the numeric id remains the paging/sort cursor.
    identity: JSON.stringify(["ledger", event.repo_path, event.ulid, event.id]),
    id: event.id,
    ts: eventTimeMs(event),
    kind: kindForAction(event.action),
    label: labelFor(event),
    ok: event.outcome === "ok",
    verdict: verdictOf(event),
  };
}

/**
 * Merges newly-read events into the journal, newest last, without duplicates.
 *
 * A durable identity is repository + ULID (+ its local cursor), so equal
 * numeric ids in different ledgers and ephemeral rows cannot suppress one
 * another. Re-reading the same row still collapses as expected when a
 * notification and a poll race.
 */
export function mergeEvents(
  existing: AgentActionEntry[],
  events: LedgerEvent[],
  displayCap: number
): AgentActionEntry[] {
  const actions = events.filter(isJournalEvent);
  if (actions.length === 0) return existing;
  const merged = mergeActionEntries(
    existing,
    actions.map(eventToAction),
    displayCap,
  );
  // A *display* cap, not a data cap: the rows beyond it are still on disk and
  // still reachable by paging. That is the whole difference from the ring
  // buffer this replaced.
  return merged;
}
