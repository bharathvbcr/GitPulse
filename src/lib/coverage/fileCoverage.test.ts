import { describe, it, expect } from "vitest";
import { buildHitMap, formatHitCount, hitBadgeClass, parseFileCoverage } from "./fileCoverage";

describe("coverage file helpers", () => {
  it("maps covered lines onto line numbers", () => {
    const hits = buildHitMap([
      { line_no: 3, hits: 2 },
      { line_no: 7, hits: 0 },
    ]);
    expect(hits.get(3)).toBe(2);
    expect(hits.get(7)).toBe(0);
    expect(hits.size).toBe(2);
  });

  it("returns an empty map for empty line lists", () => {
    const hits = buildHitMap([]);
    expect(hits.size).toBe(0);
  });

  it("lets later duplicate lines win", () => {
    const hits = buildHitMap([
      { line_no: 1, hits: 1 },
      { line_no: 1, hits: 5 },
    ]);
    expect(hits.get(1)).toBe(5);
    expect(hits.size).toBe(1);
  });

  it("styles unknown lines transparent", () => {
    expect(hitBadgeClass(undefined)).toBe(
      "w-8 px-1 text-right text-micro tabular-nums shrink-0 overflow-hidden text-transparent"
    );
  });

  it("styles hit lines emerald", () => {
    expect(hitBadgeClass(1)).toBe(
      "w-8 px-1 text-right text-micro tabular-nums shrink-0 overflow-hidden text-ok"
    );
  });

  it("styles missed lines red", () => {
    expect(hitBadgeClass(0)).toBe(
      "w-8 px-1 text-right text-micro tabular-nums shrink-0 overflow-hidden text-danger"
    );
  });

  it("formats zero and sub-thousand hit counts verbatim", () => {
    expect(formatHitCount(0)).toBe("0");
    expect(formatHitCount(1)).toBe("1");
    expect(formatHitCount(42)).toBe("42");
    expect(formatHitCount(999)).toBe("999");
  });

  it("formats four-digit and larger hit counts compactly", () => {
    expect(formatHitCount(1_000)).toBe("1k");
    expect(formatHitCount(1_234)).toBe("1k");
    expect(formatHitCount(999_999)).toBe("999k");
    expect(formatHitCount(1_000_000)).toBe("1M");
    expect(formatHitCount(2_500_000_000)).toBe("2B");
  });

  it("caps saturated u64::MAX and unsafe integer counts cleanly", () => {
    expect(formatHitCount(1_000_000_000_000)).toBe("1T+");
    expect(formatHitCount(Number.MAX_SAFE_INTEGER)).toBe("1T+");
    expect(formatHitCount(18446744073709551615)).toBe("1T+");
    expect(formatHitCount(-1)).toBe("0");
    expect(formatHitCount(Number.NaN)).toBe("0");
    expect(formatHitCount(Number.POSITIVE_INFINITY)).toBe("0");
  });

  it("renders muted italic badges for stale gutter lines", () => {
    expect(hitBadgeClass(3, true)).toBe(
      "w-8 px-1 text-right text-micro tabular-nums shrink-0 overflow-hidden text-ok/60 italic"
    );
    expect(hitBadgeClass(0, true)).toBe(
      "w-8 px-1 text-right text-micro tabular-nums shrink-0 overflow-hidden text-danger/60 italic"
    );
    expect(hitBadgeClass(undefined, true)).toBe(
      "w-8 px-1 text-right text-micro tabular-nums shrink-0 overflow-hidden text-transparent"
    );
  });

  it("accepts optional boolean stale flag and rejects non-boolean stale values", () => {
    const base = {
      path: "src/a.ts",
      language: "TypeScript",
      color_hex: "#3178c6",
      lines: [{ line_no: 1, hits: 2 }],
      totals: { lines_found: 1, lines_hit: 1, percentage: 100 },
      truncated: false,
      lines_truncated: false,
    };
    expect(parseFileCoverage({ ...base, stale: true }).stale).toBe(true);
    expect(parseFileCoverage(base).stale).toBeUndefined();
    expect(() => parseFileCoverage({ ...base, stale: "yes" })).toThrow(/invalid stale flag/);
  });

  it("rejects a null or item-less file-coverage payload", () => {
    expect(() => parseFileCoverage(null)).toThrow(/no line map/);
    expect(() => parseFileCoverage({ path: "src/a.ts" })).toThrow(/no line map/);
  });

  it("rejects a line map that omitted file identity or totals", () => {
    const lines: unknown[] = [];
    const truncated = { truncated: false, lines_truncated: false };

    expect(() =>
      parseFileCoverage({ path: "src/a.ts", language: "TypeScript", lines, ...truncated }),
    ).toThrow(/omitted file identity|omitted totals/);
    expect(() =>
      parseFileCoverage({
        path: "src/a.ts",
        language: "TypeScript",
        color_hex: "#3178c6",
        lines,
        ...truncated,
      }),
    ).toThrow(/omitted totals/);
  });

  it("fetches file coverage via invoke", async () => {
    const origWindow = (globalThis as Record<string, unknown>).window;
    (globalThis as Record<string, unknown>).window = {
      __TAURI_INTERNALS__: {
        invoke: async () => ({
          path: "src/file.ts",
          language: "TypeScript",
          color_hex: "#3178c6",
          lines: [],
          totals: { lines_found: 0, lines_hit: 0, percentage: 0 },
          truncated: false,
          lines_truncated: false,
        }),
      },
    };
    try {
      const { fetchFileCoverage } = await import("./fileCoverage");
      const result = await fetchFileCoverage("/repo", "src/file.ts");
      expect(result.path).toBe("src/file.ts");
    } finally {
      if (origWindow !== undefined) {
        (globalThis as Record<string, unknown>).window = origWindow;
      } else {
        delete (globalThis as Record<string, unknown>).window;
      }
    }
  });
});
