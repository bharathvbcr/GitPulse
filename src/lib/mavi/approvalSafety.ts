/**
 * Cross-surface approval safety engine driven by the Manvi-owned contract
 * (`contracts/approval.safety.schema.json`).
 *
 * Mirrors Manvi's `ApprovalCard` (`manvi/ui/tui/approval.go`):
 * - 400 ms quiet gate after first paint (restarted on every refused input)
 * - `leave()` closes the gate on pane blur / `[inert]` / hidden view and
 *   marks `returned`, so the first input upon returning is dropped and restarts
 *   the quiet gate
 * - Deny is the default option (index 0) and `Esc` always denies / declines
 * - Allow is disarmed whenever `hiddenBytes` is set, the rule is non-grantable,
 *   or a long subject has not been scrolled to its end
 * - Allow justification, question write-ins, and capability grant reasons must
 *   all be non-empty after trimming; no placeholder text is ever fabricated
 *
 * If an older or unrecognized contract schema version is loaded, strict safe
 * defaults apply automatically.
 */
import rawContract from "../../../contracts/approval.safety.schema.json";

export interface ApprovalSafetyModalKeys {
  readonly confirm: readonly string[];
  readonly deny: readonly string[];
  readonly next_option: readonly string[];
  readonly prev_option: readonly string[];
  readonly toggle_select: readonly string[];
  readonly toggle_diff: readonly string[];
  readonly scroll_subject_up: readonly string[];
  readonly scroll_subject_down: readonly string[];
  readonly direct_pick_range: readonly [string, string];
}

export interface ApprovalSafetyContract {
  readonly schema_version: number;
  readonly owner: string;
  readonly quiet_gate_ms: number;
  readonly default_option: "deny";
  readonly require_non_empty_allow_reason: boolean;
  readonly require_non_empty_write_in: boolean;
  readonly reject_blank_grant_reason: boolean;
  readonly disarm_allow_on_hidden_bytes: boolean;
  readonly disarm_allow_on_unread_subject: boolean;
  readonly subject_row_budget: number;
  readonly diff_preview_collapsed_lines: number;
  readonly diff_preview_expanded_lines: number;
  readonly leave_resets_quiet_gate: boolean;
  readonly return_drops_first_input: boolean;
  readonly multi_select_requires_explicit_tick: boolean;
  readonly modal_keys: ApprovalSafetyModalKeys;
}

/** Strict fail-closed defaults used whenever a contract is missing or unrecognized. */
export const STRICT_APPROVAL_SAFETY_DEFAULTS: ApprovalSafetyContract = Object.freeze({
  schema_version: 1,
  owner: "Manvi",
  quiet_gate_ms: 400,
  default_option: "deny",
  require_non_empty_allow_reason: true,
  require_non_empty_write_in: true,
  reject_blank_grant_reason: true,
  disarm_allow_on_hidden_bytes: true,
  disarm_allow_on_unread_subject: true,
  subject_row_budget: 8,
  diff_preview_collapsed_lines: 8,
  diff_preview_expanded_lines: 40,
  leave_resets_quiet_gate: true,
  return_drops_first_input: true,
  multi_select_requires_explicit_tick: true,
  modal_keys: Object.freeze({
    confirm: ["enter"],
    deny: ["esc"],
    next_option: ["down", "j"],
    prev_option: ["up", "k"],
    toggle_select: ["space"],
    toggle_diff: ["v"],
    scroll_subject_up: ["pgup"],
    scroll_subject_down: ["pgdn"],
    direct_pick_range: ["1", "9"] as const,
  }),
});

/**
 * Resolves a contract payload against strict safety invariants.
 * Unknown schema versions or weaker/invalid values fall back to strict defaults
 * (deny first, >= 400 ms quiet gate, no blank reasons, disarm on hidden/unread).
 */
