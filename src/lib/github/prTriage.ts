/**
 * Unified pull request triage queue helpers.
 *
 * Merges failing CI checks from `statusCheckRollup`, unresolved GitHub review
 * threads, and local `reviewCommentsStore` drafts into a single prioritized
 * blocker list and formats selected blockers into a control-char-safe prompt
 * bounded to `AGENT_MESSAGE_MAX_BYTES`.
 */

import type { ReviewComment } from "../diff/reviewComments";
import { safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import type { PullRequestCheck, PullRequestReviewThread } from "./types";

export type TriageBlockerKind = "ci_check" | "review_thread" | "local_draft";

export interface PrTriageBlocker {
  readonly id: string;
  readonly kind: TriageBlockerKind;
  readonly title: string;
  readonly summary: string;
  readonly filePath?: string;
  readonly line?: number;
  readonly author?: string;
  readonly url?: string;
  readonly threadId?: string;
  readonly localCommentId?: string;
  readonly outdated?: boolean;
  readonly snippet?: string;
}

const FAILING_STATES = new Set([
  "FAILURE",
  "ERROR",
  "TIMED_OUT",
  "ACTION_REQUIRED",
  "STARTUP_FAILURE",
  "CANCELLED",
  "STALE",
]);

/** Returns true when a statusCheckRollup entry represents a failing check. */
export function isFailingPrCheck(check: PullRequestCheck): boolean {
  const verdict = (check.conclusion || check.state || check.status || "").toUpperCase();
  return FAILING_STATES.has(verdict);
}

/**
 * Builds a prioritized merge-blocker list for one pull request:
 * 1. Failing CI checks
 * 2. Unresolved GitHub review threads
 * 3. Local review draft comments
 */
export function buildPrTriageQueue(input: {
  checks: readonly PullRequestCheck[];
  threads: readonly PullRequestReviewThread[];
  localComments: readonly ReviewComment[];
}): PrTriageBlocker[] {
  const blockers: PrTriageBlocker[] = [];

  for (let i = 0; i < input.checks.length; i += 1) {
    const check = input.checks[i];
    if (!isFailingPrCheck(check)) continue;
    const verdict = (check.conclusion || check.state || check.status || "failure").toLowerCase();
    const prefix = check.workflow_name ? `${check.workflow_name} / ` : "";
    blockers.push({
      id: `ci:${i}:${check.name}`,
      kind: "ci_check",
      title: `${prefix}${check.name}`,
      summary: `Check ended with ${verdict}.`,
      url: check.details_url || undefined,
    });
  }

  for (const thread of input.threads) {
    if (thread.is_resolved) continue;
    const first = thread.comments[0];
    const latest = thread.comments[thread.comments.length - 1];
    const line = thread.line ?? thread.original_line ?? undefined;
    const location = line ? `${thread.path}:${line}` : thread.path;
    const body = (latest?.body || first?.body || "").trim();
    blockers.push({
      id: `thread:${thread.id}`,
      kind: "review_thread",
      title: location || "Review thread",
      summary: body || "Unresolved review comment",
      filePath: thread.path || undefined,
      line,
      author: latest?.author || first?.author || undefined,
      url: latest?.url || first?.url || undefined,
      threadId: thread.id,
      outdated: thread.is_outdated,
    });
  }

  for (const draft of input.localComments) {
    const range = draft.endLine > draft.startLine ? `${draft.startLine}-${draft.endLine}` : `${draft.startLine}`;
    blockers.push({
      id: `draft:${draft.id}`,
      kind: "local_draft",
      title: `${draft.filePath}:${range}`,
      summary: draft.note,
      filePath: draft.filePath,
      line: draft.startLine,
      localCommentId: draft.id,
      snippet: draft.snippet || undefined,
    });
  }

  return blockers;
}

/**
 * Formats selected PR triage blockers into a sanitized, deterministic agent
 * prompt strictly bounded to `AGENT_MESSAGE_MAX_BYTES`.
 */
export function formatTriageBlockersForAgent(
  blockers: readonly PrTriageBlocker[],
  options: { prNumber: number; title?: string; headRef?: string } = { prNumber: 0 },
): string {
  if (blockers.length === 0) return "";
  const count = blockers.length;
  const headerLines = [
    options.prNumber > 0
      ? `Address these ${count} merge blocker${count === 1 ? "" : "s"} on PR #${options.prNumber}${options.title ? ` (${safeText(options.title)})` : ""}:`
      : `Address these ${count} merge blocker${count === 1 ? "" : "s"}:`,
  ];
  if (options.headRef) {
    headerLines.push(`Branch: ${safeText(options.headRef)}`);
  }
  const header = headerLines.join("\n");

  const blocks = blockers.map((item, idx) => {
    const kindLabel =
      item.kind === "ci_check"
        ? "Failing CI check"
        : item.kind === "review_thread"
          ? "GitHub review thread"
          : "Local draft note";
    const lines = [`${idx + 1}. [${kindLabel}] ${safeText(item.title)}`];
    if (item.author) {
      lines.push(`Author: @${safeText(item.author)}`);
    }
    if (item.url) {
      lines.push(`Link: ${safeText(item.url)}`);
    }
    if (item.snippet) {
      const snippetLines = item.snippet.split(/\r?\n/).slice(0, 10).map((line) => safeText(line));
      lines.push("```diff", ...snippetLines, "```");
    }
    lines.push(`Detail: ${safeText(item.summary)}`);
    return lines.join("\n");
  });

  const encoder = new TextEncoder();
  const parts: string[] = [header];
  for (const block of blocks) {
    const candidate = `${parts.join("\n\n")}\n\n${block}`;
    if (encoder.encode(candidate).length <= AGENT_MESSAGE_MAX_BYTES) {
      parts.push(block);
    } else {
      break;
    }
  }
  return parts.join("\n\n");
}
