import { invoke as tauriInvoke } from "../ipc/invoke";
import { askChoice } from "../stores/modalStore";

/** Tauri event emitted to a popout terminal window when its native close is intercepted. */
export const POPOUT_CLOSE_REQUESTED_EVENT = "popout-close-requested";

/** Tauri event emitted to `"main"` when a popout detaches or stops sessions. */
export const DETACHED_SESSIONS_CHANGED_EVENT = "gitpulse-detached-sessions-changed";

export interface PopoutCloseRequestedPayload {
  liveCount: number;
  protectedCount: number;
  unprotectedCount: number;
}

export interface WindowCloseSessionsResult {
  stopped: number;
  detachedProtected: number;
}

type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
type Choose = (options: {
  title: string;
  message: string;
  confirmLabel: string;
  alternateLabel: string;
  cancelLabel: string;
}) => Promise<"confirm" | "alternate" | null>;

/** Validates the `popout-close-requested` event payload at the IPC boundary. */
export function parsePopoutClosePayload(raw: unknown): PopoutCloseRequestedPayload | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const row = raw as Record<string, unknown>;
  const isCount = (v: unknown): v is number =>
    typeof v === "number" && Number.isInteger(v) && v >= 0;
  if (!isCount(row.liveCount) || !isCount(row.protectedCount) || !isCount(row.unprotectedCount)) {
    return null;
  }
  return {
    liveCount: row.liveCount,
    protectedCount: row.protectedCount,
    unprotectedCount: row.unprotectedCount,
  };
}

/**
 * Builds the confirmation dialog copy for closing a detached terminal window
 * with live shells. Confirm keeps sessions detached in the background;
 * alternate stops unprotected shells while keeping protected sessions running.
 */
export function popoutClosePrompt(payload: PopoutCloseRequestedPayload): {
  title: string;
  message: string;
  confirmLabel: string;
  alternateLabel: string;
  cancelLabel: string;
} {
  const { liveCount, protectedCount } = payload;
  const shellPhrase = liveCount === 1 ? "1 active terminal session is" : `${liveCount} active terminal sessions are`;
  let message = `${shellPhrase} running in this window. Keep ${liveCount === 1 ? "it" : "them"} running in the background or stop ${liveCount === 1 ? "it" : "them"} before closing?`;
  if (protectedCount > 0) {
    const protectedPhrase =
      protectedCount === 1
        ? "1 protected session will stay running in the background"
        : `${protectedCount} protected sessions will stay running in the background`;
    message = `${shellPhrase} running in this window. ${protectedPhrase} even if you choose Stop and close.`;
  }
  return {
    title: liveCount === 1 ? "Close detached terminal?" : `Close ${liveCount} detached terminals?`,
    message,
    confirmLabel: "Keep running",
    alternateLabel: "Stop and close",
    cancelLabel: "Cancel",
  };
}

/**
 * Prompts the user to either detach all sessions owned by this popout window
 * (`cmd_terminal_detach_window`) or stop unprotected sessions while detaching
 * protected ones (`cmd_terminal_close_window_sessions`).
 */
export async function handlePopoutCloseRequest(
  rawPayload: unknown,
  deps: { invoke?: Invoke; choose?: Choose } = {},
): Promise<"detached" | "stopped" | "cancelled"> {
  const payload = parsePopoutClosePayload(rawPayload);
  if (!payload || payload.liveCount === 0) {
    return "cancelled";
  }
  const choose = deps.choose ?? askChoice;
  const invoke = deps.invoke ?? (tauriInvoke as Invoke);
  const answer = await choose(popoutClosePrompt(payload));
  if (answer === "confirm") {
    await invoke<number>("cmd_terminal_detach_window");
    return "detached";
  }
  if (answer === "alternate") {
    await invoke<WindowCloseSessionsResult>("cmd_terminal_close_window_sessions");
    return "stopped";
  }
  return "cancelled";
}
