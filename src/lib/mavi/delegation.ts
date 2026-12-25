// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Threads a thread delegated work to: the page's side of
 * `src-tauri/src/delegation.rs` (the shapes, snake_case as the host writes
 * them) and `src-tauri/src/mavi/delegate.rs` (the commands).
 *
 * The host owns a delegation: it starts the child in a worktree of its own,
 * decides when it has settled, and hands its result to the parent. The page
 * shows that and asks. In particular nothing here answers a child's
 * permission request; that is done in the child's own pane.
 */
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke, readIpcError } from "../ipc/invoke";
import { MAVI_MODES, type MaviModeId } from "./client";
import type { ThreadStatus } from "./threads";

export const MAVI_DELEGATION_EVENT = "mavi-delegation";

export type DelegationStatus =
  | "queued"
  | "starting"
  | "working"
  | "needs_you"
  | "completed"
  | "failed"
  | "interrupted"
  | "stopped";

export type DelegationDelivery = "none" | "pending" | "delivered" | "acknowledged" | "held";

export type DelegationRole = "implementation" | "research" | "review" | "test" | "general";

export type DelegationVerdict = "passed" | "failed" | "inconclusive";

/** The host's name for {@link import("./types").MaviBackend} here; the same three. */
export type DelegateBackend = "claude" | "codex" | "acp";

export type DelegationRecordState = "recorded" | "not_recorded";

export interface DelegationReview {
  readonly verdict: DelegationVerdict;
  readonly reviewer_id: string;
  readonly commit: string;
  readonly detail: string;
}

export interface DelegationOverlap {
  readonly delegation_id: string;
  readonly title: string;
  readonly files: string[];
}

export interface DelegationScope {
  readonly files: string[];
  readonly symbols_available: boolean;
  readonly reason: string | null;
  readonly overlaps: DelegationOverlap[];
  readonly warnings: string[];
}

export interface DelegationOutcome {
  readonly head_oid: string | null;
  readonly commits: number;
  readonly files: string[];
  readonly files_truncated: boolean;
  readonly uncommitted: number;
  readonly impact_available: boolean;
  readonly impact_reason: string | null;
  readonly impacted: number;
  readonly affected_tests: string[];
  readonly run_full_suite: boolean;
}

export interface DelegationRecord {
  readonly state: DelegationRecordState;
  readonly task_id: string | null;
  readonly run_id: string | null;
  readonly reason: string | null;
}

export interface Delegation {
  readonly id: string;
  readonly parent_key: string;
  /** The child's `ThreadRecord.key`. */
  readonly child_key: string;
  readonly session_id: string | null;
  readonly title: string;
  readonly role: DelegationRole;
  readonly backend: DelegateBackend;
  readonly launcher_id: string | null;
  readonly model: string | null;
  readonly mode: string;
  readonly status: DelegationStatus;
  readonly task: string;
  readonly repo_root: string;
  readonly worktree: string | null;
  readonly branch: string | null;
  readonly base_oid: string | null;
  readonly conversation_id: string | null;
  readonly result: string | null;
  readonly result_truncated: boolean;
  readonly error: string | null;
  readonly delivery: DelegationDelivery;
  readonly created_at_ms: number;
  readonly started_at_ms: number | null;
  readonly finished_at_ms: number | null;
  readonly turns: number;
  readonly review_of: string | null;
  readonly review: DelegationReview | null;
  readonly scope: DelegationScope | null;
  readonly outcome: DelegationOutcome | null;
  readonly record: DelegationRecord | null;
}

export interface DelegateRequest {
  readonly parent_key: string;
  readonly task: string;
  readonly title?: string | null;
  readonly backend: DelegateBackend;
  readonly launcher_id?: string | null;
  readonly model?: string | null;
  /** A mode id. Absent: the parent's own. A broader one is refused. */
  readonly mode?: string | null;
  readonly role?: DelegationRole | null;
  readonly files?: string[] | null;
  readonly review_of?: string | null;
  readonly task_id?: string | null;
  readonly force: boolean;
}

export interface DelegateAgent {
  readonly backend: DelegateBackend;
  readonly launcher_id: string | null;
  readonly label: string;
  readonly available: boolean;
  readonly reason: string | null;
  readonly can_resume: boolean;
}

export interface DelegationList {
  readonly delegations: Delegation[];
  readonly agents: DelegateAgent[];
  readonly max_running: number;
  readonly max_unfinished: number;
}

export const delegationClient = {
  delegate: (request: DelegateRequest) => invoke<Delegation>("cmd_mavi_delegate", { request }),
  list: () => invoke<DelegationList>("cmd_mavi_delegations"),
  message: (id: string, text: string, interrupt: boolean) =>
    invoke<Delegation>("cmd_mavi_delegation_message", { id, text, interrupt }),
  stop: (id: string) => invoke<Delegation>("cmd_mavi_delegation_stop", { id }),
  deliver: (id: string) => invoke<Delegation>("cmd_mavi_delegation_deliver", { id }),
  /** Ends every delegated thread of a parent that is leaving the list; how many were stopped. */
  forget: (parentKey: string) => invoke<number>("cmd_mavi_delegations_forget", { parentKey }),
};

