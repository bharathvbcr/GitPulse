/**
 * Shared host-headroom evaluation over `hostLoadPulse` (`src/lib/stores/hostLoadStore.ts`).
 *
 * Centralises the power, thermal, memory-pressure and CPU-load thresholds so
 * moving wallpapers (`wallpaperMotion.ts`), float blur (`apply.ts`), and 120 Hz
 * native rendering (`nativeRendering.ts`) all agree on when the host is under
 * pressure.
 *
 * Two modes share one evaluation:
 * - Strict room (`room`, with `QUIET_PULSES` hysteresis): fails closed whenever
 *   readings are missing, stale, or host sensing is disabled. Used by moving
 *   wallpapers.
 * - Active pressure (`constrained` / `pressureReason`): fails closed only when
 *   `hostLoadPulse` is enabled, fresh/stale_recent, and reports battery, serious
 *   or critical thermal state, memory pressure / compressor thrash, or load
 *   above `BUSY_LOAD`. When no pulse has arrived or host sensing is turned off,
 *   `constrained` stays `false` so user preferences remain predictable.
 */
import { derived, type Readable } from "svelte/store";
import { hostLoadPulse, type HostLoadPulse } from "../../stores/hostLoadStore";

/** Load per logical core at or under which the host counts as quiet. */
export const QUIET_LOAD = 0.5;
/** Load per logical core above which expensive effects step down at once. */
export const BUSY_LOAD = 0.75;
/** Consecutive quiet pulses (about 2 s apart) before wallpaper motion starts. */
export const QUIET_PULSES = 3;
/** A pulse older than this is no reading at all (five missed sampler ticks). */
export const PULSE_EXPIRY_MS = 10_000;

export type HostPressureReason = "battery" | "thermal" | "pressure" | "busy";

export type HostHeadroomReason =
  | "ok"
  | "settling"
  | "unknown"
  | "sensing-off"
  | HostPressureReason;

export interface HostHeadroomInput {
  readonly pulse: HostLoadPulse | null;
  /** Milliseconds since the last pulse arrived, or null when none has. */
  readonly pulseAgeMs: number | null;
  /** Increments once per pulse that arrived; hysteresis counts these. */
  readonly pulseSeq: number;
}

export interface HostHeadroomState {
  /** Whether the host has strict room with hysteresis (wallpaper motion). */
  readonly room: boolean;
  readonly reason: HostHeadroomReason;
  /** Consecutive quiet pulses seen while the host did not yet have room. */
  readonly quiet: number;
  /** The `pulseSeq` last counted, so a re-check between pulses counts nothing. */
  readonly seq: number;
  /** The load per core the decision saw, for reason notices. */
  readonly load: number | null;
  /**
   * True only when `hostLoadPulse` is enabled, current, and reports active
   * battery, thermal, memory, or CPU load pressure.
   */
  readonly constrained: boolean;
  /** Which pressure condition is active when `constrained` is true, else null. */
  readonly pressureReason: HostPressureReason | null;
}

export const HOST_HEADROOM_IDLE: HostHeadroomState = {
  room: false,
  reason: "unknown",
  quiet: 0,
  seq: 0,
  load: null,
  constrained: false,
  pressureReason: null,
};

export interface PulsePressure {
  readonly constrained: boolean;
  readonly reason: HostPressureReason | null;
  readonly load: number | null;
}

/**
 * Evaluates active host pressure from a single `HostLoadPulse`. Pure.
 *
 * Only reports `constrained: true` when sensing is enabled, the sensor state is
 * `fresh` or `stale_recent`, and at least one pressure threshold is breached.
 */
export function evaluatePulsePressure(pulse: HostLoadPulse | null): PulsePressure {
  const load = pulse?.load_per_core ?? null;
  if (pulse === null || !pulse.enabled) {
    return { constrained: false, reason: null, load };
  }
  if (pulse.state !== "fresh" && pulse.state !== "stale_recent") {
    return { constrained: false, reason: null, load };
  }
  if (pulse.power != null && pulse.power !== "ac") {
    return { constrained: true, reason: "battery", load };
  }
  if (pulse.thermal === "serious" || pulse.thermal === "critical") {
    return { constrained: true, reason: "thermal", load };
  }
  if ((pulse.pressure !== "normal" && pulse.pressure !== "unavailable") || pulse.compressor_thrash) {
    return { constrained: true, reason: "pressure", load };
  }
  if (load !== null && load > BUSY_LOAD) {
    return { constrained: true, reason: "busy", load };
  }
  return { constrained: false, reason: null, load };
}

