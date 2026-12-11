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
  supports_clone: boolean;
  supports_submodules: boolean;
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
  return {
    status: status as GitPreflightStatus,
    version: text(record.version),
    message: text(record.message),
    supports_clone: typeof record.supports_clone === "boolean" ? record.supports_clone : false,
    supports_submodules:
      typeof record.supports_submodules === "boolean" ? record.supports_submodules : false,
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

/** True when the startup probe was deferred under load and can be retried. */
export function preflightNeedsRecheck(preflight: GitPreflight): boolean {
  return preflight.status === "unchecked";
}

/** Message to pair with a Recheck action when the probe was deferred. */
export function preflightUncheckedHint(preflight: GitPreflight): string | null {
  if (preflight.status !== "unchecked") return null;
  return preflight.message ?? "Git couldn't be checked yet while Waylode was starting.";
}

/**
 * Upgrade hint when Git meets the base 2.36 floor but is below 2.45.1,
 * which is required for cloning repositories safely (CVE-2024-32002).
 */
export function preflightCloneHint(preflight: GitPreflight): string | null {
  if (preflight.status !== "ok" || preflight.supports_clone) return null;
  const current = preflight.version ? ` (${preflight.version})` : "";
  return `Git${current} works for local repositories, but cloning requires Git 2.45.1 or newer. Update Git (for example \`brew install git\`) to enable cloning.`;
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
