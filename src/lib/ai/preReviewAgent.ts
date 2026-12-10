/**
 * Multi-pass read-only pre-review agent client, state reducer, and
 * review-queue promotion helpers.
 */

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import {
  reviewCommentsStore,
  type ReviewComment,
} from "../diff/reviewComments";

export const PRE_REVIEW_EVENT = "pre-review-agent-event";

export type PreReviewSeverity = "critical" | "high" | "medium" | "low";
export type PreReviewConfidence = "verified" | "likely";
export type PreReviewStage =
  | "idle"
  | "partitioning"
  | "scanning"
  | "verifying"
  | "synthesizing"
  | "completed"
  | "cancelled"
  | "failed";

export interface PreReviewRequest {
  repoPath: string;
  diffText?: string | null;
  commitId?: string | null;
  baseOid?: string | null;
  headOid?: string | null;
  maxToolCalls?: number | null;
  maxTotalTokens?: number | null;
  timeoutSecs?: number | null;
}

export interface PreReviewStartResponse {
  runId: string;
}

export interface VerificationStepRecord {
  tool: string;
  summary: string;
  filePath?: string | null;
  lineRange?: string | null;
  snippet?: string | null;
}

export interface PreReviewFinding {
  id: string;
  filePath: string;
  startLine: number;
  endLine: number;
  severity: PreReviewSeverity;
  confidence: PreReviewConfidence;
  category: string;
  title: string;
  description: string;
  snippet: string;
  evidenceSummary: string;
  verificationTrace: VerificationStepRecord[];
}

export interface PreReviewReport {
  runId: string;
  findings: PreReviewFinding[];
  filesScanned: number;
  candidatesFound: number;
  falsePositivesFiltered: number;
  toolCallsUsed: number;
  promptTokens: number;
  completionTokens: number;
  elapsedMs: number;
  cancelled: boolean;
  warnings: string[];
}

export interface PreReviewProgressEvent {
  runId: string;
  stage: Exclude<PreReviewStage, "idle">;
  message: string;
  filesScanned: number;
  filesTotal: number;
  candidatesFound: number;
  candidatesVerified: number;
  toolCallsUsed: number;
  toolCallsLimit: number;
  promptTokens: number;
  completionTokens: number;
  elapsedMs: number;
  falsePositivesFiltered: number;
  finding?: PreReviewFinding | null;
  report?: PreReviewReport | null;
  error?: string | null;
}

export interface PreReviewState {
  runId: string | null;
  stage: PreReviewStage;
  running: boolean;
  cancelling: boolean;
  message: string;
  filesScanned: number;
  filesTotal: number;
  candidatesFound: number;
  candidatesVerified: number;
  toolCallsUsed: number;
  toolCallsLimit: number;
  promptTokens: number;
  completionTokens: number;
  elapsedMs: number;
  falsePositivesFiltered: number;
  findings: PreReviewFinding[];
  warnings: string[];
  error: string | null;
}

export function createInitialPreReviewState(): PreReviewState {
  return {
    runId: null,
    stage: "idle",
    running: false,
    cancelling: false,
    message: "",
    filesScanned: 0,
    filesTotal: 0,
    candidatesFound: 0,
    candidatesVerified: 0,
    toolCallsUsed: 0,
    toolCallsLimit: 16,
    promptTokens: 0,
    completionTokens: 0,
    elapsedMs: 0,
    falsePositivesFiltered: 0,
    findings: [],
    warnings: [],
    error: null,
  };
}

