import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  extractIdentifierAt,
  extractIdentifierAtToken,
  loadFileSymbolIntelligence,
  pickIdentifierOnLine,
  resolveSymbolDefinition,
  tokenOffsetInLine,
} from "./inlineNavigation";

const mocks = vi.hoisted(() => ({
  searchSymbols: vi.fn(),
  symbolsForFile: vi.fn(),
  getNeighbors: vi.fn(),
}));

vi.mock("./client", () => ({
  searchSymbols: mocks.searchSymbols,
  symbolsForFile: mocks.symbolsForFile,
  getNeighbors: mocks.getNeighbors,
}));

beforeEach(() => {
  mocks.searchSymbols.mockReset();
  mocks.symbolsForFile.mockReset();
  mocks.getNeighbors.mockReset();
});

describe("inlineNavigation", () => {
  it("extracts identifiers at column positions and rejects keywords", () => {
    const line = "  const result = computeScore(alpha, beta);";
    expect(extractIdentifierAt(line, 18)).toEqual({
      name: "computeScore",
      startCol: 18,
      endCol: 29,
    });
    expect(extractIdentifierAt(line, 3)).toBeNull(); // keyword "const"
    expect(pickIdentifierOnLine("export function renderPanel() {", 1)).toBe("renderPanel");
  });

  it("resolves Go-to-Definition preferring exact search hits with line numbers", async () => {
    mocks.searchSymbols.mockResolvedValue({
      available: true,
      items: [
        {
          symbol_name: "buildStackPlan",
          file_path: "src/lib/stack/tree.ts",
          kind: "function",
          span_start_line: 42,
          span_end_line: 68,
          source_span: "",
          score: 100,
        },
      ],
    });
    const resolved = await resolveSymbolDefinition("/repo", "buildStackPlan", "src/App.svelte");
    expect(resolved).toEqual({
      symbolName: "buildStackPlan",
      filePath: "src/lib/stack/tree.ts",
      line: 42,
      kind: "function",
    });
  });

  it("refines a search hit with no start line using symbolsForFile start lines", async () => {
    mocks.searchSymbols.mockResolvedValue({
      available: true,
      items: [
        {
          symbol_name: "PolicyEngine",
          file_path: "src/policy.ts",
          kind: "class",
          span_start_line: 0,
          span_end_line: 0,
          source_span: "",
          score: 100,
        },
      ],
    });
    mocks.symbolsForFile.mockResolvedValue({
      available: true,
      head_matches: true,
      items: [
        {
          symbol_name: "PolicyEngine",
          qualified_name: "PolicyEngine",
          kind: "class",
          span_start_line: 19,
          span_end_line: 88,
        },
      ],
    });

    const resolved = await resolveSymbolDefinition("/repo", "PolicyEngine", "src/other.ts");
    expect(resolved).toEqual({
      symbolName: "PolicyEngine",
      filePath: "src/policy.ts",
      line: 19,
      kind: "class",
    });
  });

  it("loads file symbol outline and caller/callee neighbor counts", async () => {
    mocks.symbolsForFile.mockResolvedValue({
      available: true,
      head_matches: true,
      items: [
        {
          symbol_name: "runAudit",
          qualified_name: "audit::runAudit",
          kind: "function",
          span_start_line: 12,
          span_end_line: 30,
        },
      ],
    });
    mocks.getNeighbors.mockResolvedValue([
      {
        target: "audit::runAudit",
        callers: {
          available: true,
          total: 4,
          shown: 1,
          truncated: false,
          items: [
            {
              source_file: "src/main.ts",
              target_file: "src/audit.ts",
              source_symbol: "main",
              target_symbol: "runAudit",
              confidence: 0.95,
            },
          ],
          source_freshness: { fresh: true },
        },
        callees: {
          available: true,
          total: 2,
          shown: 0,
          truncated: false,
          walk_incomplete: "capped",
          items: [],
          source_freshness: { fresh: true },
        },
      },
    ]);

    const intel = await loadFileSymbolIntelligence("/repo", "src/audit.ts", "abc123");
    expect(intel.available).toBe(true);
    expect(intel.entries).toHaveLength(1);
    expect(intel.byStartLine.get(12)?.callerCount).toBe(4);
    expect(intel.byStartLine.get(12)?.calleeCount).toBe(2);
    expect(intel.byStartLine.get(12)?.calleesWalkIncomplete).toBe(true);
  });

  it("forwards explicit targetRef to symbolsForFile instead of hardcoding HEAD", async () => {
    mocks.searchSymbols.mockResolvedValue({
      available: true,
      items: [
        {
          symbol_name: "PolicyEngine",
          file_path: "src/policy.ts",
          kind: "class",
          span_start_line: 0,
          span_end_line: 0,
          source_span: "",
          score: 100,
        },
      ],
    });
    mocks.symbolsForFile.mockResolvedValue({
      available: true,
      head_matches: true,
      items: [
        {
          symbol_name: "PolicyEngine",
          qualified_name: "PolicyEngine",
          kind: "class",
          span_start_line: 24,
          span_end_line: 88,
        },
      ],
    });

    const resolved = await resolveSymbolDefinition("/repo", "PolicyEngine", "src/other.ts", "commitsha999");
    expect(mocks.symbolsForFile).toHaveBeenCalledWith("/repo", "src/policy.ts", "commitsha999");
    expect(resolved?.line).toBe(24);
  });

  it("computes exact token offsets and rejects punctuation, whitespace, or keywords adjacent to identifiers", () => {
    const line = "const total = computeScore(alpha, beta);";
    const tokens = [
      { text: "const" },
      { text: " " },
      { text: "total" },
      { text: " " },
      { text: "=" },
      { text: " " },
      { text: "computeScore" },
      { text: "(" },
      { text: "alpha" },
      { text: "," },
      { text: " " },
      { text: "beta" },
      { text: ")" },
      { text: ";" },
    ];
    expect(tokenOffsetInLine(tokens, 0)).toBe(0);
    expect(tokenOffsetInLine(tokens, 2)).toBe(6);
    expect(tokenOffsetInLine(tokens, 6)).toBe(14);
    expect(tokenOffsetInLine(tokens, 7)).toBe(26);

    // Exact identifier clicks resolve the clicked identifier.
    expect(extractIdentifierAtToken(line, tokenOffsetInLine(tokens, 2))?.name).toBe("total");
    expect(extractIdentifierAtToken(line, tokenOffsetInLine(tokens, 6))?.name).toBe("computeScore");
    expect(extractIdentifierAtToken(line, tokenOffsetInLine(tokens, 8))?.name).toBe("alpha");

    // Clicking keyword, whitespace, or punctuation adjacent to an identifier returns null.
    expect(extractIdentifierAtToken(line, tokenOffsetInLine(tokens, 0))).toBeNull(); // "const"
    expect(extractIdentifierAtToken(line, tokenOffsetInLine(tokens, 3))).toBeNull(); // " " after "total"
    expect(extractIdentifierAtToken(line, tokenOffsetInLine(tokens, 7))).toBeNull(); // "(" after "computeScore"
    expect(extractIdentifierAtToken(line, tokenOffsetInLine(tokens, 9))).toBeNull(); // "," after "alpha"
  });
});
