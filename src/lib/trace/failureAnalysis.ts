// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createAsyncGuard, type AsyncGuard } from "../async/guard";
import { invoke } from "../ipc/invoke";
import { isRecord } from "../record";
import { formatError } from "../ui/formatError";

/**
 * Why a step failed, as `cmd_failure_analysis` answers (src-tauri/src/trace/report.rs).
 * The command returns free-form JSON, so `parseFailureAnalysis` reads it field by field
 * and refuses any other shape.
 */

export type SuspectConfidence = "high" | "medium" | "low";

/** Only replays make a suspect anything but `suspected`. */
export type SuspectStatus = "suspected" | "supported" | "refuted";

export interface TraceStep {
  /** A link, such as `event:01J...` or `campaign:camp-1/verify`. */
  step: string;
  at: string;
  session_id: string | null;
  label: string;
}

export interface FailedStep extends TraceStep {
  outcome: string;
  error_class: string | null;
  /** Another step stopped it, so there is nothing of it to replay. */
  never_ran: boolean;
  /** Later commands and edits of the same agent that passed; null when they were not counted. */
  passed_since: number | null;
}

/** How current the ledger was that the answer was read from. */
export interface RecordAge {
  as_of: string | null;
  /** When the agents' transcripts were last read into it, if the basis is `catch_up_state`. */
  last_catch_up: string | null;
  last_catch_up_basis: string;
  /** What the agents did a moment ago may not be in it. */
  stale: boolean;
  stale_reason: string;
}

export interface Suspect extends TraceStep {
  category: string;
  confidence: SuspectConfidence;
  status: SuspectStatus;
  evidence: string[];
  evidence_total: number;
  /** The one input to change in a replay, and what to hold. */
  swap: string;
}

export interface ReplayCounts {
  category: string;
  step: string | null;
  /** The least number of further replays that could settle it; null once it is settled. */
  needed: { change: number; baseline: number } | null;
  baseline_runs: number;
}

export interface FailureAnalysis {
  /** False when there was no ledger to look in. */
  available: boolean;
  note: string | null;
  ledger: RecordAge;
  failure: FailedStep | null;
  suspects: Suspect[];
  suspects_total: number;
  first_divergence: (TraceStep & { reason: string }) | null;
  gaps: string[];
  gaps_total: number;
  trials: ReplayCounts[];
  truncated: boolean;
}

/** Which failure is meant: one of these, and `nodeId` only with `campaignId`. */
export interface FailureSelector {
  campaignId?: string;
  nodeId?: string;
  handoffId?: string;
  sessionId?: string;
  eventUlid?: string;
}

/** Fewest replays on each side before they settle anything: `trials::MIN_RUNS`. */
export const MIN_REPLAYS = 3;

function refuse(where: string): never {
  throw new Error(`Waylode couldn't read the answer: ${where} is missing or has an unexpected form.`);
}

function record(value: unknown, where: string): Record<string, unknown> {
  return isRecord(value) ? value : refuse(where);
}

function text(value: unknown, where: string): string {
  return typeof value === "string" ? value : refuse(where);
}

function textOrNull(value: unknown, where: string): string | null {
  return value === null ? null : text(value, where);
}

function flag(value: unknown, where: string): boolean {
  return typeof value === "boolean" ? value : refuse(where);
}

function count(value: unknown, where: string): number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : refuse(where);
}

function list<T>(value: unknown, where: string, read: (item: unknown, where: string) => T): T[] {
  return Array.isArray(value) ? value.map((item, i) => read(item, `${where}[${i}]`)) : refuse(where);
}

function oneOf<T extends string>(value: unknown, known: readonly T[], where: string): T {
  return known.find((name) => name === value) ?? refuse(where);
}

function traceStep(raw: Record<string, unknown>, where: string): TraceStep {
  return {
    step: text(raw.step, `${where}.step`),
    at: text(raw.at, `${where}.at`),
    session_id: textOrNull(raw.session_id, `${where}.session_id`),
    label: text(raw.label, `${where}.label`),
  };
}

function suspect(value: unknown, where: string): Suspect {
  const raw = record(value, where);
  return {
    ...traceStep(raw, where),
    category: text(raw.category, `${where}.category`),
    confidence: oneOf(raw.confidence, ["high", "medium", "low"], `${where}.confidence`),
    status: oneOf(raw.status, ["suspected", "supported", "refuted"], `${where}.status`),
    evidence: list(raw.evidence, `${where}.evidence`, text),
    evidence_total: count(raw.evidence_total, `${where}.evidence_total`),
    swap: text(raw.swap, `${where}.swap`),
  };
}

function replayCounts(value: unknown, where: string): ReplayCounts {
  const raw = record(value, where);
  const needed = raw.needed === null ? null : record(raw.needed, `${where}.needed`);
  return {
    category: text(raw.category, `${where}.category`),
    step: textOrNull(raw.step, `${where}.step`),
    needed: needed && {
      change: count(needed.change, `${where}.needed.change`),
      baseline: count(needed.baseline, `${where}.needed.baseline`),
    },
    baseline_runs: count(record(raw.baseline, `${where}.baseline`).runs, `${where}.baseline.runs`),
  };
}

