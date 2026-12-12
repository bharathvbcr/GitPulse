/**
 * Pure helpers for the CI Diagnosis Drawer:
 * - Branch-to-workbench-run lookup so CI fixes route to the originating agent
 *   session via `SendToAgent.svelte` when a tracked workbench run owns the branch.
 * - Sanitized, UTF-8 byte-bounded prompt composition respecting
 *   `AGENT_MESSAGE_MAX_BYTES` before sending to any agent target.
 * - Log line search, step duration formatting, and check status classification.
 */

import { safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import { listRecentTaskRuns, type AttentionSignal, type TaskRun } from "../workbench/client";
import type { CiLogLine, PullRequestCheckEntry, WorkflowJobInfo } from "./types";

const ACTIVE_RUN_STATES: ReadonlySet<TaskRun["state"]> = new Set([
  "running",
  "starting",
  "unresolved",
  "prepared",
]);

const FAILURE_TOKENS: ReadonlySet<string> = new Set([
  "FAILURE",
  "ERROR",
  "TIMED_OUT",
  "STARTUP_FAILURE",
  "ACTION_REQUIRED",
  "STALE",
  "CANCELLED",
]);

const PENDING_TOKENS: ReadonlySet<string> = new Set([
  "PENDING",
  "IN_PROGRESS",
  "QUEUED",
  "EXPECTED",
  "WAITING",
  "REQUESTED",
]);

const utf8 = new TextEncoder();

/** Normalizes a Git branch ref (`refs/heads/feat/x` -> `feat/x`). */
export function normalizeBranchRef(ref: string | null | undefined): string {
  const trimmed = (ref ?? "").trim();
  if (!trimmed) return "";
  return trimmed.startsWith("refs/heads/") ? trimmed.slice("refs/heads/".length) : trimmed;
}

/**
 * Finds the best tracked workbench run owning `branch`.
 * Prefers live/active runs over exited runs, breaking ties by recency (`updated_at`).
 */
export function findWorkbenchRunForBranch(
  branch: string,
  runs: readonly TaskRun[],
): TaskRun | null {
  const target = normalizeBranchRef(branch);
  if (!target) return null;

  const matches = runs.filter((run) => normalizeBranchRef(run.head_ref) === target);
  if (matches.length === 0) return null;

  const sorted = [...matches].sort((a, b) => {
    const aLive = ACTIVE_RUN_STATES.has(a.state) ? 1 : 0;
    const bLive = ACTIVE_RUN_STATES.has(b.state) ? 1 : 0;
    if (aLive !== bLive) return bLive - aLive;
    return (b.updated_at ?? 0) - (a.updated_at ?? 0);
  });
  return sorted[0] ?? null;
}

/**
 * Queries the workbench store for recent runs and returns the run owning
 * `branch`, or `null` when unavailable or no tracked run matches.
 */
export async function resolveWorkbenchRunForBranch(branch: string): Promise<TaskRun | null> {
  if (!normalizeBranchRef(branch)) return null;
  try {
    const runs = await listRecentTaskRuns(100);
    return findWorkbenchRunForBranch(branch, runs);
  } catch {
    return null;
  }
}

export type CheckTone = "failed" | "pending" | "passed" | "neutral";

/** Classifies a PR check entry or workflow job/step into a display tone. */
export function classifyCheckTone(
  status: string | undefined,
  conclusion: string | undefined,
  state?: string | undefined,
): CheckTone {
  const primary = (conclusion || state || status || "").trim().toUpperCase();
  if (!primary) return "neutral";
  if (FAILURE_TOKENS.has(primary)) return "failed";
  if (PENDING_TOKENS.has(primary)) return "pending";
  if (primary === "SUCCESS" || primary === "COMPLETED" || primary === "NEUTRAL" || primary === "SKIPPED") {
    return "passed";
  }
  return "neutral";
}

export function isCheckFailed(check: Pick<PullRequestCheckEntry, "status" | "conclusion" | "state">): boolean {
  return classifyCheckTone(check.status, check.conclusion, check.state) === "failed";
}

export function isJobFailed(job: Pick<WorkflowJobInfo, "status" | "conclusion">): boolean {
  return classifyCheckTone(job.status, job.conclusion) === "failed";
}

/** Formats elapsed duration between two ISO timestamps as e.g. `2s`, `1m 12s`. */
export function formatStepDuration(startedAt: string, completedAt: string): string {
  if (!startedAt || !completedAt) return "";
  const start = Date.parse(startedAt);
  const end = Date.parse(completedAt);
  if (!Number.isFinite(start) || !Number.isFinite(end) || end < start) return "";
  const totalSec = Math.max(0, Math.round((end - start) / 1000));
  if (totalSec < 60) return `${totalSec}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return secs > 0 ? `${mins}m ${secs}s` : `${mins}m`;
}

/** Returns 0-based indices into `lines` whose text contains `query` (case-insensitive). */
export function findMatchingLineIndices(lines: readonly CiLogLine[], query: string): number[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return [];
  const matches: number[] = [];
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].text.toLowerCase().includes(needle)) {
      matches.push(i);
    }
  }
  return matches;
}

/** Splits `text` into alternating plain and matched segments for `<mark>` highlighting. */
export function splitSearchSegments(
  text: string,
  query: string,
): Array<{ text: string; match: boolean }> {
  const needle = query.trim();
  if (!needle) return [{ text, match: false }];
  const lowerText = text.toLowerCase();
  const lowerNeedle = needle.toLowerCase();
  const parts: Array<{ text: string; match: boolean }> = [];
  let cursor = 0;
  while (cursor < text.length) {
    const idx = lowerText.indexOf(lowerNeedle, cursor);
    if (idx === -1) {
      parts.push({ text: text.slice(cursor), match: false });
      break;
    }
    if (idx > cursor) {
      parts.push({ text: text.slice(cursor, idx), match: false });
    }
    parts.push({ text: text.slice(idx, idx + needle.length), match: true });
    cursor = idx + needle.length;
  }
  return parts.length > 0 ? parts : [{ text, match: false }];
}

export interface CiDiagnosisPromptInput {
  workflowOrCheck: string;
  jobName?: string;
  stepName?: string;
  branch?: string;
  headSha?: string;
  url?: string;
  selectedLines: readonly CiLogLine[];
  note?: string;
  /** Maximum UTF-8 bytes allowed for the final prompt (defaults to AGENT_MESSAGE_MAX_BYTES). */
  maxBytes?: number;
}

export interface CiDiagnosisPromptResult {
  text: string;
  truncated: boolean;
  byteLength: number;
}

/** Truncates a UTF-8 string cleanly to at most `maxBytes` bytes without splitting code points. */
export function truncateUtf8ToBytes(value: string, maxBytes: number): string {
  if (maxBytes <= 0) return "";
  if (utf8.encode(value).length <= maxBytes) return value;
  let lo = 0;
  let hi = value.length;
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    if (utf8.encode(value.slice(0, mid)).length <= maxBytes) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  // Avoid leaving a dangling high surrogate at the cut boundary.
  let cut = lo;
  if (cut > 0) {
    const code = value.charCodeAt(cut - 1);
    if (code >= 0xd800 && code <= 0xdbff) {
      cut -= 1;
    }
  }
  return value.slice(0, cut);
}

/**
 * Sanitizes all untrusted CI log lines and metadata with `safeText` and bounds
 * the resulting prompt to `AGENT_MESSAGE_MAX_BYTES` (8 KiB) UTF-8 bytes.
 */
export function buildCiDiagnosisPrompt(input: CiDiagnosisPromptInput): CiDiagnosisPromptResult {
  const maxBytes = input.maxBytes ?? AGENT_MESSAGE_MAX_BYTES;
  const headerLines: string[] = [
    `CI failure diagnosis: ${safeText(input.workflowOrCheck || "CI check")}`,
  ];
  if (input.jobName) headerLines.push(`Job: ${safeText(input.jobName)}`);
  if (input.stepName) headerLines.push(`Step: ${safeText(input.stepName)}`);
  if (input.branch) headerLines.push(`Branch: ${safeText(input.branch)}`);
  if (input.headSha) headerLines.push(`Commit: ${safeText(input.headSha)}`);
  if (input.url) headerLines.push(`URL: ${safeText(input.url)}`);

  const note = (input.note ?? "").trim();
  const safeNote = note ? safeText(note) : "";
  const header = headerLines.join("\n");
  const noteBlock = safeNote ? `\n\nNote: ${safeNote}` : "";

  if (input.selectedLines.length === 0) {
    const base = `${header}${noteBlock}`;
    const bounded = truncateUtf8ToBytes(base, maxBytes);
    const byteLength = utf8.encode(bounded).length;
    return { text: bounded, truncated: bounded.length < base.length, byteLength };
  }

  const firstLine = input.selectedLines[0].line_number;
  const lastLine = input.selectedLines[input.selectedLines.length - 1].line_number;
  const rangeLabel = firstLine === lastLine ? `line ${firstLine}` : `lines ${firstLine}-${lastLine}`;
  const excerptIntro = `\n\nSelected CI log (${rangeLabel}):\n`;
  const truncMarker = "\n… [truncated to fit 8 KB agent message limit]";

  const fixedBase = `${header}${noteBlock}${excerptIntro}`;
  const fixedBytes = utf8.encode(fixedBase).length;
  if (fixedBytes >= maxBytes) {
    const bounded = truncateUtf8ToBytes(`${header}${noteBlock}`, maxBytes);
    return {
      text: bounded,
      truncated: true,
      byteLength: utf8.encode(bounded).length,
    };
  }

  const formattedLines = input.selectedLines.map(
    (line) => `${line.line_number}: ${safeText(line.text)}`,
  );
  const fullExcerpt = formattedLines.join("\n");
  const candidate = `${fixedBase}${fullExcerpt}`;
  const candidateBytes = utf8.encode(candidate).length;
  if (candidateBytes <= maxBytes) {
    return { text: candidate, truncated: false, byteLength: candidateBytes };
  }

  const markerBytes = utf8.encode(truncMarker).length;
  const budgetForExcerpt = Math.max(0, maxBytes - fixedBytes - markerBytes);
  const keptExcerpt = truncateUtf8ToBytes(fullExcerpt, budgetForExcerpt).trimEnd();
  const finalText = `${fixedBase}${keptExcerpt}${truncMarker}`;
  const boundedFinal = truncateUtf8ToBytes(finalText, maxBytes);
  return {
    text: boundedFinal,
    truncated: true,
    byteLength: utf8.encode(boundedFinal).length,
  };
}

/**
 * Builds an `AttentionSignal` for `SendToAgent.svelte` when the CI context has
 * a valid 40/64-char hex commit SHA. Returns `undefined` otherwise so
 * `SendToAgent` falls back cleanly to sending the composed excerpt + note.
 */
export function buildCiAttentionSignal(input: {
  runId?: number | null;
  workflow: string;
  conclusion: string;
  branch: string;
  url: string;
  headSha: string;
}): AttentionSignal | undefined {
  const sha = input.headSha.trim().toLowerCase();
  if (!/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(sha)) return undefined;
  const branch = normalizeBranchRef(input.branch);
  if (!branch) return undefined;
  const conclusion = (input.conclusion || "failure").trim().toLowerCase().replace(/[^a-z0-9_-]/g, "_") || "failure";
  const kind: AttentionSignal["kind"] =
    conclusion === "cancelled" || conclusion === "canceled"
      ? "ci_cancelled"
      : conclusion === "success"
        ? "ci_passed"
        : "ci_failed";
  const safeUrl = /^https:\/\/\S+$/u.test(input.url.trim()) ? input.url.trim() : null;
  return {
    source: "github",
    external_id: String(input.runId && input.runId > 0 ? input.runId : "pr-check"),
    kind,
    conclusion,
    workflow: input.workflow.trim() || "CI",
    branch,
    url: safeUrl,
    head_sha: sha,
  };
}
