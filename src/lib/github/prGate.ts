import type { PrGateSummary, PullRequestDetail } from "./types";

export const DEVCOUNCIL_ACTION_DOCS_URL =
  "https://github.com/bharathvbcr/DevCouncil/blob/main/action.yml";

export type PrGateTone = "success" | "failure" | "pending" | "error" | "not_configured";

export type PrGateChipTone = "ok" | "danger" | "warn" | "neutral";

export interface PrGateViewModel {
  tone: PrGateTone;
  chipTone: PrGateChipTone;
  label: string;
  description: string;
  linkUrl: string | null;
  linkLabel: string;
  summary: PrGateSummary | null;
}

function safeExternalUrl(url: string | null | undefined): string | null {
  const trimmed = (url ?? "").trim();
  if (trimmed.startsWith("https://") || trimmed.startsWith("http://")) {
    return trimmed;
  }
  return null;
}

/**
 * Resolves the read-only DevCouncil PR Gate view model from a `PullRequestDetail`.
 *
 * Never infers a passing gate when `pr_gate_check` is null/absent or has an
 * unrecognized state.
 */
export function resolvePrGateView(detail: PullRequestDetail | null | undefined): PrGateViewModel {
  const check = detail?.pr_gate_check ?? null;
  const summary = detail?.pr_gate_summary ?? null;

  if (!check) {
    return {
      tone: "not_configured",
      chipTone: "neutral",
      label: "Not configured on GitHub",
      description: "No devcouncil/pr-gate check found on this pull request.",
      linkUrl: DEVCOUNCIL_ACTION_DOCS_URL,
      linkLabel: "Setup guide",
      summary,
    };
  }

  const normalized = (check.state || "").trim().toLowerCase();
  const checkUrl = safeExternalUrl(check.target_url) ?? safeExternalUrl(summary?.comment_url);

  switch (normalized) {
    case "success":
      return {
        tone: "success",
        chipTone: "ok",
        label: "Passed",
        description: check.description || "DevCouncil PR Gate passed on GitHub.",
        linkUrl: checkUrl,
        linkLabel: "View check",
        summary,
      };
    case "failure":
      return {
        tone: "failure",
        chipTone: "danger",
        label: "Failed",
        description: check.description || "DevCouncil PR Gate reported blocking findings.",
        linkUrl: checkUrl,
        linkLabel: "View check",
        summary,
      };
    case "pending":
      return {
        tone: "pending",
        chipTone: "warn",
        label: "Pending",
        description: check.description || "DevCouncil PR Gate is still running on GitHub.",
        linkUrl: checkUrl,
        linkLabel: "View check",
        summary,
      };
    case "error":
    default:
      return {
        tone: "error",
        chipTone: "danger",
        label: "Error",
        description: check.description || "DevCouncil PR Gate reported an error or degraded run.",
        linkUrl: checkUrl,
        linkLabel: "View check",
        summary,
      };
  }
}
