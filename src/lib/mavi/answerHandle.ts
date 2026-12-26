// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a card says when the host gave its request no number. The host refuses
 * an answer without one.
 */
export const UNANSWERABLE =
  "Waylode has no record of this request, so it can't be answered here. If the agent is waiting for it, stop the turn.";

/**
 * Names one permission request to `maviClient.answer`: the agent's request id
 * and the host's number for it. An agent may use an id again, so an answer
 * names the request its card showed.
 */
export function answerHandle(approval: { requestId: string; ask?: number }): string {
  return approval.ask === undefined ? approval.requestId : `${approval.ask}\u0000${approval.requestId}`;
}

/** The parts of an [`answerHandle`], as `cmd_mavi_answer` takes them. */
export function readAnswerHandle(handle: string): { requestId: string; ask?: number } {
  const split = handle.indexOf("\u0000");
  const ask = split > 0 ? Number(handle.slice(0, split)) : Number.NaN;
  return Number.isSafeInteger(ask) ? { requestId: handle.slice(split + 1), ask } : { requestId: handle };
}