/** Reads the command's answer; throws when it is not one. */
export function parseFailureAnalysis(value: unknown): FailureAnalysis {
  const raw = record(value, "answer");
  const ledger = record(raw.ledger, "ledger");
  const failure = raw.failure === null ? null : record(raw.failure, "failure");
  const divergence = raw.first_divergence === null ? null : record(raw.first_divergence, "first_divergence");
  return {
    available: flag(raw.available, "available"),
    note: textOrNull(raw.note, "note"),
    ledger: {
      as_of: textOrNull(ledger.as_of, "ledger.as_of"),
      last_catch_up: textOrNull(ledger.last_catch_up, "ledger.last_catch_up"),
      last_catch_up_basis: text(ledger.last_catch_up_basis, "ledger.last_catch_up_basis"),
      stale: flag(ledger.stale, "ledger.stale"),
      stale_reason: text(ledger.stale_reason, "ledger.stale_reason"),
    },
    failure: failure && {
      ...traceStep(failure, "failure"),
      outcome: text(failure.outcome, "failure.outcome"),
      error_class: textOrNull(failure.error_class, "failure.error_class"),
      never_ran: flag(failure.never_ran, "failure.never_ran"),
      passed_since: failure.passed_since === null ? null : count(failure.passed_since, "failure.passed_since"),
    },
    suspects: list(raw.suspects, "suspects", suspect),
    suspects_total: count(raw.suspects_total, "suspects_total"),
    first_divergence: divergence && {
      ...traceStep(divergence, "first_divergence"),
      reason: text(divergence.reason, "first_divergence.reason"),
    },
    gaps: list(raw.gaps, "gaps", text),
    gaps_total: count(raw.gaps_total, "gaps_total"),
    trials: list(raw.trials, "trials", replayCounts),
    truncated: flag(raw.truncated, "truncated"),
  };
}

export async function getFailureAnalysis(
  repoPath: string,
  selector: FailureSelector,
): Promise<FailureAnalysis> {
  return parseFailureAnalysis(
    await invoke<unknown>("cmd_failure_analysis", { repoPath, ...selector }),
  );
}

/** When the agents' transcripts were last read into the ledger; null when no finished read is known. */
export function transcriptsReadAt(analysis: FailureAnalysis): string | null {
  const { last_catch_up, last_catch_up_basis } = analysis.ledger;
  return last_catch_up_basis === "catch_up_state" ? last_catch_up : null;
}

const CATEGORIES: Readonly<Record<string, string>> = {
  statement: "A statement it relied on",
  handoff: "A handoff it relied on",
  memory: "Memory and instruction files",
  tool_schema: "Tool definitions",
  permission: "Permissions",
  model: "Model",
  prompt: "Prompt",
  code: "Code it started from",
  tool_call: "The tool call itself",
  environment: "Environment (time limit, load, service)",
};

export function categoryLabel(category: string): string {
  return CATEGORIES[category] ?? category.replaceAll("_", " ");
}

function trialOf(analysis: FailureAnalysis, of: Suspect): ReplayCounts | undefined {
  return analysis.trials.find((trial) => trial.category === of.category && trial.step === of.step);
}

/** What the replays say about a suspect, in words. None of them says "proven". */
export function replayLabel(analysis: FailureAnalysis, of: Suspect): string {
  if (of.status === "supported") return "Supported by replays";
  if (of.status === "refuted") return "Refuted by replays";
  return trialOf(analysis, of) ? "Replays undecided" : "Not tested by a replay";
}

export interface NextExperiment {
  /** The suspect's place in the list, from 1. */
  place: number;
  suspect: Suspect;
  /** The least number of further replays that could settle it. */
  needed: { change: number; baseline: number };
}

/** The replay to run next: for the best suspect that replays have neither supported nor refuted. */
export function nextExperiment(analysis: FailureAnalysis): NextExperiment | null {
  const index = analysis.suspects.findIndex((s) => s.status === "suspected");
  const open = analysis.suspects[index];
  if (!open) return null;
  // An unchanged replay counts for every suspect of the failure.
  const unchanged = Math.max(0, ...analysis.trials.map((trial) => trial.baseline_runs));
  return {
    place: index + 1,
    suspect: open,
    needed: trialOf(analysis, open)?.needed ?? {
      change: MIN_REPLAYS,
      baseline: Math.max(0, MIN_REPLAYS - unchanged),
    },
  };
}

/** One campaign step a person asked about, and how far the answer is. */
export interface FailureQuestion {
  campaignId: string;
  nodeId: string;
  title: string;
  answer:
    | { phase: "loading" }
    | { phase: "error"; message: string }
    | { phase: "ready"; analysis: FailureAnalysis };
}

/**
 * Asks about one step at a time. `show` gets the open question, or null; an answer that
 * arrives after another question, or after `close`, is dropped.
 */
export function createFailureQuestions(show: (question: FailureQuestion | null) => void) {
  let guard: AsyncGuard | null = null;
  return {
    async ask(repoPath: string, step: Pick<FailureQuestion, "campaignId" | "nodeId" | "title">) {
      guard?.cancel();
      const mine = createAsyncGuard();
      guard = mine;
      show({ ...step, answer: { phase: "loading" } });
      let answer: FailureQuestion["answer"];
      try {
        const { campaignId, nodeId } = step;
        answer = { phase: "ready", analysis: await getFailureAnalysis(repoPath, { campaignId, nodeId }) };
      } catch (err) {
        answer = { phase: "error", message: formatError(err) };
      }
      if (mine.isLive()) show({ ...step, answer });
    },
    close() {
      guard?.cancel();
      guard = null;
      show(null);
    },
  };
}
