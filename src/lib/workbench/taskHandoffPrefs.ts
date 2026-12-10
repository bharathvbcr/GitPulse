/**
 * Lightweight defaults and sanitizers for remembered task-handoff preferences.
 *
 * Kept outside `taskHandoff.ts` so `interfaceStore.ts` can sanitize and persist
 * `taskHandoff` at startup without pulling `openMembership.ts`, `agentDefaults.ts`,
 * or `workbench/client.ts` into the startup bundle.
 */
import {
  asAgentProvider,
  PERMISSION_MODES,
  supportsManaged,
  type AgentProvider,
  type PermissionMode,
  type RunKind,
} from "./vocabulary";

export interface HandoffSettings {
  provider: AgentProvider;
  kind: RunKind;
  permission: PermissionMode;
  /** Opt-in multi-turn managed session parking (`max_continuations > 0`). */
  keepWarm?: boolean;
}

/**
 * What a profile with no remembered handoff starts from.
 *
 * Claude Code, because it is the agent this project is developed with and the
 * one its integration surfaces — plugin, hooks, notifications, managed adapter
 * — are exercised against. The connection stays terminal and the mode stays
 * `ask`: a first launch should be the reversible one, whichever provider runs
 * it, and the managed lane is a deliberate choice rather than a default.
 */
export function defaultHandoff(): HandoffSettings {
  return { provider: "claude", kind: "external_terminal", permission: "ask" };
}

export function isAgentProvider(value: unknown): value is AgentProvider {
  return asAgentProvider(value) !== null;
}

export function isRunKind(value: unknown): value is RunKind {
  return value === "external_terminal" || value === "managed";
}

/**
 * A remembered handoff, made safe to restore.
 *
 * Three rules, and each one closes a hole a plain `JSON.parse` would leave:
 * an unknown provider or mode falls back to the default; `bypass` is never
 * restored; and a managed run is only offered for a provider that has an
 * adapter, so a stored `{grok, managed}` cannot arrive at a launch button that
 * would fail.
 */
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