export function applyPreReviewEvent(
  state: PreReviewState,
  event: PreReviewProgressEvent,
): PreReviewState {
  if (state.runId && event.runId !== state.runId) {
    return state;
  }

  let nextFindings = state.findings;
  if (event.report) {
    nextFindings = event.report.findings;
  } else if (event.finding) {
    const incoming = event.finding;
    const exists = state.findings.some((f) => f.id === incoming.id);
    nextFindings = exists
      ? state.findings.map((f) => (f.id === incoming.id ? incoming : f))
      : [...state.findings, incoming];
  }

  const terminal =
    event.stage === "completed" ||
    event.stage === "cancelled" ||
    event.stage === "failed";

  const report = event.report;
  return {
    ...state,
    runId: event.runId,
    stage: event.stage,
    running: !terminal,
    cancelling: terminal ? false : state.cancelling,
    message: event.message,
    filesScanned: report ? report.filesScanned : event.filesScanned,
    filesTotal: event.filesTotal,
    candidatesFound: report ? report.candidatesFound : event.candidatesFound,
    candidatesVerified: report
      ? report.findings.length
      : event.candidatesVerified,
    toolCallsUsed: report ? report.toolCallsUsed : event.toolCallsUsed,
    toolCallsLimit: event.toolCallsLimit,
    promptTokens: report ? report.promptTokens : event.promptTokens,
    completionTokens: report ? report.completionTokens : event.completionTokens,
    elapsedMs: report ? report.elapsedMs : event.elapsedMs,
    falsePositivesFiltered: report
      ? report.falsePositivesFiltered
      : event.falsePositivesFiltered,
    findings: nextFindings,
    warnings: report ? report.warnings : state.warnings,
    error: event.error ?? (event.stage === "failed" ? event.message : null),
  };
}

export function filterPreReviewFindings(
  findings: readonly PreReviewFinding[],
  options: {
    severity?: PreReviewSeverity | "all";
    confidence?: PreReviewConfidence | "all";
    dismissedIds?: ReadonlySet<string>;
  } = {},
): PreReviewFinding[] {
  const { severity = "all", confidence = "all", dismissedIds } = options;
  return findings.filter((f) => {
    if (dismissedIds?.has(f.id)) return false;
    if (severity !== "all" && f.severity !== severity) return false;
    if (confidence !== "all" && f.confidence !== confidence) return false;
    return true;
  });
}

export async function startPreReviewAgent(
  request: PreReviewRequest,
  options: { baseUrl?: string | null; model?: string | null } = {},
): Promise<PreReviewStartResponse> {
  return invoke<PreReviewStartResponse>("cmd_pre_review_agent_start", {
    request,
    baseUrl: options.baseUrl ?? null,
    model: options.model ?? null,
  });
}

export async function cancelPreReviewAgent(runId: string): Promise<boolean> {
  return invoke<boolean>("cmd_pre_review_agent_cancel", { runId });
}

export async function listenPreReviewEvents(
  handler: (event: PreReviewProgressEvent) => void,
): Promise<UnlistenFn> {
  return listen<PreReviewProgressEvent>(PRE_REVIEW_EVENT, (ev) => {
    if (ev.payload) handler(ev.payload);
  });
}

/**
 * Promotes a verified pre-review finding into `reviewCommentsStore` so it can
 * be reviewed alongside manual comments and dispatched to a terminal agent or Mavi.
 */
export function promoteFindingToReviewComment(
  scopeKey: string,
  finding: PreReviewFinding,
): ReviewComment | null {
  const severityTag = finding.severity.toUpperCase();
  const confidenceTag = finding.confidence === "verified" ? "Verified" : "Likely";
  const noteParts = [
    `[${severityTag} · ${confidenceTag}] ${finding.title}`,
    finding.description,
  ];
  if (finding.evidenceSummary.trim()) {
    noteParts.push(`Evidence: ${finding.evidenceSummary.trim()}`);
  }
  return reviewCommentsStore.add({
    scopeKey,
    filePath: finding.filePath,
    startLine: finding.startLine,
    endLine: finding.endLine,
    side: "new",
    snippet: finding.snippet,
    note: noteParts.join("\n"),
  });
}

export function formatElapsedSeconds(elapsedMs: number): string {
  if (elapsedMs < 1000) return `${elapsedMs}ms`;
  return `${(elapsedMs / 1000).toFixed(1)}s`;
}

export function formatTokenCount(promptTokens: number, completionTokens: number): string {
  const total = promptTokens + completionTokens;
  if (total <= 0) return "0 tok";
  if (total >= 1000) return `${(total / 1000).toFixed(1)}k tok`;
  return `${total} tok`;
}
