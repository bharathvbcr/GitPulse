// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A failed check, or a pull request's open review threads, as one message a
 * person can hand to an agent: what it is about, then what GitHub returned
 * inside the untrusted frame. The message is typed or drafted, never sent.
 */
import { composeMaviThread } from "../mavi/navigate";
import { sendUntrustedToAgentFromPage } from "../terminal/sendFromPage";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import { checkFailureText, checkName, openReviewThreads, reviewThreadText } from "./failureText";
import type { CheckRunLogsReport, PullRequestCheckRun, PullRequestReviewThread } from "./types";
import { frameUntrusted, outsideLine, utf8Length } from "./untrustedText";

function message(header: readonly string[], text: string, keep: "start" | "end"): string {
  const head = header.join("\n");
  const framed = frameUntrusted(text, AGENT_MESSAGE_MAX_BYTES - utf8Length(head) - 2, keep);
  return framed ? `${head}\n\n${framed}` : "";
}

export interface FailedCheckContext {
  check: Pick<PullRequestCheckRun, "name" | "workflow_name">;
  logs: Pick<CheckRunLogsReport, "failed_steps" | "log_tail"> | null | undefined;
  pr?: { number: number; title: string };
  branch: string;
  headOid: string;
}

/** Empty when GitHub returned nothing to hand over. */
export function failedCheckMessage(context: FailedCheckContext): string {
  const { pr } = context;
  return message(
    [
      `Find out why the check ${checkName(context.check)} fails${pr ? ` on pull request #${pr.number}` : ""} and fix it.`,
      ...(pr ? [`Pull request: ${outsideLine(pr.title, 300)}`] : []),
      `Branch: ${outsideLine(context.branch, 255) || "unknown"} at ${outsideLine(context.headOid, 40) || "unknown"}`,
    ],
    checkFailureText(context.logs),
    "end",
  );
}

/** Empty when no thread is open. */
export function reviewThreadsMessage(
  pr: { number: number; title: string; headRef: string; headOid: string },
  threads: readonly PullRequestReviewThread[],
  truncated: boolean,
): string {
  const open = openReviewThreads(threads);
  return message(
    [
      `Look at the ${open.length} open review ${open.length === 1 ? "thread" : "threads"} on pull request #${pr.number} and address them.`,
      `Pull request: ${outsideLine(pr.title, 300)}`,
      `Branch: ${outsideLine(pr.headRef, 255)} at ${outsideLine(pr.headOid, 40)}`,
      ...(truncated ? ["GitHub has more review threads than are listed here."] : []),
    ],
    open.map((thread, index) => reviewThreadText(thread, index + 1)).join("\n\n"),
    "start",
  );
}

export type AgentTarget = "terminal" | "mavi";

/** Puts `text` in an agent's input line or a Mavi draft; true once it is there. A refusal has been reported. */
export async function handToAgent(text: string, target: AgentTarget, checkout: string): Promise<boolean> {
  if (!text) return false;
  if (target === "terminal") return sendUntrustedToAgentFromPage(text, checkout);
  composeMaviThread(text);
  return true;
}
