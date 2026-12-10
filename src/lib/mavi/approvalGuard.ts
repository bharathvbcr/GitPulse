/**
 * Shared approval & question triage safety state machine and pane-scoped
 * shortcut routing, matching Manvi's TUI ApprovalCard safety contract
 * (`manvi/ui/tui/approval.go`).
 */
import { KEYMAP_ACTION_EVENT } from "../stores/keymapStore";

/** How long a card must be visibly painted with no refused input before accepting shortcuts. */
export const APPROVAL_QUIET_MS = 400;

/** Shared DOM selector matching open MaviApproval and MaviQuestion request cards. */
export const REQUEST_CARD_SELECTOR = "[data-mavi-request-card][data-request]";

export interface ApprovalGuard {
  /** Record that the card is visibly painted; idempotent while painted. */
  markPainted(): void;
  /** Record that the card left focus or visibility; idempotent while away. */
  leave(): void;
  /**
   * Admit a user shortcut if the 400 ms quiet gate has elapsed.
   * Early inputs or the first input after returning are dropped (never queued)
   * and restart the quiet period.
   */
  admit(): boolean;
  /** Non-mutating check of whether the guard is currently armed. */
  isArmed(): boolean;
}

export function createApprovalGuard(clock: () => number = () => Date.now()): ApprovalGuard {
  let painted = false;
  let armed = false;
  let returned = false;
  let quietFrom: number | null = null;

  return {
    markPainted() {
      if (painted) return;
      painted = true;
      quietFrom = clock();
    },
    leave() {
      if (painted) {
        returned = true;
      }
      painted = false;
      armed = false;
      quietFrom = null;
    },
    admit() {
      if (armed) return true;
      const now = clock();
      if (painted && returned) {
        returned = false;
        quietFrom = now;
        return false;
      }
      if (!painted || quietFrom === null || now - quietFrom < APPROVAL_QUIET_MS) {
        if (painted) {
          quietFrom = now;
        }
        return false;
      }
      armed = true;
      return true;
    },
    isArmed() {
      if (armed) return true;
      if (!painted || returned || quietFrom === null) return false;
      return clock() - quietFrom >= APPROVAL_QUIET_MS;
    },
  };
}

export interface AllowDisarmInput {
  readonly hiddenBytes?: number;
  /** The fallback JSON preview was cut short, so the full payload cannot be inspected. */
  readonly previewTruncated?: boolean;
  readonly subjectScrollable: boolean;
  readonly subjectReadToEnd: boolean;
}

/**
 * Allow is disarmed whenever the host withheld payload bytes, the fallback
 * preview was truncated, or a scrollable command/diff preview has not yet been
 * scrolled to the end.
 */
export function isAllowDisarmed(input: AllowDisarmInput): boolean {
  if (input.hiddenBytes !== undefined) return true;
  if (input.previewTruncated) return true;
  if (input.subjectScrollable && !input.subjectReadToEnd) return true;
  return false;
}

export interface ScrollMetricsLike {
  readonly scrollTop: number;
  readonly clientHeight: number;
  readonly scrollHeight: number;
}

/** True when the container overflows vertically by more than 2px. */
export function isVerticallyScrollable(metrics: ScrollMetricsLike): boolean {
  return metrics.scrollHeight > metrics.clientHeight + 2;
}

/** True when scrolled within 4px of the bottom (or not scrollable). */
export function isScrolledToEnd(metrics: ScrollMetricsLike): boolean {
  if (!isVerticallyScrollable(metrics)) return true;
  return metrics.scrollTop + metrics.clientHeight >= metrics.scrollHeight - 4;
}

/** Minimal DOM surface required for pane-scoped approval dispatch (testable in Node). */
export interface RequestCardElementLike {
  readonly dataset: { readonly request?: string };
  contains?(node: unknown): boolean;
  dispatchEvent(event: Event): boolean;
}

export interface PaneElementLike {
  readonly offsetParent: unknown;
  closest(selector: string): unknown;
  querySelectorAll(selector: string): Iterable<RequestCardElementLike>;
}

