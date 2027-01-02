// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A review of one pull request or local branch range by Manvi. Off until the
 * setting is turned on, and confirmed every time: the backend scans what would
 * be sent, refuses any model but the confirmed one, and returns advice nobody
 * has independently verified.
 */
import { invoke } from "../ipc/invoke";
import { SEVERITY_LABELS, type AiReviewSeverity } from "../diff/aiReview";
import { describeAiTarget, type AiReadiness } from "../stores/harnessStore";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import { frameUntrusted, outsideLine, utf8Length } from "./untrustedText";

export interface ManviReviewTarget {
  provider: string;
  model: string;
}

export interface ManviReviewFinding {
  id: string;
  severity: AiReviewSeverity;
  summary: string;
  note: string;
  quote: string;
  persona: string;
  confidence: string;
  /** A file the pull request changes, or "" when Manvi named none. */
  path: string;
  line: number | null;
  /** `line` counts lines of the file as it is at the commit shown here, and Manvi could confirm it there. */
  line_at_head: boolean;
}

export interface ManviReviewComment {
  path: string;
  line: number;
  side: string;
  severity: AiReviewSeverity;
  persona: string;
  quote: string;
  category: string;
  confidence: string;
  body: string;
  source: string;
}

export interface ManviReviewDegradation {
  code: string;
  reviewer_id: string;
  detail: string;
}

export interface ManviReviewAttestation {
  status: string;
  key_id: string;
  detail: string;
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
  comments: ManviReviewComment[];
  unanchored_findings: string[];
  redaction: string | null;
  degraded: ManviReviewDegradation[];
  attestation: ManviReviewAttestation;
  files_reviewed: number;
  files_omitted: ManviReviewOmission[];
  spent_usd: number | null;
  warnings: string[];
}

export type ManviChipTone = "ok" | "accent" | "warn" | "danger" | "neutral" | "unknown";

/** The model a review would go to, or null while Manvi itself has none to offer. */
export function manviReviewTarget(readiness: AiReadiness): ManviReviewTarget | null {
  if (!readiness.ready || readiness.via !== "manvi" || !readiness.model) return null;
  return { provider: readiness.target === "cloud" ? "anthropic_api" : "loopback", model: readiness.model };
}

/** What the person is asked before every pull request review. */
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

