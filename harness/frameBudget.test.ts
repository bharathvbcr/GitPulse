// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { stressFrameBudget } from "./frameBudget";

describe("devmap stress frame budget", () => {
  it("holds a page to the 500 ms claim unless the gate says it renders in software", () => {
    for (const search of ["", "?check=1&report=/__gp_result/x", "?render=gpu", "?render=Software", "?software=1"]) {
      expect(stressFrameBudget(search), search).toEqual({ ms: 500, label: "500 ms" });
    }
  });

  it("gives a software-rendered page its own budget and names it on the row", () => {
    const budget = stressFrameBudget("?check=1&report=/__gp_result/x&render=software");
    expect(budget.ms).toBe(1000);
    expect(budget.label).toContain("software rendering");
  });
});
