import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  extractIdentifierAt,
  loadFileSymbolIntelligence,
  pickIdentifierOnLine,
  resolveSymbolDefinition,
  resolveSymbolDefinitionWithStatus,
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

  it("reports unavailable when DevMap search index is not available", async () => {
    mocks.searchSymbols.mockResolvedValue({
      available: false,
      items: [],
    });
    const outcome = await resolveSymbolDefinitionWithStatus("/repo", "buildStackPlan", "src/App.svelte");
    expect(outcome).toEqual({
      status: "unavailable",
      reason: "DevMap index is not built for this repository.",
    });
  });

  it("reports stale when searchSymbols reports stale source_freshness", async () => {
    mocks.searchSymbols.mockResolvedValue({
      available: true,
      source_freshness: { fresh: false, reason: "index behind HEAD" },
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
    const outcome = await resolveSymbolDefinitionWithStatus("/repo", "buildStackPlan", "src/App.svelte", {
      headOid: "deadbeef",
    });
    expect(outcome.status).toBe("found");
    if (outcome.status === "found") {
      expect(outcome.definition.line).toBe(42);
      expect(outcome.stale).toBe(true);
      expect(outcome.staleReason).toContain("index behind HEAD");
    }
  });

  it("reports stale when head_matches is false for headOid, and discloses local index for remote commits", async () => {
    mocks.searchSymbols.mockResolvedValue({
      available: true,
      source_freshness: { fresh: true },
      items: [
        {
          symbol_name: "renderDiff",
          file_path: "src/diff.ts",
          kind: "function",
          span_start_line: 14,
          span_end_line: 30,
          source_span: "",
          score: 100,
        },
      ],
    });
    mocks.symbolsForFile.mockResolvedValue({
      available: true,
      head_matches: false,
      items: [
        {
          symbol_name: "renderDiff",
          qualified_name: "renderDiff",
          kind: "function",
          span_start_line: 14,
          span_end_line: 30,
        },
      ],
    });

    const staleOutcome = await resolveSymbolDefinitionWithStatus("/repo", "renderDiff", "src/diff.ts", {
      headOid: "pr-head-sha",
      isRemote: true,
    });
    expect(staleOutcome.status).toBe("found");
    if (staleOutcome.status === "found") {
      expect(staleOutcome.stale).toBe(true);
      expect(staleOutcome.headMatches).toBe(false);
      expect(staleOutcome.usedLocalIndexForRemote).toBe(true);
    }

    mocks.symbolsForFile.mockResolvedValue({
      available: true,
      head_matches: true,
      items: [
        {
          symbol_name: "renderDiff",
          qualified_name: "renderDiff",
          kind: "function",
          span_start_line: 14,
          span_end_line: 30,
        },
      ],
    });

    const freshRemoteOutcome = await resolveSymbolDefinitionWithStatus("/repo", "renderDiff", "src/diff.ts", {
      headOid: "pr-head-sha",
      isRemote: true,
    });
    expect(freshRemoteOutcome.status).toBe("found");
    if (freshRemoteOutcome.status === "found") {
      expect(freshRemoteOutcome.stale).toBe(false);
      expect(freshRemoteOutcome.headMatches).toBe(true);
      expect(freshRemoteOutcome.usedLocalIndexForRemote).toBe(true);
    }
  });
});