export function resolveApprovalSafetyContract(input: unknown): ApprovalSafetyContract {
  if (!input || typeof input !== "object") return STRICT_APPROVAL_SAFETY_DEFAULTS;
  const doc = input as Record<string, unknown>;
  if (doc.schema_version !== 1) return STRICT_APPROVAL_SAFETY_DEFAULTS;

  const quietGateMs =
    typeof doc.quiet_gate_ms === "number" && Number.isFinite(doc.quiet_gate_ms) && doc.quiet_gate_ms >= STRICT_APPROVAL_SAFETY_DEFAULTS.quiet_gate_ms
      ? Math.trunc(doc.quiet_gate_ms)
      : STRICT_APPROVAL_SAFETY_DEFAULTS.quiet_gate_ms;

  const subjectRowBudget =
    typeof doc.subject_row_budget === "number" && Number.isSafeInteger(doc.subject_row_budget) && doc.subject_row_budget > 0
      ? doc.subject_row_budget
      : STRICT_APPROVAL_SAFETY_DEFAULTS.subject_row_budget;

  const diffCollapsed =
    typeof doc.diff_preview_collapsed_lines === "number" && Number.isSafeInteger(doc.diff_preview_collapsed_lines) && doc.diff_preview_collapsed_lines > 0
      ? doc.diff_preview_collapsed_lines
      : STRICT_APPROVAL_SAFETY_DEFAULTS.diff_preview_collapsed_lines;

  const diffExpanded =
    typeof doc.diff_preview_expanded_lines === "number" && Number.isSafeInteger(doc.diff_preview_expanded_lines) && doc.diff_preview_expanded_lines >= diffCollapsed
      ? doc.diff_preview_expanded_lines
      : STRICT_APPROVAL_SAFETY_DEFAULTS.diff_preview_expanded_lines;

  return Object.freeze({
    schema_version: 1,
    owner: typeof doc.owner === "string" && doc.owner.trim() ? doc.owner : STRICT_APPROVAL_SAFETY_DEFAULTS.owner,
    quiet_gate_ms: quietGateMs,
    // Fail closed: deny is always option 0.
    default_option: "deny",
    require_non_empty_allow_reason: doc.require_non_empty_allow_reason !== false,
    require_non_empty_write_in: doc.require_non_empty_write_in !== false,
    reject_blank_grant_reason: doc.reject_blank_grant_reason !== false,
    disarm_allow_on_hidden_bytes: doc.disarm_allow_on_hidden_bytes !== false,
    disarm_allow_on_unread_subject: doc.disarm_allow_on_unread_subject !== false,
    subject_row_budget: subjectRowBudget,
    diff_preview_collapsed_lines: diffCollapsed,
    diff_preview_expanded_lines: diffExpanded,
    leave_resets_quiet_gate: doc.leave_resets_quiet_gate !== false,
    return_drops_first_input: doc.return_drops_first_input !== false,
    multi_select_requires_explicit_tick: doc.multi_select_requires_explicit_tick !== false,
    modal_keys: STRICT_APPROVAL_SAFETY_DEFAULTS.modal_keys,
  });
}

export const APPROVAL_SAFETY: ApprovalSafetyContract = resolveApprovalSafetyContract(rawContract);

/**
 * Quiet-gate state machine matching `ApprovalCard` (`manvi/ui/tui/approval.go:L222-L299`).
 */
export class ApprovalSafetyGate {
  private painted = false;
  private quietFrom: number | null = null;
  private armed = false;
  private returned = false;
  private readonly quietMs: number;
  private readonly leaveResets: boolean;
  private readonly returnDropsFirst: boolean;
  private readonly clock: () => number;

  constructor(
    contract: ApprovalSafetyContract = APPROVAL_SAFETY,
    clock: () => number = () => Date.now(),
  ) {
    this.quietMs = contract.quiet_gate_ms;
    this.leaveResets = contract.leave_resets_quiet_gate;
    this.returnDropsFirst = contract.return_drops_first_input;
    this.clock = clock;
  }

  /** Records that the review surface is visible and focused. Only the first paint counts. */
  markPainted(now: number = this.clock()): void {
    if (this.painted) return;
    this.painted = true;
    this.quietFrom = now;
  }

