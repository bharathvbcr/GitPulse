import { describe, expect, it } from "vitest";
import { ARMS, against, armEnv, order, summarize } from "./bench-compiler-cache.mjs";

describe("compiler cache benchmark", () => {
  it("puts every arm in every position", () => {
    for (let position = 0; position < ARMS.length; position += 1) {
      expect(new Set([0, 1, 2].map((round) => order(round)[position]))).toEqual(new Set(ARMS));
    }
  });

  it("gives the baseline plain cargo and the cached arm what a terminal gets", () => {
    const base = { RUSTC_WRAPPER: "sccache", CARGO_INCREMENTAL: "0", PATH: "/bin" };
    const context = { wrapper: "/w/waylode-rustc", cacheDir: "/c", base };
    expect(armEnv("plain", context)).toEqual({ PATH: "/bin" });
    expect(armEnv("plain-noinc", context)).toEqual({ PATH: "/bin", CARGO_INCREMENTAL: "0" });
    expect(armEnv("cached", context)).toEqual({ PATH: "/bin", RUSTC_WRAPPER: "/w/waylode-rustc", WAYLODE_BUILD_CACHE_DIR: "/c" });
  });

  it("counts a difference only past the spread", () => {
    const results = {
      cold: { plain: summarize([100, 101, 102]), cached: summarize([102, 103, 102]) },
      warm: { plain: summarize([100, 101, 102]), cached: summarize([40, 41, 42]) },
      edit: { plain: summarize([5, 5.2, 5.1]), cached: summarize([9, 9.1, 9.2]) },
    };
    const reasons = against(results, { warmHits: 10, failures: [] });
    expect(reasons).toHaveLength(1);
    expect(reasons[0]).toMatch(/^edit: the cache is 4\.0 s slower/);
    expect(against({ warm: results.cold }, { warmHits: 0, failures: [{ arm: "cached" }] })).toHaveLength(3);
  });
});
