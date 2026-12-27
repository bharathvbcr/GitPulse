// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The AI review of what an ended agent run committed, and the per-repository
 * switch that starts one by itself. Advice only: the merge review
 * (`attemptReview.ts`) never reads it. The backend reads the commits, runs one
 * review at a time and keeps the answers in memory.
 */
import { invoke } from "../ipc/invoke";
import type { AiReview } from "../diff/aiReview";
import { describeAiTarget, type AiReadiness, type AiSelection } from "../stores/harnessStore";

export type AttemptAiReviewStatus = "queued" | "running" | "done" | "failed";

/** Where changes are sent, as it was confirmed when the switch was turned on. */
export interface AiReviewRoute {
  provider: string;
  model: string;
  destination: string;
}

export interface AttemptAiReview {
  run_id: string;
  /** `null` when no review of this run was started. */
  status: AttemptAiReviewStatus | null;
  base_oid: string;
  head_oid: string;
  review: AiReview | null;
  error: string | null;
  /** `null` while finished runs of this repository are not reviewed by themselves. */
  automatic: AiReviewRoute | null;
  automatic_error: string | null;
}

/** How often a queued or running review is asked about while its panel is open. */
export const AI_REVIEW_POLL_MS = 3_000;

export function readAttemptAiReview(runId: string): Promise<AttemptAiReview> {
  return invoke<AttemptAiReview>("cmd_attempt_ai_review", { runId });
}

/** `confirmedModel` is the cloud model the person agreed to; the backend refuses any other. */
export function startAttemptAiReview(
  runId: string,
  confirmedModel: string | null,
  preferred: AiSelection | null,
): Promise<AttemptAiReview> {
  return invoke<AttemptAiReview>("cmd_attempt_ai_review_start", {
    runId,
    confirmedModel,
    baseUrl: preferred?.base_url ?? null,
    model: preferred?.model ?? null,
  });
}

/** Whether to ask again soon: only while a review is on its way. */
export function isPending(view: Pick<AttemptAiReview, "status"> | null): boolean {
  return view?.status === "queued" || view?.status === "running";
}

/** The line under the switch: where changes go, and what stops them. */
export function automaticReviewNote(automatic: AiReviewRoute | null, readiness: AiReadiness): string {
  const target = automatic
    ? `${automatic.model} (${automatic.destination})`
    : readiness.ready
      ? describeAiTarget(readiness)
      : "the model chosen for AI features";
  const paid = automatic ? automatic.provider === "anthropic" : readiness.target === "cloud";
  const cost = paid
    ? " This uses paid credits. A reached daily spend cap stops it, but reviews are not counted toward that cap."
    : "";
  return `Off by default. When an agent run ends, its committed changes are sent to ${target}.${cost}`;
}

/** What the person is asked before finished runs are sent to a cloud model. */
export function automaticReviewQuestion(readiness: AiReadiness) {
  return {
    title: "Send finished runs to Claude?",
    message: `From now on, when an agent run in this repository ends, its committed changes are sent to ${describeAiTarget(readiness)} without asking again. It goes to the Claude API and uses your credits. Changes are checked for secrets first. If the model changes, nothing is sent until you turn this on again.`,
    confirmLabel: "Turn on",
  };
}

/**
 * Turns the switch on or off for the repository at `repoPath`. Answers false,
 * with nothing saved, when the person declines the cloud question.
 */
export async function setAutomaticAiReview(
  repoPath: string,
  enabled: boolean,
  readiness: AiReadiness,
  preferred: AiSelection | null,
  ask: (question: ReturnType<typeof automaticReviewQuestion>) => Promise<boolean>,
): Promise<boolean> {
  const cloud = enabled && readiness.target === "cloud";
  if (cloud && !(await ask(automaticReviewQuestion(readiness)))) return false;
  await invoke<void>("cmd_attempt_ai_review_settings_save", {
    repoPath,
    enabled,
    confirmedModel: cloud ? readiness.model : null,
    baseUrl: preferred?.base_url ?? null,
    model: preferred?.model ?? null,
  });
  return true;
}
