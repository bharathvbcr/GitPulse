import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  extractIdentifierAt,
  extractIdentifierAtCaret,
  extractIdentifierFromPointerEvent,
  loadFileSymbolIntelligence,
  pickIdentifierOnLine,
  resolveSymbolDefinition,
  resolveSymbolDefinitionDetailed,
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

  it("extracts the exact clicked identifier from pointer coordinates and ignores punctuation/keywords", () => {
    const lineText = "const result = computeScore(alpha, beta);";
    const textNode = { nodeType: 3, textContent: lineText } as unknown as Node;
    const spanEl = {
      contains: (node: Node) => node === textNode,
    } as unknown as HTMLElement;

    // Clicking on the second identifier (`beta`, indices 35..38) via caretPositionFromPoint.
    const docWithCaretPos = {
      caretPositionFromPoint: () => ({ offsetNode: textNode, offset: 36 }),
    };
    expect(
      extractIdentifierFromPointerEvent(
        { clientX: 240, clientY: 10, target: spanEl, currentTarget: spanEl },
        docWithCaretPos,
      ),
    ).toEqual({ name: "beta", startCol: 36, endCol: 39 });

    // Clicking on punctuation `,` (index 33, right after `alpha`) returns null instead of falling back.
    const docOnComma = {
      caretPositionFromPoint: () => ({ offsetNode: textNode, offset: 33 }),
    };
    expect(
      extractIdentifierFromPointerEvent(
        { clientX: 210, clientY: 10, target: spanEl, currentTarget: spanEl },
        docOnComma,
      ),
    ).toBeNull();

    // Clicking on keyword `const` (index 2) returns null.
    const docOnKeyword = {
      caretPositionFromPoint: () => ({ offsetNode: textNode, offset: 2 }),
    };
    expect(
      extractIdentifierFromPointerEvent(
        { clientX: 12, clientY: 10, target: spanEl, currentTarget: spanEl },
        docOnKeyword,
      ),
    ).toBeNull();

    // Falls back to caretRangeFromPoint when caretPositionFromPoint is unavailable.
    const docWithCaretRange = {
      caretRangeFromPoint: () =>
        ({ startContainer: textNode, startOffset: 17 }) as unknown as Range,
    };
    expect(
      extractIdentifierFromPointerEvent(
        { clientX: 120, clientY: 10, target: spanEl, currentTarget: spanEl },
        docWithCaretRange,
      ),
    ).toEqual({ name: "computeScore", startCol: 16, endCol: 27 });

    expect(extractIdentifierAtCaret(lineText, 13)).toBeNull(); // space before `=`
    expect(extractIdentifierAtCaret(lineText, 35)?.name).toBe("beta");
  });

  it("returns structured resolved, unavailable, and not_found results with freshness and source_span", async () => {
    mocks.searchSymbols.mockResolvedValueOnce({
      available: true,
      source_freshness: { fresh: false, reason: "DevMap index is behind working tree" },
      items: [
        {
          symbol_name: "resolveSymbolDefinition",
          file_path: "src/lib/codeintel/inlineNavigation.ts",
          kind: "function",
          span_start_line: 167,
          span_end_line: 198,
          source_span: "export async function resolveSymbolDefinition() {}",
          source_unavailable_reason: null,
          source_span_omitted_bytes: 0,
          score: 100,
        },
      ],
    });
    const resolved = await resolveSymbolDefinitionDetailed(
      "/repo",
      "resolveSymbolDefinition",
      "src/lib/components/DiffViewer.svelte",
    );
    expect(resolved).toEqual({
      status: "resolved",
      symbolName: "resolveSymbolDefinition",
      filePath: "src/lib/codeintel/inlineNavigation.ts",
      line: 167,
      endLine: 198,
      kind: "function",
      sourceSpan: "export async function resolveSymbolDefinition() {}",
      sourceUnavailableReason: null,
      sourceSpanOmittedBytes: 0,
      sourceFreshness: { fresh: false, reason: "DevMap index is behind working tree" },
    });

    mocks.searchSymbols.mockResolvedValueOnce({
      available: false,
      reason: "DevMap index not built for this repository",
      source_freshness: { fresh: null, reason: "missing index" },
      items: [],
    });
    const unavailable = await resolveSymbolDefinitionDetailed("/repo", "foo");
    expect(unavailable).toEqual({
      status: "unavailable",
      symbolName: "foo",
      reason: "DevMap index not built for this repository",
      sourceFreshness: { fresh: null, reason: "missing index" },
    });

    mocks.searchSymbols.mockResolvedValueOnce({
      available: true,
      source_freshness: { fresh: true },
      items: [],
    });
    const notFound = await resolveSymbolDefinitionDetailed("/repo", "missingSymbol");
    expect(notFound).toEqual({
      status: "not_found",
      symbolName: "missingSymbol",
      sourceFreshness: { fresh: true },
    });
  });
});
