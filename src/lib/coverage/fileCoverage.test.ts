import { describe, it, expect } from "vitest";
import { buildBranchMap, buildHitMap, hitBadgeClass, isPartialBranch, parseFileCoverage } from "./fileCoverage";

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
      "w-8 px-1 text-right text-micro tabular-nums shrink-0 text-transparent"
    );
  });

  it("styles hit lines emerald", () => {
    expect(hitBadgeClass(1)).toBe(
      "w-8 px-1 text-right text-micro tabular-nums shrink-0 text-ok"
    );
  });

  it("styles missed lines red", () => {
    expect(hitBadgeClass(0)).toBe(
      "w-8 px-1 text-right text-micro tabular-nums shrink-0 text-danger"
    );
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

  it("builds per-line branch maps and detects partial branches", () => {
    const branches = buildBranchMap([
      { line_no: 1, hits: 2, branches_found: 2, branches_hit: 1 },
      { line_no: 2, hits: 3, branches_found: 2, branches_hit: 2 },
      { line_no: 3, hits: 1 },
      { line_no: 4, hits: 0, branches_found: 0, branches_hit: 0 },
    ]);
    expect(branches.size).toBe(2);
    expect(branches.get(1)).toEqual({ found: 2, hit: 1 });
    expect(branches.get(2)).toEqual({ found: 2, hit: 2 });
    expect(isPartialBranch(branches.get(1))).toBe(true);
    expect(isPartialBranch(branches.get(2))).toBe(false);
    expect(isPartialBranch(undefined)).toBe(false);
  });
});
