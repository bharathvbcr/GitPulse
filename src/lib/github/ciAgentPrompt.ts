/**
 * Shared CI failure helpers and agent prompt formatting for PullRequestDetail
 * Checks tab and GitHubPanel Actions run rows.
 *
 * Modeled on `formatReviewCommentsForAgent` (`src/lib/diff/reviewComments.ts`):
 * strips ANSI escape sequences and unsafe control/bidi characters, bounds the
 * output strictly to `AGENT_MESSAGE_MAX_BYTES`, and dispatches through either
 * `sendToAgentFromPage` (terminal) or `composeMaviThread` (Mavi).
 */

import { safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import type { PullRequestCheck, WorkflowJobInfo, WorkflowJobStep } from "./types";

/** 64 KiB cap mirrored with `FAILED_LOG_MAX_BYTES` in `src-tauri/src/github/actions.rs`. */
export const FAILED_LOG_DISPLAY_MAX_BYTES = 64 * 1024;

const ANSI_ESCAPE_RE =
  // eslint-disable-next-line no-control-regex
  /\u001b(?:\[[0-?]*[ -/]*[@-~]|\][^\u0007\u001b]*(?:\u0007|\u001b\\)|[ -~])/g;

const BIDI_AND_UNSAFE_CONTROL_RE =
  // eslint-disable-next-line no-control-regex
  /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/g;

/**
 * Strips ANSI escape sequences, bidirectional overrides, and unsafe control
 * characters while preserving `\n` and `\t` (normalizing `\r\n` -> `\n`).
 */
export function stripAnsiAndControls(value: string): string {
  if (!value) return "";
  return value
    .replace(ANSI_ESCAPE_RE, "")
    .replace(/\r\n/g, "\n")
    .replace(/\r/g, "")
    .replace(BIDI_AND_UNSAFE_CONTROL_RE, "");
}

const FAILURE_STATES = new Set([
  "FAILURE",
  "ERROR",
  "TIMED_OUT",
  "CANCELLED",
  "ACTION_REQUIRED",
  "STARTUP_FAILURE",
  "STALE",
]);

const PENDING_STATES = new Set([
  "PENDING",
  "IN_PROGRESS",
  "QUEUED",
  "EXPECTED",
  "WAITING",
  "REQUESTED",
]);

const PASSING_STATES = new Set(["SUCCESS", "NEUTRAL", "SKIPPED"]);

function normalizedCheckState(check: Pick<PullRequestCheck, "status" | "conclusion">): string {
  return (check.conclusion || check.status || "").trim().toUpperCase();
}

export function isCheckFailed(check: Pick<PullRequestCheck, "status" | "conclusion">): boolean {
  return FAILURE_STATES.has(normalizedCheckState(check));
}

export function isCheckPending(check: Pick<PullRequestCheck, "status" | "conclusion">): boolean {
  const conclusion = check.conclusion.trim().toUpperCase();
  if (conclusion) return false;
  return PENDING_STATES.has(check.status.trim().toUpperCase());
}

export function isCheckPassed(check: Pick<PullRequestCheck, "status" | "conclusion">): boolean {
  return PASSING_STATES.has(normalizedCheckState(check));
}

export function checkStatusLabel(check: Pick<PullRequestCheck, "status" | "conclusion">): string {
  const state = normalizedCheckState(check);
  switch (state) {
    case "SUCCESS":
      return "Passed";
    case "FAILURE":
      return "Failed";
    case "ERROR":
      return "Error";
    case "TIMED_OUT":
      return "Timed out";
    case "CANCELLED":
      return "Cancelled";
    case "ACTION_REQUIRED":
      return "Action required";
    case "STARTUP_FAILURE":
      return "Startup failure";
    case "STALE":
      return "Stale";
    case "SKIPPED":
      return "Skipped";
    case "NEUTRAL":
      return "Neutral";
    case "IN_PROGRESS":
      return "In progress";
    case "QUEUED":
      return "Queued";
    case "PENDING":
    case "WAITING":
    case "EXPECTED":
    case "REQUESTED":
      return "Pending";
    default:
      return state ? state.toLowerCase().replaceAll("_", " ") : "Unknown";
  }
}

export function isJobFailed(job: Pick<WorkflowJobInfo, "status" | "conclusion">): boolean {
  return FAILURE_STATES.has((job.conclusion || job.status || "").trim().toUpperCase());
}

export function failedStepsOfJob(job: Pick<WorkflowJobInfo, "steps">): WorkflowJobStep[] {
  return job.steps.filter((step) =>
    FAILURE_STATES.has((step.conclusion || step.status || "").trim().toUpperCase()),
  );
}

/**
 * Keeps the UTF-8 tail of `value` within `maxBytes`, preferring to start on a
 * newline boundary so the first line of a clipped log is readable.
 */
function utf8Tail(value: string, maxBytes: number): { text: string; clipped: boolean } {
  const encoder = new TextEncoder();
  if (encoder.encode(value).byteLength <= maxBytes) {
    return { text: value, clipped: false };
  }
  if (maxBytes <= 0) return { text: "", clipped: true };

  // Walk backwards by code point until we fill maxBytes.
  const chars = Array.from(value);
  let bytes = 0;
  let startIdx = chars.length;
  for (let i = chars.length - 1; i >= 0; i--) {
    const w = encoder.encode(chars[i]).byteLength;
    if (bytes + w > maxBytes) break;
    bytes += w;
    startIdx = i;
  }
  let tail = chars.slice(startIdx).join("");
  const firstNl = tail.indexOf("\n");
  if (firstNl >= 0 && firstNl < 200 && firstNl + 1 < tail.length) {
    tail = tail.slice(firstNl + 1);
  }
  return { text: tail, clipped: true };
}

export interface CiFailurePromptInput {
  prNumber?: number;
  prTitle?: string;
  workflowName?: string;
  checkName?: string;
  jobName?: string;
  branch?: string;
  headSha?: string;
  failedSteps?: readonly string[];
  url?: string;
  logTail?: string;
}

/**
 * Formats a CI failure diagnosis into a deterministic, control-char-safe agent
 * prompt capped to `AGENT_MESSAGE_MAX_BYTES`. Metadata is preserved first; the
 * remaining byte budget keeps the tail of the sanitized log output.
 */
export function formatCiFailureForAgent(input: CiFailurePromptInput): string {
  const headerLines: string[] = [];
  if (input.prNumber) {
    const titleSuffix = input.prTitle ? ` (${safeText(input.prTitle)})` : "";
    headerLines.push(`Please diagnose and fix the failing CI check on PR #${input.prNumber}${titleSuffix}:`);
  } else {
    headerLines.push("Please diagnose and fix this failing GitHub Actions workflow run:");
  }

  const workflow = safeText(input.workflowName ?? "").trim();
  const check = safeText(input.checkName ?? "").trim();
  const job = safeText(input.jobName ?? "").trim();
  const branch = safeText(input.branch ?? "").trim();
  const headSha = safeText(input.headSha ?? "").trim();
  const url = safeText(input.url ?? "").trim();

  if (workflow) headerLines.push(`Workflow: ${workflow}`);
  if (check && check !== workflow) headerLines.push(`Check: ${check}`);
  if (job && job !== check) headerLines.push(`Job: ${job}`);
  if (branch) headerLines.push(`Branch: ${branch}`);
  if (headSha) headerLines.push(`Commit: ${headSha}`);

  const steps = (input.failedSteps ?? [])
    .map((s) => safeText(s).trim())
    .filter((s) => s.length > 0);
  if (steps.length > 0) {
    headerLines.push(`Failed step${steps.length === 1 ? "" : "s"}: ${steps.join(", ")}`);
  }
  if (url) headerLines.push(`Run URL: ${url}`);

  const encoder = new TextEncoder();
  let header = headerLines.join("\n");
  if (encoder.encode(header).byteLength > AGENT_MESSAGE_MAX_BYTES) {
    // Hard safety cap if metadata alone is huge.
    const { text } = utf8Tail(header, AGENT_MESSAGE_MAX_BYTES);
    return text;
  }

  const cleanLog = stripAnsiAndControls(input.logTail ?? "").trim();
  if (!cleanLog) {
    return header;
  }

  const prefix = `${header}\n\nFailed log tail:\n\`\`\`\n`;
  const suffix = "\n```";
  const clipBanner = "[...earlier log lines omitted...]\n";
  const overhead = encoder.encode(prefix + suffix).byteLength;
  const budget = AGENT_MESSAGE_MAX_BYTES - overhead;
  if (budget <= 0) {
    return header;
  }

  if (encoder.encode(cleanLog).byteLength <= budget) {
    return `${prefix}${cleanLog}${suffix}`;
  }

  const bannerBytes = encoder.encode(clipBanner).byteLength;
  const tailBudget = Math.max(0, budget - bannerBytes);
  if (tailBudget === 0) {
    return header;
  }
  const { text: tail } = utf8Tail(cleanLog, tailBudget);
  return `${prefix}${clipBanner}${tail}${suffix}`;
}

export interface CiFailureDispatchDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  sendToMavi: (text: string) => void;
}

export async function dispatchCiFailureToAgent(
  input: CiFailurePromptInput,
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
  },
  deps: CiFailureDispatchDeps,
): Promise<{ sent: boolean; prompt: string }> {
  const prompt = formatCiFailureForAgent(input);
  if (!prompt) return { sent: false, prompt: "" };
  if (options.target === "mavi") {
    deps.sendToMavi(prompt);
    return { sent: true, prompt };
  }
  const sent = await deps.sendToTerminal(prompt, options.checkout);
  return { sent, prompt };
}
