// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { COMPACT_BUDGETS } from "../resourceBudgets";
import {
  gpuBudgetTarget,
  registerGpuBudgetTarget,
  resetGpuBudgetRegistryForTests,
} from "./gpuBudgetRegistry";

describe("gpuBudgetRegistry", () => {
  beforeEach(() => {
    resetGpuBudgetRegistryForTests();
  });

  it("buffers cap, hide grace, and suspended state before gpuRenderer loads and syncs on register", () => {
    expect(gpuBudgetTarget.policy.hideGraceMs).toBe(COMPACT_BUDGETS.gpu_hide_grace_ms);
    expect(gpuBudgetTarget.slots.releaseIdle?.()).toBe(0);

    gpuBudgetTarget.slots.setCap(8);
    gpuBudgetTarget.policy.hideGraceMs = 300_000;
    gpuBudgetTarget.slots.setSuspended?.(true);

    const policy = { hideGraceMs: COMPACT_BUDGETS.gpu_hide_grace_ms };
    const slots = {
      setCap: vi.fn(),
      releaseIdle: vi.fn(() => 3),
      setSuspended: vi.fn(),
    };

    registerGpuBudgetTarget({ policy, slots });

    expect(slots.setCap).toHaveBeenCalledWith(8);
    expect(policy.hideGraceMs).toBe(300_000);
    expect(slots.setSuspended).toHaveBeenCalledWith(true);
    expect(gpuBudgetTarget.slots.releaseIdle?.()).toBe(3);
  });

  it("forwards updates synchronously once a target is registered", () => {
    const policy = { hideGraceMs: COMPACT_BUDGETS.gpu_hide_grace_ms };
    const slots = {
      setCap: vi.fn(),
      releaseIdle: vi.fn(() => 1),
      setSuspended: vi.fn(),
    };

    registerGpuBudgetTarget({ policy, slots });
    slots.setCap.mockClear();
    slots.setSuspended.mockClear();

    gpuBudgetTarget.slots.setCap(4);
    gpuBudgetTarget.policy.hideGraceMs = 0;
    gpuBudgetTarget.slots.setSuspended?.(false);

    expect(slots.setCap).toHaveBeenCalledWith(4);
    expect(policy.hideGraceMs).toBe(0);
    expect(gpuBudgetTarget.policy.hideGraceMs).toBe(0);
    expect(slots.setSuspended).toHaveBeenCalledWith(false);
  });
});