export function onMaviDelegation(handler: (delegation: Delegation) => void): Promise<UnlistenFn> {
  return listen<Delegation>(MAVI_DELEGATION_EVENT, (event) => handler(event.payload));
}

// ---- what a delegation says ------------------------------------------------

/** Limits the host enforces (`src-tauri/src/delegation.rs`), so the form can say so first. */
export const MAX_TASK_BYTES = 32 * 1024;
export const MAX_TITLE_CHARS = 120;
export const MAX_DELEGATE_FILES = 32;

const UNFINISHED: ReadonlySet<DelegationStatus> = new Set(["queued", "starting", "working", "needs_you"]);

export function isUnfinished(delegation: Pick<Delegation, "status">): boolean {
  return UNFINISHED.has(delegation.status);
}

export const DELEGATION_STATUS_LABEL: Record<DelegationStatus, string> = {
  queued: "Queued",
  starting: "Starting",
  working: "Working",
  needs_you: "Needs you",
  completed: "Done",
  failed: "Failed",
  interrupted: "Interrupted",
  stopped: "Stopped",
};

export function delegationTone(status: DelegationStatus): "warn" | "accent" | "danger" | "ok" | "neutral" {
  switch (status) {
    case "needs_you":
      return "warn";
    case "starting":
    case "working":
      return "accent";
    case "failed":
      return "danger";
    case "completed":
      return "ok";
    default:
      return "neutral";
  }
}

export const ROLE_LABEL: Record<DelegationRole, string> = {
  general: "General",
  implementation: "Implementation",
  research: "Research",
  test: "Tests",
  review: "Review",
};

/** Needs the person first, then running, then the newest finished. */
const ORDER: readonly DelegationStatus[] = ["needs_you", "working", "starting", "queued"];

export function sortDelegations(list: readonly Delegation[]): Delegation[] {
  const rank = (d: Delegation) => {
    const at = ORDER.indexOf(d.status);
    return at < 0 ? ORDER.length : at;
  };
  return [...list].sort((a, b) => {
    const byStatus = rank(a) - rank(b);
    if (byStatus !== 0) return byStatus;
    return rank(a) === ORDER.length
      ? (b.finished_at_ms ?? b.created_at_ms) - (a.finished_at_ms ?? a.created_at_ms)
      : a.created_at_ms - b.created_at_ms;
  });
}

/** "2 working · 1 needs you · 1 done". */
export function delegationsHeadline(list: readonly Pick<Delegation, "status">[]): string {
  const count = (...statuses: DelegationStatus[]) => list.filter((d) => statuses.includes(d.status)).length;
  const parts: [number, string][] = [
    [count("working", "starting"), "working"],
    [count("needs_you"), count("needs_you") === 1 ? "needs you" : "need you"],
    [count("queued"), "queued"],
    [count("completed"), "done"],
    [count("failed"), "failed"],
    [count("interrupted"), "interrupted"],
    [count("stopped"), "stopped"],
  ];
  return parts
    .filter(([n]) => n > 0)
    .map(([n, word]) => `${n} ${word}`)
    .join(" · ");
}

/** What the change reaches. "Unknown" always carries its reason and is never "none". */
export function impactLine(outcome: DelegationOutcome | null): string {
  if (!outcome) return "Impact unknown: the result has not been checked yet.";
  if (!outcome.impact_available) {
    return `Impact unknown: ${outcome.impact_reason?.trim() || "the code index had no answer"}. Run the full test suite.`;
  }
  const reach = `${outcome.impacted} ${outcome.impacted === 1 ? "symbol" : "symbols"} reached`;
  return outcome.run_full_suite ? `${reach}. The list of tests is not complete; run the full test suite.` : `${reach}.`;
}

export function reviewLine(delegation: Pick<Delegation, "review">): string {
  const review = delegation.review;
  if (!review) return "Not verified";
  const at = review.commit ? ` at ${review.commit.slice(0, 8)}` : "";
  switch (review.verdict) {
    case "passed":
      return `Review passed${at}`;
    case "failed":
      return `Review failed${at}`;
    default:
      return "Review was inconclusive: not verified";
  }
}

export function recordLine(record: DelegationRecord | null): string {
  if (!record) return "Not on the Work board.";
  if (record.state === "recorded") {
    // A reason here is something that went wrong after it was recorded, such as its end not being written.
    const reason = record.reason?.trim();
    return `${record.task_id ? `On the Work board as ${record.task_id}.` : "On the Work board."}${reason ? ` ${reason}` : ""}`;
  }
  return `Not on the Work board: ${record.reason?.trim() || "no reason given"}`;
}

/** Said wherever ending a thread ends what it delegated, when the host's list could not be read. */
export const DELEGATIONS_UNKNOWN =
  "The list of threads it delegated has not been read. Any still running end too; what they changed stays in their worktrees.";