  /**
   * Closes the gate when the drawer loses focus, sits under `[inert]`, or hides.
   * Idempotent: a second call while away preserves `returned`.
   */
  leave(): void {
    if (!this.leaveResets) return;
    if (this.painted) {
      this.returned = true;
    }
    this.painted = false;
    this.armed = false;
    this.quietFrom = null;
  }

  /** Resets the gate completely when a new request is promoted in the FIFO queue. */
  resetForNewRequest(now?: number): void {
    this.painted = false;
    this.armed = false;
    this.returned = false;
    this.quietFrom = null;
    if (now !== undefined) {
      this.markPainted(now);
    }
  }

  /**
   * Reports whether an input arriving now may act on the review drawer.
   * Refused input is dropped (never deferred) and restarts the quiet period.
   */
  admit(now: number = this.clock()): boolean {
    if (this.armed) return true;
    if (this.painted && this.returned && this.returnDropsFirst) {
      this.returned = false;
      this.quietFrom = now;
      return false;
    }
    if (!this.painted || this.quietFrom === null || now - this.quietFrom < this.quietMs) {
      if (this.painted) {
        this.quietFrom = now;
      }
      return false;
    }
    this.armed = true;
    return true;
  }

  /** Remaining quiet-gate wait in ms (0 when armed or ready). */
  remainingMs(now: number = this.clock()): number {
    if (this.armed) return 0;
    if (!this.painted || this.quietFrom === null) return this.quietMs;
    if (this.returned && this.returnDropsFirst) return this.quietMs;
    return Math.max(0, this.quietMs - (now - this.quietFrom));
  }

  get isPainted(): boolean {
    return this.painted;
  }

  get isArmed(): boolean {
    return this.armed;
  }

  get isReturned(): boolean {
    return this.returned;
  }
}

export interface AllowDisarmInput {
  readonly grantable?: boolean;
  readonly hiddenBytes?: number;
  readonly subjectOverflow: boolean;
  readonly subjectEndPainted: boolean;
}

export type AllowDisarmReason = "not_grantable" | "hidden_bytes" | "subject_unread" | null;

/** Determines whether the Allow option must be disarmed and why. */
export function allowDisarmReason(
  input: AllowDisarmInput,
  contract: ApprovalSafetyContract = APPROVAL_SAFETY,
): AllowDisarmReason {
  if (input.grantable === false) return "not_grantable";
  if (contract.disarm_allow_on_hidden_bytes && input.hiddenBytes !== undefined) {
    return "hidden_bytes";
  }
  if (contract.disarm_allow_on_unread_subject && input.subjectOverflow && !input.subjectEndPainted) {
    return "subject_unread";
  }
  return null;
}

/** Validates an allow justification reason (rejects empty/whitespace-only). */
export function validateAllowReason(
  reason: string,
  contract: ApprovalSafetyContract = APPROVAL_SAFETY,
): string | null {
  const trimmed = reason.trim();
  if (contract.require_non_empty_allow_reason && trimmed.length === 0) {
    return "Provide a reason for allowing this request.";
  }
  return null;
}

/** Validates a question write-in answer (rejects empty/whitespace-only). */
export function validateWriteIn(
  text: string,
  contract: ApprovalSafetyContract = APPROVAL_SAFETY,
): string | null {
  const trimmed = text.trim();
  if (contract.require_non_empty_write_in && trimmed.length === 0) {
    return "Write an answer before submitting.";
  }
  return null;
}

/** Validates a scoped capability grant reason (rejects empty/whitespace-only). */
export function validateGrantReason(
  reason: string,
  contract: ApprovalSafetyContract = APPROVAL_SAFETY,
): string | null {
  const trimmed = reason.trim();
  if (contract.reject_blank_grant_reason && trimmed.length === 0) {
    return "Provide a reason for this capability grant.";
  }
  return null;
}

/** Formats elapsed wait time for the drawer header (e.g. "0s", "14s", "2m 05s"). */
export function formatWaitElapsed(arrivedAtMs: number | null, nowMs: number): string {
  if (arrivedAtMs === null) return "0s";
  const secs = Math.max(0, Math.floor((nowMs - arrivedAtMs) / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  return `${mins}m ${String(rem).padStart(2, "0")}s`;
}
