// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Lightweight state registry decoupling eager boot wiring (`resourceBudgetWiring.ts`
 * and `idleShedderWiring.ts`) from `gpuRenderer.ts` so the WebGL terminal renderer
 * stays inside the lazy `TerminalPanel` chunk.
 *
 * Before `gpuRenderer.ts` loads, budget updates and idle-shedder state changes are
 * recorded here; once `gpuRenderer.ts` registers its live `gpuPolicy` and `gpuSlots`,
 * the buffered state is applied immediately and all subsequent updates forward
 * synchronously.
 */
import { COMPACT_BUDGETS } from "../resourceBudgets";

export interface GpuBudgetTarget {
  policy: { hideGraceMs: number };
  slots: {
    setCap(cap: number): void;
    releaseIdle?(): number;
    setSuspended?(suspended: boolean): void;
  };
}

let registered: GpuBudgetTarget | null = null;
let desiredCap = COMPACT_BUDGETS.gpu_contexts;
let desiredHideGraceMs = COMPACT_BUDGETS.gpu_hide_grace_ms;
let desiredSuspended = false;

export function registerGpuBudgetTarget(target: GpuBudgetTarget): void {
  registered = target;
  target.slots.setCap(desiredCap);
  target.policy.hideGraceMs = desiredHideGraceMs;
  if (desiredSuspended) {
    target.slots.setSuspended?.(true);
  }
}

export const gpuBudgetTarget: GpuBudgetTarget = {
  policy: {
    get hideGraceMs(): number {
      return registered ? registered.policy.hideGraceMs : desiredHideGraceMs;
    },
    set hideGraceMs(value: number) {
      desiredHideGraceMs = value;
      if (registered) registered.policy.hideGraceMs = value;
    },
  },
  slots: {
    setCap(cap: number): void {
      desiredCap = cap;
      registered?.slots.setCap(cap);
    },
    releaseIdle(): number {
      return registered?.slots.releaseIdle?.() ?? 0;
    },
    setSuspended(suspended: boolean): void {
      desiredSuspended = suspended;
      registered?.slots.setSuspended?.(suspended);
    },
  },
};

/** Test seam: clears any registered target and restores compact defaults. */
export function resetGpuBudgetRegistryForTests(): void {
  registered = null;
  desiredCap = COMPACT_BUDGETS.gpu_contexts;
  desiredHideGraceMs = COMPACT_BUDGETS.gpu_hide_grace_ms;
  desiredSuspended = false;
}
