/**
 * What has to be true before git can write anything: a git new enough to
 * drive, and an identity to record commits under. Both used to surface as
 * git's own failure from whichever command ran first; these are the shapes
 * the backend now reports them in, and the checks the UI reads them with.
 */

/** Mirrors the Rust `GitPreflightStatus`. */
export type GitPreflightStatus = "ok" | "missing" | "outdated" | "broken" | "unchecked";

/** Mirrors the Rust `GitPreflight`. */
export interface GitPreflight {
  status: GitPreflightStatus;
  version: string | null;
  message: string | null;
  /** True when git satisfies `MIN_CLONE_GIT_VERSION` (2.45.1). */
  clone_ready: boolean;
  /** Actionable warning when git is >= 2.36.0 but < 2.45.1. */
  clone_warning: string | null;
  /** True when git satisfies `MIN_SUBMODULE_GIT_VERSION` (2.50.1). */
  submodule_ready: boolean;
  /** Actionable warning when git is >= 2.36.0 but < 2.50.1. */
  submodule_warning: string | null;
}

const STATUSES: readonly GitPreflightStatus[] = ["ok", "missing", "outdated", "broken", "unchecked"];

/** Refuses malformed IPC rather than reading it as "git is fine". */
export function parseGitPreflight(value: unknown): GitPreflight {
  if (!value || typeof value !== "object") throw new Error("Invalid git preflight");
  const record = value as Record<string, unknown>;
  const status = record.status;
  if (typeof status !== "string" || !STATUSES.includes(status as GitPreflightStatus)) {
    throw new Error("Invalid git preflight status");
  }
  const text = (field: unknown) => (typeof field === "string" ? field : null);
  const bool = (field: unknown) => (typeof field === "boolean" ? field : false);
  return {
    status: status as GitPreflightStatus,
    version: text(record.version),
    message: text(record.message),
    clone_ready: bool(record.clone_ready),
    clone_warning: text(record.clone_warning),
    submodule_ready: bool(record.submodule_ready),
    submodule_warning: text(record.submodule_warning),
  };
}

/**
 * The sentence to show, or null when there is nothing to tell the user.
 * `unchecked` is the probe being shed under load: it says nothing about git,
 * so it is not presented as a problem with git.
 */
export function preflightProblem(preflight: GitPreflight): string | null {
  if (preflight.status === "ok" || preflight.status === "unchecked") return null;
  return preflight.message ?? "Git couldn't be used.";
}

export interface StartupPreflightNotice {
  tone: "error" | "warn" | "unchecked";
  message: string;
  canRetry: boolean;
}

/**
 * Actionable startup notice for `App.svelte`'s non-blocking banner.
 * Unlike `preflightProblem`, `unchecked` is surfaced with a retry control
 * instead of being silently hidden, and a Git between 2.36.0 and 2.45.0
 * surfaces its clone-floor warning.
 */
export function preflightStartupNotice(preflight: GitPreflight): StartupPreflightNotice | null {
  if (preflight.status === "unchecked") {
    return {
      tone: "unchecked",
      message:
        preflight.message ??
        "Git readiness wasn't checked at startup because the system was busy.",
      canRetry: true,
    };
  }
  if (preflight.status !== "ok") {
    return {
      tone: "error",
      message: preflight.message ?? "Git couldn't be used.",
      canRetry: true,
    };
  }
  if (!preflight.clone_ready && preflight.clone_warning) {
    return {
      tone: "warn",
      message: preflight.clone_warning,
      canRetry: true,
    };
  }
  return null;
}

/** Mirrors the Rust `GitIdentity`. */
export interface GitIdentity {
  name: string | null;
  email: string | null;
}

/** Mirrors the Rust `IdentityScope`. */
export type IdentityScope = "repo" | "global";

// A commit refused for want of an identity arrives as an `identity_missing`
// error (see `IpcErrorKind` in ipc/invoke.ts), never recognised by its wording.

/** Client-side mirror of `GitWriter::validate_identity`; the backend still decides. */
export function identityProblem(name: string, email: string): string | null {
  const n = name.trim();
  const e = email.trim();
  if (!n || n.length > 256 || /[\u0000-\u001f\u007f]/.test(n)) return "Enter a name of 1 to 256 printable characters.";
  if (/[<>]/.test(n)) return "A name cannot contain < or >.";
  const at = e.lastIndexOf("@");
  if (e.length > 320 || /[\s<>\u0000-\u001f\u007f]/.test(e) || at <= 0 || at === e.length - 1) {
    return "Enter an email address such as you@example.org.";
  }
  return null;
}