/** The settled delegations whose result the parent's agent has not been given. */
export function undelivered(list: readonly Delegation[]): Delegation[] {
  return list.filter((d) => d.delivery === "pending" || d.delivery === "held");
}

export function deliveryLine(delegation: Pick<Delegation, "delivery">): string {
  switch (delegation.delivery) {
    case "pending":
      return "Its result goes to this thread's agent when the agent is free.";
    case "held":
      return "Its result is waiting for you to send it to this thread's agent.";
    case "delivered":
    case "acknowledged":
      return "This thread's agent has its result.";
    default:
      return "";
  }
}

/** Why another agent cannot review this result yet, or null when it can. */
export function reviewBlocked(delegation: Delegation): string | null {
  if (delegation.review_of) return "This thread is itself a review.";
  if (isUnfinished(delegation)) return "It is still running.";
  const outcome = delegation.outcome;
  if (!outcome) return "Its changes have not been read yet.";
  if (outcome.commits === 0) return "It committed nothing, so there is no commit to review.";
  if (outcome.uncommitted > 0) return "It left uncommitted changes, and a review reads a commit.";
  return null;
}

/**
 * A child thread's status, from its agent's own summary and what the host
 * says about the delegation. A settled child's agent is stopped on purpose,
 * so without the delegation a finished one would read "Not running".
 */
export function childStatus(
  base: ThreadStatus,
  delegation: Pick<Delegation, "status" | "finished_at_ms"> | null,
  seenAt: number,
  open: boolean,
): ThreadStatus {
  if (!delegation || base === "needs_you" || base === "working") return base;
  const unseen = !open && (delegation.finished_at_ms ?? 0) > seenAt;
  switch (delegation.status) {
    case "needs_you":
      return "needs_you";
    case "starting":
    case "working":
      return "working";
    case "failed":
      return unseen ? "failed" : base;
    case "completed":
      return unseen ? "done" : base;
    default:
      return base;
  }
}

/**
 * The modes a child of a thread in `parent` may be given: never more than the
 * parent holds now, and never Bypass.
 */
export function delegateModes(parent: string): readonly (typeof MAVI_MODES)[number][] {
  const at = MAVI_MODES.findIndex((m) => m.id === parent);
  // An unknown parent mode grants nothing beyond the least.
  return MAVI_MODES.slice(0, Math.max(at, 0) + 1).filter((m) => m.id !== "bypass");
}

/** The mode a child gets when none is chosen: the parent's, or Auto under Bypass. */
export function inheritedMode(parent: string): MaviModeId {
  const known = MAVI_MODES.find((m) => m.id === parent)?.id ?? "inspect";
  return known === "bypass" ? "auto_review" : known;
}

/**
 * Why the host refuses a custom ACP agent for this work, or null. It decides
 * for itself when to ask, so Waylode cannot hold it to a mode that must not
 * edit unasked, nor trust it to only read in a review.
 */
export function acpRefusal(mode: string, reviewing: boolean): string | null {
  if (reviewing) return "Can't review: Waylode can't keep it from changing files.";
  if (mode !== "inspect" && mode !== "ask") return null;
  return `Waylode can't hold it to ${MAVI_MODES.find((m) => m.id === mode)?.label ?? mode} mode.`;
}

/** Repository-relative paths from a box with one per line (or comma separated), or why not. */
export function parseDelegateFiles(text: string): { files: string[] } | { error: string } {
  const files: string[] = [];
  for (const raw of text.split(/[\n,]/)) {
    const path = raw.trim().replace(/\\/g, "/").replace(/^\.\//, "");
    if (!path || files.includes(path)) continue;
    if (path.startsWith("/") || /^[A-Za-z]:/.test(path) || path.split("/").includes("..")) {
      return { error: `“${path}” is not a path inside the repository.` };
    }
    files.push(path);
  }
  if (files.length > MAX_DELEGATE_FILES) return { error: `Name at most ${MAX_DELEGATE_FILES} files or folders.` };
  return { files };
}

/**
 * Whether the host refused over scope (the launch preflight), which "Delegate
 * anyway" overrides. Every other refusal stands, and so does the one preflight
 * refusal with no override (a restack holding the branch).
 */
export function isForceable(error: unknown): boolean {
  const typed = readIpcError(error);
  if (typed?.kind !== "preflight_blocked") return false;
  const detail = typed.detail;
  if (!detail || typeof detail !== "object") return true;
  const { code, override_hint: hint } = detail as Record<string, unknown>;
  return code !== "branch_held" && hint !== null;
}

/** A refusal without the host's words for scripts ("pass force=true"): the form has a button for that. */
export function refusalText(message: string): string {
  return message.replace(/\s*Resolve the preflight issue or pass [^.]*force=true\.?/g, "").trim() || message;
}

const RESULT_HEADING = /^### .*\(delegation [^)]+\)\s*$/;

/** How many results a delivered message holds, from the heading the host writes for each. */
export function countResults(text: string): number {
  return text.split("\n").filter((row) => RESULT_HEADING.test(row)).length;
}
