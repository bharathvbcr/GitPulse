/**
 * Lightweight startup bridge for the terminal WebGL slot pool and policy.
 *
 * `idleShedderWiring.ts` and `resourceBudgetWiring.ts` run at startup, while
 * `gpuRenderer.ts` (34 KB) is only needed once a terminal mounts. Until
 * `gpuRenderer.ts` registers its live `{ policy, slots }`, mutations are
 * buffered on this tiny facade and replayed immediately on registration.
 */
import type { GpuPolicy, GpuSlots } from "./gpuRenderer";

export interface GpuRuntimeTarget {
  readonly policy: Pick<GpuPolicy, "hideGraceMs">;
  readonly slots: Pick<GpuSlots, "setCap" | "releaseIdle" | "setSuspended">;
}

let registered: GpuRuntimeTarget | null = null;
let pendingHideGraceMs: number | null = null;
let pendingCap: number | null = null;
let pendingSuspended: boolean | null = null;

/** Called by `src/lib/terminal/gpuRenderer.ts` when the terminal chunk loads. */
export function registerGpuRuntime(target: GpuRuntimeTarget): void {
  registered = target;
  if (pendingHideGraceMs !== null) target.policy.hideGraceMs = pendingHideGraceMs;
  if (pendingCap !== null) target.slots.setCap(pendingCap);
  if (pendingSuspended !== null) target.slots.setSuspended?.(pendingSuspended);
}

/** Policy facade safe to mutate before `gpuRenderer.ts` loads. */
export const gpuPolicyBridge: { hideGraceMs: number } = {
  get hideGraceMs(): number {
    return registered ? registered.policy.hideGraceMs : (pendingHideGraceMs ?? 30_000);
  },
  set hideGraceMs(value: number) {
    pendingHideGraceMs = value;
    if (registered) registered.policy.hideGraceMs = value;
  },
};

/** Slot-pool facade safe to call before `gpuRenderer.ts` loads. */
export const gpuSlotsBridge = {
  setCap(cap: number): void {
    pendingCap = cap;
    registered?.slots.setCap(cap);
  },
  releaseIdle(): number {
    return registered?.slots.releaseIdle?.() ?? 0;
  },
  setSuspended(suspended: boolean): void {
    pendingSuspended = suspended;
    registered?.slots.setSuspended?.(suspended);
  },
};
