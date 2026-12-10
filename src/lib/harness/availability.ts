import type { GovernanceSummary, HarnessStatus } from "../stores/harnessStore";

export type HarnessPermissionMode =
  | "not-probed"
  | "connected"
  | "unguarded"
  | "blocked";

/**
 * Mirrors the native gate's permission boundary. A deliberately absent MANVI
 * installation is the sole condition that may proceed unchecked; a sidecar
 * that exists but is busy, wedged, timed out, or incompatible fails closed.
 */
export function harnessPermissionMode(
  status: HarnessStatus | null,
): HarnessPermissionMode {
  if (!status) return "not-probed";
  if (status.available) return "connected";
  return status.error_code === "not_installed" ? "unguarded" : "blocked";
}

/** User-facing permission truth shared by every MANVI status surface. */
export function harnessPermissionSummary(status: HarnessStatus | null): string {
  switch (harnessPermissionMode(status)) {
    case "connected":
      return `Manvi policy checks are connected${status?.protocol ? ` (protocol ${status.protocol})` : ""}.`;
    case "unguarded":
      return "Manvi is not installed. Git actions can proceed without a policy check and are reported as not checked.";
    case "blocked":
      return `Manvi policy checks are failing. Guarded mutations are blocked until the gate recovers.${status?.error ? ` ${status.error}` : ""}`;
    default:
      return "Manvi policy status has not been checked yet.";
  }
}

/**
 * Maps canonical posture tiers (`strict`, `dev`, `yolo`) and `manvi serve`
 * postures (`devcouncil`, `host`) explicitly onto the documented enforcement
 * matrix in `docs/04-visual-architecture-guide.html`.
 */
export function harnessPostureLabel(posture: string | null | undefined): string | null {
  const value = (posture ?? "").trim();
  if (!value) return null;
  switch (value.toLowerCase()) {
    case "strict":
      return "strict (all rules enforced)";
    case "dev":
      return "dev (scope rules demoted, hard rules enforced)";
    case "yolo":
      return "yolo (all gates off, nothing contained)";
    case "host":
      return "dev (host: taskless scope rules demoted, hard rules enforced)";
    case "devcouncil":
      return "strict (devcouncil: task required, all rules enforced)";
    default:
      return value.replace(/[_-]+/g, " ").toLowerCase();
  }
}

/** Canonical posture tier name (`strict`, `dev`, or `yolo`) from the shared contract. */
export function governancePostureTier(
  governance: GovernanceSummary | null | undefined,
  fallbackPosture?: string | null,
): string | null {
  const tier = governance?.posture_tier?.trim().toLowerCase();
  if (tier) return tier;
  const fallback = (fallbackPosture ?? "").trim().toLowerCase();
  if (!fallback) return null;
  if (fallback === "devcouncil" || fallback === "strict") return "strict";
  if (fallback === "host" || fallback === "dev") return "dev";
  if (fallback === "yolo") return "yolo";
  return fallback;
}

/** Joined non-strict reason string matching `tui.Status.StrictSummary` verbatim. */
export function governanceReasonText(
  governance: GovernanceSummary | null | undefined,
): string {
  if (!governance || governance.strict_run || governance.non_strict_reasons.length === 0) {
    return "";
  }
  return governance.non_strict_reasons.join("; ");
}

/**
 * Exact warning banner string mirroring `DrawStrictBanner` in
 * `manvi/ui/tui/statusbar.go:L353-L355`, or `null` when strict.
 */
export function formatNonStrictBanner(
  governance: GovernanceSummary | null | undefined,
): string | null {
  if (!governance || governance.strict_run) return null;
  const reasons = governanceReasonText(governance);
  return reasons ? `not a strict run: ${reasons}` : "not a strict run";
}
