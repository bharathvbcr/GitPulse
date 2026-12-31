// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A review of one pull request by Manvi. Off until the setting is turned on,
 * and confirmed every time: the backend scans what would be sent, refuses any
 * model but the confirmed one, and returns advice nobody has verified.
 */
import { invoke } from "../ipc/invoke";
import type { AiReviewSeverity } from "../diff/aiReview";
import { describeAiTarget, type AiReadiness } from "../stores/harnessStore";

export interface ManviReviewTarget {
  provider: string;
  model: string;
}

export interface ManviReviewFinding {
  severity: AiReviewSeverity;
  summary: string;
  note: string;
  quote: string;
  persona: string;
  /** A file the pull request changes, or "" when Manvi named none. */
  path: string;
  line: number | null;
  /** `line` counts lines of the file as it is at the commit shown here, and Manvi could confirm it there. */
  line_at_head: boolean;
}

export interface ManviReviewOmission {
  path: string;
  reason: string;
}

export interface ManviReview {
  number: number;
  head_oid: string;
  target: ManviReviewTarget;
  recommendation: string | null;
  /** Why there is no recommendation. */
  withheld: string | null;
  summary: string;
  findings: ManviReviewFinding[];
  files_reviewed: number;
  files_omitted: ManviReviewOmission[];
  spent_usd: number | null;
  warnings: string[];
}

/** The model a review would go to, or null while Manvi itself has none to offer. */
export function manviReviewTarget(readiness: AiReadiness): ManviReviewTarget | null {
  if (!readiness.ready || readiness.via !== "manvi" || !readiness.model) return null;
  return { provider: readiness.target === "cloud" ? "anthropic_api" : "loopback", model: readiness.model };
}

/** What the person is asked before every review. */
export function manviReviewQuestion(number: number, readiness: AiReadiness) {
  const cloud = readiness.target === "cloud";
  return {
    title: `Send pull request #${number} to Manvi?`,
    message: `Send pull request #${number} to ${describeAiTarget(readiness)}? ${
      cloud
        ? "Its changes, title and description go to the Claude API and use your credits. Waylode asks Manvi to stop at $0.50. The changes are checked for secrets first."
        : "It stays on this computer."
    }`,
    confirmLabel: "Send and review",
  };
}

/** Asks, then reviews. Answers null, with nothing sent, when the person says no. */
export async function requestManviReview(
  pull: { repoPath: string; number: number; headOid: string },
  readiness: AiReadiness,
  ask: (question: ReturnType<typeof manviReviewQuestion>) => Promise<boolean>,
): Promise<ManviReview | null> {
  const confirmed = manviReviewTarget(readiness);
  if (!confirmed || !(await ask(manviReviewQuestion(pull.number, readiness)))) return null;
  return invoke<ManviReview>("cmd_github_manvi_review", {
    repoPath: pull.repoPath,
    number: pull.number,
    headOid: pull.headOid,
    consent: true,
    confirmed,
  });
}

/** The line of the diff a finding can be followed to, or null when it names none. */
export function findingPlace(finding: ManviReviewFinding): { path: string; line: number } | null {
  if (!finding.path || finding.line === null || !finding.line_at_head) return null;
  return { path: finding.path, line: finding.line };
}

const RECOMMENDATIONS: Record<string, { label: string; tone: "ok" | "warn" | "danger" }> = {
  no_concerns_found: { label: "No concerns found", tone: "ok" },
  needs_review: { label: "Needs review", tone: "warn" },
  changes_required: { label: "Changes needed", tone: "danger" },
};

export function recommendationChip(recommendation: string | null): { label: string; tone: "ok" | "warn" | "danger" | "unknown" } {
  return (recommendation && RECOMMENDATIONS[recommendation]) || { label: "No recommendation", tone: "unknown" };
}

/** "Read 3 files. Manvi reports $0.12 spent." */
export function coverageNote(review: Pick<ManviReview, "files_reviewed" | "spent_usd">): string {
  const files = `Read ${review.files_reviewed} ${review.files_reviewed === 1 ? "file" : "files"}.`;
  return review.spent_usd === null
    ? `${files} Manvi did not say what it cost.`
    : `${files} Manvi reports $${review.spent_usd.toFixed(2)} spent.`;
}
