// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, test } from "vitest";
import { runBaselineBoot, runPostFixBoot } from "./__tests__/startupHarness";

describe("startup boot sequence (4-tab fixture)", () => {
  test("compares baseline eager 4-tab restore vs post-fix active-tab-only boot", async ({
    bench,
  }) => {
    await bench.compare(
      bench(
        "baseline: eager 4-tab restore + mount probes before main ready",
        async () => {
          await runBaselineBoot(0);
        },
      ),
      bench(
        "post-fix: active-tab-only restore before main ready",
        async () => {
          await runPostFixBoot(0);
        },
      ),
      { iterations: 15, warmupIterations: 3 },
    );
  });
});
