// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { formatUsage, wantsHelp } from "./usage.mjs";

describe("shared usage printer", () => {
  it("detects an explicit help request anywhere in argv", () => {
    expect(wantsHelp(["--help"])).toBe(true);
    expect(wantsHelp(["--tag", "v1", "-h"])).toBe(true);
    expect(wantsHelp(["--tag", "v1"])).toBe(false);
    expect(wantsHelp([])).toBe(false);
  });

  it("aligns descriptions into one column regardless of flag length", () => {
    const text = formatUsage({
      name: "demo",
      summary: "Demo checker.",
      flags: [
        { flag: "--a", description: "short" },
        { flag: "--a-much-longer-flag", description: "long" },
      ],
    });
    // the description column, not the start of the padding gap
    const columns = text
      .split("\n")
      .filter((line) => line.startsWith("  --"))
      .map((line) => line.search(/\S+$/));
    expect(columns).toHaveLength(2);
    expect(new Set(columns).size).toBe(1);
  });

  it("lists environment variables, aligned, only when there are any", () => {
    const base = { name: "demo", summary: "Demo.", flags: [{ flag: "--x", description: "x" }] };
    expect(formatUsage(base)).not.toContain("Environment:");
    const text = formatUsage({
      ...base,
      environment: [
        { flag: "DEMO_KEEP", description: "keep" },
        { flag: "DEMO_A_MUCH_LONGER_NAME", description: "long" },
      ],
    });
    expect(text).toContain("Environment:");
    const columns = text
      .split("\n")
      .filter((line) => line.startsWith("  DEMO_"))
      .map((line) => line.search(/\S+$/));
    expect(columns).toHaveLength(2);
    expect(new Set(columns).size).toBe(1);
  });

  it("includes the exit-code contract when given", () => {
    const text = formatUsage({
      name: "demo",
      summary: "Demo.",
      flags: [{ flag: "--x", description: "x" }],
      exits: "0 ok · 1 violated · 2 internal error",
    });
    expect(text).toContain("Exit codes: 0 ok · 1 violated · 2 internal error");
  });
});
