/**
 * Lightweight persisted handoff-settings helpers used by `interfaceStore.ts`
 * without pulling the full `taskHandoff.ts` launch/checkout module into startup.
 */
import {
  asAgentProvider,
  PERMISSION_MODES,
  supportsManaged,
  type AgentProvider,
  type PermissionMode,
  type RunKind,
} from "./vocabulary";
import { describeFailure } from "../ui/copy/describeFailure";

export interface HandoffSettings {
  provider: AgentProvider;
  kind: RunKind;
  permission: PermissionMode;
  /** Opt-in multi-turn managed session parking (`max_continuations > 0`). */
  keepWarm?: boolean;
}

export function defaultHandoff(): HandoffSettings {
  return { provider: "claude", kind: "external_terminal", permission: "ask" };
}

export function isAgentProvider(value: unknown): value is AgentProvider {
  return asAgentProvider(value) !== null;
}

export function isRunKind(value: unknown): value is RunKind {
  return value === "external_terminal" || value === "managed";
}

export function sanitizeHandoff(value: unknown): HandoffSettings {
  const base = defaultHandoff();
  if (!value || typeof value !== "object") return base;
  const raw = value as Partial<HandoffSettings>;
  const provider = isAgentProvider(raw.provider) ? raw.provider : base.provider;
  const kind = isRunKind(raw.kind) && supportsManaged(provider) ? raw.kind : "external_terminal";
  const permission =
    PERMISSION_MODES.includes(raw.permission as PermissionMode) && raw.permission !== "bypass"
      ? (raw.permission as PermissionMode)
      : base.permission;
  return {
    provider,
    kind,
    permission,
    ...(kind === "managed" && raw.keepWarm === true ? { keepWarm: true } : {}),
  };
}

export function reconcileHandoff(settings: HandoffSettings): HandoffSettings {
  const kind = supportsManaged(settings.provider) ? settings.kind : "external_terminal";
  const { keepWarm, ...rest } = settings;
  return {
    ...rest,
    kind,
    ...(kind === "managed" && keepWarm === true ? { keepWarm: true } : {}),
  };
}

export const RUN_START_FAILED_LABEL: string = describeFailure(
  { verb: "start", object: "the run" },
  "",
).headline.replace(/\.$/, "");

export function runStateLabel(state: string): string {
  switch (state) {
    case "prepared": return "Prepared";
    case "starting": return "Starting";
    case "running": return "Running";
    case "exited": return "Exited";
    case "failed": return RUN_START_FAILED_LABEL;
    case "cancelled": return "Canceled";
    case "unresolved": return "Unresolved";
    default: return state;
  }
}
