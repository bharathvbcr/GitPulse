import type { HarnessStatus } from "../stores/harnessStore";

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

export type PostureTone = "ok" | "warn" | "danger" | "unknown";

export interface PosturePresentation {
  /** Normalized raw posture key (trimmed, lowercased). */
  readonly raw: string;
  /** Short badge label for status bars, chips, and compact strips. */
  readonly badge: string;
  /** Severity tone: ok for strict/devcouncil, warn for host/dev, danger for yolo, unknown otherwise. */
  readonly tone: PostureTone;
  /** True when this posture relaxes or disables policy enforcement. */
  readonly relaxed: boolean;
  /** Plain-language description of what this posture enforces. */
  readonly description: string;
  /** Human-readable non-strict reason for StrictSummary (empty when strict). */
  readonly nonStrictReason: string;
}

const KNOWN_POSTURES: Readonly<Record<string, Omit<PosturePresentation, "raw">>> = {
  strict: {
    badge: "Strict",
    tone: "ok",
    relaxed: false,
    description: "All rules enforced",
    nonStrictReason: "",
  },
  devcouncil: {
    badge: "Strict",
    tone: "ok",
    relaxed: false,
    description: "Task required",
    nonStrictReason: "",
  },
  host: {
    badge: "Host",
    tone: "warn",
    relaxed: true,
    description: "No task required (hard rules still apply)",
    nonStrictReason: "host checks (no task required)",
  },
  dev: {
    badge: "Dev",
    tone: "warn",
    relaxed: true,
    description: "Soft rules advisory (hard rules still apply)",
    nonStrictReason: "dev checks (soft rules advisory)",
  },
  yolo: {
    badge: "YOLO",
    tone: "danger",
    relaxed: true,
    description: "Policy gates disabled",
    nonStrictReason: "yolo checks (policy gates disabled)",
  },
};

/**
 * Shared presentation metadata for Manvi's active policy posture.
 *
 * Maps `strict`, `devcouncil`, `host`, `dev`, and `yolo` to consistent short
 * badges, severity tones, and plain-language descriptions across global chrome,
 * Settings, Overview, and Mavi panes. Unrecognized non-empty values are shown
 * verbatim (with underscores/hyphens as spaces) with `tone: "unknown"` rather
 * than guessed at; an empty posture returns null.
 */
export function harnessPosturePresentation(
  posture: string | null | undefined,
): PosturePresentation | null {
  const value = (posture ?? "").trim();
  if (!value) return null;
  const key = value.toLowerCase();
  const known = KNOWN_POSTURES[key];
  if (known) {
    return { raw: key, ...known };
  }
  const normalized = value.replace(/[_-]+/g, " ").toLowerCase();
  return {
    raw: key,
    badge: normalized,
    tone: "unknown",
    relaxed: false,
    description: normalized,
    nonStrictReason: "",
  };
}

/**
 * What Manvi reports as its `posture`, said as what it means for the user.
 * Delegates to [`harnessPosturePresentation`] so every surface shares one truth.
 */
export function harnessPostureLabel(posture: string | null | undefined): string | null {
  return harnessPosturePresentation(posture)?.description ?? null;
}
