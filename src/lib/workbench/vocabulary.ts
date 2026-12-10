/**
 * The workbench's closed vocabularies: task statuses, agent permission modes,
 * and how a run connects.
 *
 * Plain constants with no imports, so anything may read them. `client.ts`
 * re-exports every name here and remains the import each existing caller
 * uses; this file exists because `interfaceStore`, `ui/taskView` and
 * `taskHandoff` need the lists but must not pull `@tauri-apps/api` into the
 * preference layer, which loads before any IPC exists. Splitting the
 * constants is cheaper than a second hand-written copy of them.
 */

export const STATUSES = ["backlog", "ready", "in_progress", "review", "done"] as const;

export type TaskStatus = (typeof STATUSES)[number];

export const STATUS_LABELS: Record<TaskStatus, string> = {
  backlog: "Backlog",
  ready: "Ready",
  in_progress: "In progress",
  review: "Review",
  done: "Done",
};

/**
 * Names a status once had, and the column each one is read as. `inbox` was
 * merged into `backlog`: an old agent's call, a saved search, a stored
 * preference or a historical revision may still say it. This is the one place
 * that reads it; nothing is written, shown or advertised under the old name.
 * The Rust twin is `legacy_status` in `tasks/file_tasks.rs`.
 */
const LEGACY_STATUSES: Readonly<Record<string, TaskStatus>> = { inbox: "backlog" };

/** A status from untrusted input (stored preference, wire payload), or null. A retired name reads as the column it became. */
export function asTaskStatus(value: unknown): TaskStatus | null {
  const current = STATUSES.find((status) => status === value);
  if (current) return current;
  return typeof value === "string" && Object.hasOwn(LEGACY_STATUSES, value) ? LEGACY_STATUSES[value] : null;
}

/** Whether `value` is a retired status name rather than a current one. */
export function isLegacyStatus(value: unknown): boolean {
  return typeof value === "string" && Object.hasOwn(LEGACY_STATUSES, value);
}

/**
 * How much an agent may do without asking. Ordered least to most permissive;
 * `bypass` turns the provider's permission checks and sandbox off and is the
 * only one that needs a per-launch acknowledgement.
 */
export const PERMISSION_MODES = ["inspect", "ask", "edit", "auto_review", "preapproved", "bypass"] as const;
export type PermissionMode = (typeof PERMISSION_MODES)[number];

/**
 * Interactive CLIs GitPulse can hand a saved task to.
 *
 * A managed run is a narrower thing than a handoff — see `MANAGED_PROVIDERS`.
 */
export const AGENT_PROVIDERS = ["claude", "codex", "grok", "agy"] as const;
export type AgentProvider = (typeof AGENT_PROVIDERS)[number];

/**
 * What each provider is called on screen.
 *
 * Here rather than in `taskHandoff.ts` (which re-exports it) because this
 * module imports nothing: the path parser in `work/agentWorktree.ts` names
 * agent worktrees with these labels, and reaching them through the handoff
 * module would pull the workbench client into every path check.
 */
export const PROVIDER_LABELS: Record<AgentProvider, string> = {
  claude: "Claude Code",
  codex: "Codex",
  grok: "Grok",
  agy: "Antigravity",
};

/**
 * The providers a *managed* run may use.
 *
 * The limit is mechanical, not editorial: a managed run needs an adapter in
 * the harness that speaks that provider's own session protocol, and Codex,
 * Claude Code, and Antigravity have one. Widening this list without writing
 * that adapter would hand a run to a reader built for a different wire format.
 *
 * It lives here, beside `AGENT_PROVIDERS`, because both the wire-response
 * guards in `client.ts` and the handoff surfaces in `taskHandoff.ts` have to
 * agree with it, and they sit on opposite sides of that module boundary. A
 * copy in either one drifts silently — `launchManagedRun` carried exactly such
 * a copy (`provider === "codex"`) and rejected every managed Claude launch as
 * a malformed response. It is mirrored across processes by
 * `is_managed_provider` in Rust and `codingagent.ManagedProviders` in the
 * harness, and the four are checked against each other by
 * `managed-provider-parity-contract`.
 */
export const MANAGED_PROVIDERS = ["codex", "claude", "agy"] as const satisfies readonly AgentProvider[];

/** A provider a managed run may use — the type derived from that one list. */
export type ManagedProvider = (typeof MANAGED_PROVIDERS)[number];

export function supportsManaged(provider: AgentProvider): provider is ManagedProvider {
  return (MANAGED_PROVIDERS as readonly AgentProvider[]).includes(provider);
}

/** A provider from untrusted input (stored preference, wire payload), or null. */
export function asAgentProvider(value: unknown): AgentProvider | null {
  return AGENT_PROVIDERS.find((provider) => provider === value) ?? null;
}

/** A provider terminal GitPulse opens, or a connection GitPulse supervises. */
export type RunKind = "external_terminal" | "managed";

/**
 * How many attempts the profile may hold at once when the user has not
 * chosen — the store's `DEFAULT_ACTIVE_RUNS`. The user's choice lives in
 * agent defaults (Settings → Agents) and the host passes it to the store.
 */
export const DEFAULT_LIVE_RUNS = 8;

/**
 * The most the user may choose — the store's `MAX_ACTIVE_RUNS_CEILING`, which
 * Manvi's managed runner also refuses past. A resource bound on one machine,
 * not a product limit. It also sizes the queue of terminals waiting to open:
 * there can never be more live attempts than this.
 *
 * `documented-counts-contract.test.ts` reads both from the vendored
 * `dc-store/src/workbench/runs.rs` to keep them equal. One checkout holds
 * one attempt.
 */
export const MAX_LIVE_RUNS = 64;

/** Single-line cleaned task title with length cap, or `(untitled)`. */
export function displayTitle(title: unknown, cap = 80): string {
  if (typeof title !== "string") return "(untitled)";
  const cleaned = title.replace(/[\u0000-\u001F\u007F]/g, " ").replace(/\s+/g, " ").trim();
  if (!cleaned) return "(untitled)";
  if (!Number.isFinite(cap) || cap < 8) return cleaned.slice(0, 8);
  return cleaned.length > cap ? `${cleaned.slice(0, cap - 1)}…` : cleaned;
}