/**
 * Full host-headroom evaluation with hysteresis. Pure.
 *
 * Preserves strict fail-closed semantics for `room` (missing/stale/disabled
 * sensors hold `room: false`) while surfacing `constrained` / `pressureReason`
 * for load-gated rendering features.
 */
export function evaluateHostHeadroom(
  prev: Pick<HostHeadroomState, "room" | "quiet" | "seq">,
  input: HostHeadroomInput,
): HostHeadroomState {
  const pulse = input.pulse;
  const load = pulse?.load_per_core ?? null;
  const seq = input.pulseSeq;
  const stop = (
    reason: HostHeadroomReason,
    pressureReason: HostPressureReason | null = null,
  ): HostHeadroomState => ({
    room: false,
    reason,
    quiet: 0,
    seq,
    load,
    constrained: pressureReason !== null,
    pressureReason,
  });

  if (pulse === null || input.pulseAgeMs === null || input.pulseAgeMs > PULSE_EXPIRY_MS) {
    return stop("unknown");
  }
  // Switched off by the reader: wallpaper motion stops, while load-gated
  // preferences fall back to the unconstrained default so settings stay predictable.
  if (!pulse.enabled) return stop("sensing-off");
  if (pulse.state !== "fresh" && pulse.state !== "stale_recent") return stop("unknown");

  const pressure = evaluatePulsePressure(pulse);

  if (pulse.power == null) return stop("unknown", pressure.reason);
  if (pulse.power !== "ac") return stop("battery", "battery");
  if (pulse.thermal == null) return stop("unknown", pressure.reason);
  if (pulse.thermal === "serious" || pulse.thermal === "critical") return stop("thermal", "thermal");
  if (pulse.pressure === "unavailable") return stop("unknown", pressure.reason);
  if (pulse.pressure !== "normal" || pulse.compressor_thrash) return stop("pressure", "pressure");
  if (load === null) return stop("unknown", pressure.reason);
  if (load > BUSY_LOAD) return stop("busy", "busy");
  if (prev.room) {
    return { room: true, reason: "ok", quiet: 0, seq, load, constrained: false, pressureReason: null };
  }
  if (load > QUIET_LOAD) return stop("busy");
  const quiet = seq !== prev.seq ? prev.quiet + 1 : prev.quiet;
  return quiet >= QUIET_PULSES
    ? { room: true, reason: "ok", quiet: 0, seq, load, constrained: false, pressureReason: null }
    : { room: false, reason: "settling", quiet, seq, load, constrained: false, pressureReason: null };
}

/** Short human-readable phrase for a pressure reason, shared across appearance notices. */
export function hostPressureSummary(reason: HostPressureReason, load: number | null = null): string {
  switch (reason) {
    case "battery":
      return "running on battery";
    case "thermal":
      return "the Mac is running hot";
    case "pressure":
      return "memory is under pressure";
    case "busy":
      return load === null
        ? `system load is above ${BUSY_LOAD} per core`
        : `system load is high (${load.toFixed(2)} per core)`;
  }
}

function formattedLoad(load: number | null): string {
  return load === null ? "" : load.toFixed(2);
}

/**
 * Derives a reactive headroom store from `pulseStore` that only emits when the
 * load-gating state (`constrained`, `pressureReason`, or formatted busy load)
 * changes, preventing steady-state 2 s sampler ticks from triggering appearance
 * replans.
 */
export function createHostHeadroomStore(
  pulseStore: Readable<HostLoadPulse | null> = hostLoadPulse,
): Readable<HostHeadroomState> {
  let emitted = false;
  let lastEmitted: HostHeadroomState = HOST_HEADROOM_IDLE;
  return derived<Readable<HostLoadPulse | null>, HostHeadroomState>(
    pulseStore,
    (pulse, set) => {
      const pressure = evaluatePulsePressure(pulse);
      const next: HostHeadroomState = {
        room: !pressure.constrained && pulse !== null && pulse.enabled,
        reason:
          pulse === null
            ? "unknown"
            : !pulse.enabled
              ? "sensing-off"
              : pressure.reason ?? "ok",
        quiet: 0,
        seq: 0,
        load: pressure.load,
        constrained: pressure.constrained,
        pressureReason: pressure.reason,
      };
      if (
        !emitted ||
        lastEmitted.constrained !== next.constrained ||
        lastEmitted.pressureReason !== next.pressureReason ||
        (next.pressureReason === "busy" && formattedLoad(lastEmitted.load) !== formattedLoad(next.load))
      ) {
        emitted = true;
        lastEmitted = next;
        set(next);
      }
    },
    HOST_HEADROOM_IDLE,
  );
}

/** Shared host-headroom store backed by `hostLoadPulse`. */
export const hostHeadroom: Readable<HostHeadroomState> = createHostHeadroomStore(hostLoadPulse);