/** What the person is asked before every pre-open branch review. */
export function manviBranchReviewQuestion(baseRef: string, headRef: string, readiness: AiReadiness) {
  const cloud = readiness.target === "cloud";
  const range = `${baseRef}..${headRef}`;
  return {
    title: `Send ${range} to Manvi before opening?`,
    message: `Send local changes in ${range} to ${describeAiTarget(readiness)}? ${
      cloud
        ? "Its changes, draft title and description go to the Claude API and use your credits. Waylode asks Manvi to stop at $0.50. The changes are checked for secrets first."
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

/** Asks, then reviews a local `base..head` branch range before opening a pull request. */
export async function requestManviBranchReview(
  branch: { repoPath: string; baseRef: string; headRef: string; title: string; body: string },
  readiness: AiReadiness,
  ask: (question: ReturnType<typeof manviBranchReviewQuestion>) => Promise<boolean>,
): Promise<ManviReview | null> {
  const confirmed = manviReviewTarget(readiness);
  if (!confirmed || !(await ask(manviBranchReviewQuestion(branch.baseRef, branch.headRef, readiness)))) return null;
  return invoke<ManviReview>("cmd_github_manvi_review_branch", {
    repoPath: branch.repoPath,
    baseRef: branch.baseRef,
    headRef: branch.headRef,
    title: branch.title,
    body: branch.body,
    consent: true,
    confirmed,
  });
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

/** Formats a finding's confidence string as "Confidence: High" or "" when absent. */
export function confidenceLabel(confidence: string): string {
  const clean = confidence.trim().toLowerCase();
  if (!clean) return "";
  return `Confidence: ${clean[0].toUpperCase()}${clean.slice(1)}`;
}

/** Trust banner descriptor for the review's attestation status. None says "verified": Waylode has no key of its own to check the signature with. */
export function attestationBanner(
  attestation: ManviReviewAttestation | null | undefined,
): { label: string; tone: ManviChipTone; detail: string } {
  const status = attestation?.status ?? "missing";
  const detail = attestation?.detail ?? "";
  switch (status) {
    case "ephemeral":
      return { label: "Attestation: ephemeral key", tone: "warn", detail };
    case "unverified":
      return { label: "Attestation unverified", tone: "warn", detail };
    case "invalid":
      return { label: "Attestation invalid", tone: "danger", detail };
    default:
      return { label: "Attestation missing", tone: "warn", detail };
  }
}

/** Trust banner descriptor for the review's egress redaction mode. */
export function redactionBanner(
  redaction: string | null | undefined,
  provider: string,
): { label: string; tone: ManviChipTone; detail: string } {
  if (redaction === "dcredact") {
    return {
      label: "Redaction: dcredact",
      tone: "neutral",
      detail: "Outbound prompts were scrubbed with DevCouncil's dcredact scanner.",
    };
  }
  if (redaction === "builtin") {
    return {
      label: "Redaction: builtin (fallback)",
      tone: "warn",
      detail: "Outbound prompts used fallback pattern redaction, which recognises fewer secret types than dcredact.",
    };
  }
  if (provider === "loopback") {
    return {
      label: "Redaction: local model",
      tone: "neutral",
      detail: "Review ran on a local loopback model; nothing left this computer.",
    };
  }
  return {
    label: "Redaction: missing",
    tone: "danger",
    detail: "Manvi did not report an egress redaction mode for this cloud review.",
  };
}

/** Trust banner descriptor for one degraded review condition. */
export function degradedBanner(entry: ManviReviewDegradation): { label: string; tone: "warn"; detail: string } {
  const humanCode = entry.code.replaceAll("_", " ");
  const prefix = entry.reviewer_id ? `${humanCode} (${entry.reviewer_id})` : humanCode;
  return {
    label: `Degraded: ${prefix}`,
    tone: "warn",
    detail: entry.detail,
  };
}

/** Formats a Manvi finding as plain text for staging a GitHub review draft comment. */
export function formatManviReviewComment(finding: ManviReviewFinding): string {
  const tags = [SEVERITY_LABELS[finding.severity]];
  if (finding.persona) tags.push(finding.persona);
  const conf = confidenceLabel(finding.confidence);
  if (conf) tags.push(conf);
  const lines = [`[${tags.join(" · ")}] ${finding.summary}`];
  if (finding.note) lines.push("", finding.note);
  if (finding.quote) lines.push("", `> ${finding.quote.replaceAll("\n", "\n> ")}`);
  return lines.join("\n");
}

/** Builds a framed agent handoff message for a single Manvi finding. */
export function manviFindingAgentMessage(
  pr: { number?: number; title: string; headRef: string; headOid: string },
  finding: ManviReviewFinding,
): string {
  const place = finding.path
    ? `${finding.path}${finding.line === null ? "" : `:${finding.line}`}`
    : "this change";
  const subject = pr.number ? `pull request #${pr.number}` : "this branch";
  const header = [
    `Inspect and address this Manvi review finding on ${subject} at ${outsideLine(place, 300)}.`,
    ...(pr.title ? [`Pull request: ${outsideLine(pr.title, 300)}`] : []),
    `Branch: ${outsideLine(pr.headRef, 255) || "unknown"} at ${outsideLine(pr.headOid, 40) || "unknown"}`,
  ].join("\n");
  const body = formatManviReviewComment(finding);
  const framed = frameUntrusted(body, AGENT_MESSAGE_MAX_BYTES - utf8Length(header) - 2, "start");
  return framed ? `${header}\n\n${framed}` : "";
}
