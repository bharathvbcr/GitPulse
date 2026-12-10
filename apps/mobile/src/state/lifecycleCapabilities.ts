import type { AgentLifecycleAction, SessionSnapshot } from "../protocol/types";

export interface LifecycleActionState {
  readonly action: AgentLifecycleAction;
  readonly label: string;
  readonly enabled: boolean;
  readonly disabledReason?: string;
}

/**
 * Computes honest capability-gated availability and disabled reasons for each
 * host agent lifecycle action (`interrupt`, `stop`, `pause`, `resume`).
 */
export function deriveLifecycleActionStates(
  session: SessionSnapshot,
): readonly LifecycleActionState[] {
  const cap = session.capabilities;
  const presence = session.presence;

  const interruptSupported = cap.supports_interrupt === true;
  const stopSupported = cap.supports_stop === true;
  const pauseSupported = cap.supports_pause === true;
  const resumeSupported = cap.supports_resume === true;

  return [
    {
      action: "interrupt",
      label: "Interrupt",
      enabled: interruptSupported,
      disabledReason: interruptSupported
        ? undefined
        : `${session.harness} (${cap.approval_channel}) does not expose remote turn interrupt.`,
    },
    {
      action: "stop",
      label: "Stop",
      enabled: stopSupported,
      disabledReason: stopSupported
        ? undefined
        : `${session.harness} session cannot be stopped remotely from mobile.`,
    },
    {
      action: "pause",
      label: "Pause",
      enabled: pauseSupported && presence !== "paused",
      disabledReason: !pauseSupported
        ? `${session.harness} does not support remote pause.`
        : presence === "paused"
          ? "Session is already paused."
          : undefined,
    },
    {
      action: "resume",
      label: "Resume",
      enabled: resumeSupported,
      disabledReason: resumeSupported
        ? undefined
        : `${session.harness} does not support remote resume.`,
    },
  ];
}