/**
 * True when the pane is focused, mounted, visible, and not inside an `[inert]`
 * ancestor (such as behind the terminal dock).
 */
export function isPaneInteractive(paneEl: PaneElementLike | null | undefined, focused: boolean): boolean {
  if (!focused || !paneEl) return false;
  if (paneEl.closest("[inert]") !== null) return false;
  if (paneEl.offsetParent === null) return false;
  return true;
}

/**
 * Picks the on-screen request card to receive a pane-scoped shortcut: prefers
 * the on-screen card containing `activeElement`, otherwise the first on-screen
 * request card in document order.
 */
export function findTargetRequestCard(
  paneEl: PaneElementLike,
  onScreen: ReadonlySet<string>,
  activeElement: unknown = null,
): RequestCardElementLike | null {
  const candidates: RequestCardElementLike[] = [];
  for (const el of paneEl.querySelectorAll(REQUEST_CARD_SELECTOR)) {
    const requestId = el.dataset.request ?? "";
    if (requestId && onScreen.has(requestId)) {
      candidates.push(el);
    }
  }
  if (candidates.length === 0) return null;
  if (activeElement) {
    const focusedCard = candidates.find((el) => el === activeElement || el.contains?.(activeElement) === true);
    if (focusedCard) return focusedCard;
  }
  return candidates[0]!;
}

/**
 * Pane-scoped handler for global `KEYMAP_ACTION_EVENT` (`mavi.approve` / `mavi.deny`).
 * Ignores unfocused, hidden, or `[inert]` panes and off-screen cards.
 * Returns true if a target card handled the action.
 */
export function dispatchPaneKeymapAction(
  paneEl: PaneElementLike | null | undefined,
  focused: boolean,
  onScreen: ReadonlySet<string>,
  rawEvent: Event,
  activeElement: unknown = null,
): boolean {
  if (rawEvent.defaultPrevented) return false;
  const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
  if (action !== "mavi.approve" && action !== "mavi.deny") return false;
  if (!isPaneInteractive(paneEl, focused)) return false;
  const target = findTargetRequestCard(paneEl!, onScreen, activeElement);
  if (!target) return false;

  const forwarded = new CustomEvent<{ action: string }>(KEYMAP_ACTION_EVENT, {
    detail: { action },
    cancelable: true,
    bubbles: false,
  });
  target.dispatchEvent(forwarded);
  if (forwarded.defaultPrevented) {
    rawEvent.preventDefault();
    return true;
  }
  return false;
}

const NON_TEXT_INPUT_TYPES = new Set(["checkbox", "radio", "button", "submit", "reset"]);

/**
 * True when an event target is a text-entry control (textarea, contenteditable,
 * or text-like input) where single-key shortcuts must stay disabled.
 */
export function isTextEntryTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as {
    tagName?: string;
    type?: string;
    isContentEditable?: boolean;
  };
  if (el.isContentEditable) return true;
  const tag = el.tagName?.toUpperCase();
  if (tag === "TEXTAREA" || tag === "SELECT") return true;
  if (tag === "INPUT") {
    const type = (el.type ?? "text").toLowerCase();
    return !NON_TEXT_INPUT_TYPES.has(type);
  }
  return false;
}

export type ChipTone = "neutral" | "accent" | "ok" | "warn" | "danger" | "info" | "unknown";

/** Maps an optional policy severity label to a GitPulse chip tone. */
export function severityTone(severity: string | null | undefined): ChipTone {
  const norm = severity?.trim().toLowerCase() ?? "";
  if (norm === "critical" || norm === "high" || norm === "danger" || norm === "error") return "danger";
  if (norm === "medium" || norm === "warn" || norm === "warning") return "warn";
  if (norm === "low" || norm === "info") return "info";
  return "neutral";
}

