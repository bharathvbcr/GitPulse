import { COMPACT_BUDGETS } from "../resourceBudgets";

/**
 * Lightweight registration seam between eager budget/idle wiring
 * (`resourceBudgetWiring.ts`, `idleShedderWiring.ts`) and the lazy terminal
 * WebGL pool (`gpuRenderer.ts`).
 *
 * Without this seam, importing `gpuSlots`/`gpuPolicy` directly pulls the
 * entire 34 KB `gpuRenderer.ts` module into the startup bundle even in
 * sessions that never open a terminal. Budgets written before `gpuRenderer`
 * loads are buffered here and applied immediately when `gpuRenderer` registers.
 */
export interface GpuBudgetSlotsTarget {
  setCap(cap: number): void;
  releaseIdle?: () => number;
  setSuspended?: (suspended: boolean) => void;
}

export interface GpuBudgetPolicyTarget {
  hideGraceMs: number;
}

export interface GpuBudgetTarget {
  slots: GpuBudgetSlotsTarget;
  policy: GpuBudgetPolicyTarget;
}

let registered: GpuBudgetTarget | null = null;
let pendingCap: number | null = null;
let pendingHideGraceMs: number | null = null;
let pendingSuspended: boolean | null = null;

/** Called once by `gpuRenderer.ts` on module load to attach the live pool. */
export function registerGpuBudgetTarget(target: GpuBudgetTarget): void {
  registered = target;
  if (pendingCap !== null) target.slots.setCap(pendingCap);
  if (pendingHideGraceMs !== null) target.policy.hideGraceMs = pendingHideGraceMs;
  if (pendingSuspended !== null) target.slots.setSuspended?.(pendingSuspended);
}

/** Proxy for the terminal GPU slot pool; safe to call before `gpuRenderer` loads. */
export const gpuBudgetSlots: GpuBudgetSlotsTarget = {
  setCap(cap: number) {
    pendingCap = cap;
    registered?.slots.setCap(cap);
  },
  releaseIdle(): number {
    return registered?.slots.releaseIdle?.() ?? 0;
  },
  setSuspended(suspended: boolean) {
    pendingSuspended = suspended;
    registered?.slots.setSuspended?.(suspended);
  },
};

/** Proxy for the terminal GPU hide-grace policy; safe before `gpuRenderer` loads. */
export const gpuBudgetPolicy: GpuBudgetPolicyTarget = {
  get hideGraceMs(): number {
    return registered ? registered.policy.hideGraceMs : (pendingHideGraceMs ?? COMPACT_BUDGETS.gpu_hide_grace_ms);
  },
  set hideGraceMs(value: number) {
    pendingHideGraceMs = value;
    if (registered) registered.policy.hideGraceMs = value;
  },
};
