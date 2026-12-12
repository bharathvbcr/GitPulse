export type CooldownSessionKind = "mavi" | "terminal";

export type CooldownEntryStatus =
  | "queued"
  | "resuming"
  | "resumed"
  | "handed_off"
  | "cancelled"
  | "failed";

export type FallbackConfirmationMode = "ask" | "auto";

export type FallbackTargetId = "none" | "codex" | "claude-sonnet" | "claude-haiku";

export interface CooldownPolicy {
  sleep_guard_enabled: boolean;
  stagger_interval_secs: number;
  provider_concurrency_caps: Record<string, number>;
  fallback_enabled: boolean;
  fallback_threshold_mins: number;
  fallback_target: string;
  fallback_confirmation: FallbackConfirmationMode;
}

export interface SleepGuardStatus {
  enabled: boolean;
  active: boolean;
  supported: boolean;
  battery_paused: boolean;
  battery_pct?: number;
  reason: string;
}

export interface CooldownEntry {
  id: string;
  session_kind: CooldownSessionKind;
  session_id: string;
  native_session_id?: string;
  title: string;
  provider: string;
  model?: string;
  repo_path?: string;
  cwd?: string;
  permission_mode?: string;
  detected_at_ms: number;
  reset_at_ms: number;
  scheduled_resume_at_ms: number;
  stagger_slot: number;
  stagger_offset_secs: number;
  status: CooldownEntryStatus;
  reason?: string;
  fallback_eligible: boolean;
  fallback_target?: string;
  last_error?: string;
}

export interface CooldownEnqueueRequest {
  session_kind: CooldownSessionKind;
  session_id: string;
  native_session_id?: string | null;
  title: string;
  provider: string;
  model?: string | null;
  repo_path?: string | null;
  cwd?: string | null;
  permission_mode?: string | null;
  retry_after_secs?: number | null;
  reset_at_ms?: number | null;
  reason?: string | null;
}

export interface CooldownResumeDispatch {
  entry: CooldownEntry;
  action: "resume" | "fallback";
  fallback_target?: string;
}

export interface CooldownQueueSnapshot {
  entries: CooldownEntry[];
  active_count: number;
  next_resume_at_ms?: number;
  policy: CooldownPolicy;
  sleep_guard: SleepGuardStatus;
  now_ms: number;
}

export function defaultCooldownPolicy(): CooldownPolicy {
  return {
    sleep_guard_enabled: true,
    stagger_interval_secs: 15,
    provider_concurrency_caps: {},
    fallback_enabled: false,
    fallback_threshold_mins: 30,
    fallback_target: "none",
    fallback_confirmation: "ask",
  };
}

export function emptyCooldownSnapshot(): CooldownQueueSnapshot {
  return {
    entries: [],
    active_count: 0,
    policy: defaultCooldownPolicy(),
    sleep_guard: {
      enabled: true,
      active: false,
      supported: false,
      battery_paused: false,
      reason: "System sleep allowed",
    },
    now_ms: Date.now(),
  };
}