/** Formats elapsed waiting duration for approval/question card headers. */
export function formatWaitDuration(sinceMs: number | null | undefined, nowMs: number): string {
  if (sinceMs === null || sinceMs === undefined || !Number.isFinite(sinceMs)) return "";
  const sec = Math.max(0, Math.floor((nowMs - sinceMs) / 1000));
  if (sec < 60) return `${sec}s`;
  const min = Math.floor(sec / 60);
  if (min < 60) return `${min}m ${sec % 60}s`;
  return `${Math.floor(min / 60)}h ${min % 60}m`;
}

export type QuestionKeyAction =
  | { readonly kind: "none" }
  | { readonly kind: "blocked" }
  | { readonly kind: "submit" }
  | { readonly kind: "decline" }
  | { readonly kind: "pick"; readonly optionIndex: number }
  | { readonly kind: "toggle_highlighted" }
  | { readonly kind: "move_highlight"; readonly delta: -1 | 1 };

export interface QuestionKeyInput {
  readonly key: string;
  readonly metaKey: boolean;
  readonly ctrlKey: boolean;
  readonly altKey: boolean;
  readonly shiftKey: boolean;
  readonly inTextInput: boolean;
  readonly isButtonOrCheckbox: boolean;
  readonly optionCount: number;
  readonly multiSelect: boolean;
}

/**
 * Pure keyboard triage resolver for `MaviQuestion`.
 * Enforces the 400 ms quiet gate via `guard.admit()` and disables single-key
 * shortcuts when focus is inside a text input or textarea.
 */
export function resolveQuestionKeyAction(
  input: QuestionKeyInput,
  guard: ApprovalGuard,
): QuestionKeyAction {
  const mod = input.metaKey || input.ctrlKey;

  // CmdOrCtrl+Enter submits (allowed even from the "Other" text input).
  if (mod && !input.altKey && !input.shiftKey && input.key === "Enter") {
    return guard.admit() ? { kind: "submit" } : { kind: "blocked" };
  }

  // CmdOrCtrl+Backspace/Delete declines when not editing text.
  if (
    mod &&
    !input.altKey &&
    !input.shiftKey &&
    !input.inTextInput &&
    (input.key === "Backspace" || input.key === "Delete")
  ) {
    return guard.admit() ? { kind: "decline" } : { kind: "blocked" };
  }

  // Never intercept single-key shortcuts while typing in a text input or when modifiers are held.
  if (input.inTextInput || mod || input.altKey) {
    return { kind: "none" };
  }

  if (input.key === "Escape") {
    return guard.admit() ? { kind: "decline" } : { kind: "blocked" };
  }

  if (input.key >= "1" && input.key <= "9") {
    const optionIndex = Number(input.key) - 1;
    if (optionIndex >= input.optionCount) return { kind: "none" };
    return guard.admit() ? { kind: "pick", optionIndex } : { kind: "blocked" };
  }

  if (input.key === " " && input.multiSelect && !input.isButtonOrCheckbox && input.optionCount > 0) {
    return guard.admit() ? { kind: "toggle_highlighted" } : { kind: "blocked" };
  }

  if (input.key === "ArrowDown" && input.optionCount > 0) {
    return guard.admit() ? { kind: "move_highlight", delta: 1 } : { kind: "blocked" };
  }

  if (input.key === "ArrowUp" && input.optionCount > 0) {
    return guard.admit() ? { kind: "move_highlight", delta: -1 } : { kind: "blocked" };
  }

  return { kind: "none" };
}

/** Validates scoped capability grant inputs before submission. */
export function validateCapabilityGrantForm(input: {
  readonly reason: string;
  readonly pathGlobs: readonly string[];
  readonly argvPrefixes: readonly string[];
}): { readonly ok: true; readonly reason: string } | { readonly ok: false; readonly error: string } {
  const reason = input.reason.trim();
  if (!reason) {
    return { ok: false, error: "Provide a non-empty reason for this capability grant." };
  }
  if (input.argvPrefixes.length === 0 && input.pathGlobs.length === 0) {
    return { ok: false, error: "Provide at least one path glob or argv prefix." };
  }
  return { ok: true, reason };
}
