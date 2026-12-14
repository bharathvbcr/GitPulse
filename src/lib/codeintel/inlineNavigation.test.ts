import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  SYMBOL_HOVER_DELAY_MS,
  createSymbolHoverController,
  extractIdentifierAt,
  loadFileSymbolIntelligence,
  pickIdentifierOnLine,
  resolveSymbolDefinition,
} from "./inlineNavigation";

const mocks = vi.hoisted(() => ({
  searchSymbols: vi.fn(),
  symbolsForFile: vi.fn(),
  getNeighbors: vi.fn(),
  getSymbolPreview: vi.fn(),
  cancelCodeintelQuery: vi.fn(),
  newCodeintelCancelToken: vi.fn(),
}));

vi.mock("./client", () => ({
  searchSymbols: mocks.searchSymbols,
  symbolsForFile: mocks.symbolsForFile,
  getNeighbors: mocks.getNeighbors,
  getSymbolPreview: mocks.getSymbolPreview,
  cancelCodeintelQuery: mocks.cancelCodeintelQuery,
  newCodeintelCancelToken: mocks.newCodeintelCancelToken,
}));

beforeEach(() => {
  mocks.searchSymbols.mockReset();
  mocks.symbolsForFile.mockReset();
  mocks.getNeighbors.mockReset();
  mocks.getSymbolPreview.mockReset();
  mocks.cancelCodeintelQuery.mockReset();
  mocks.newCodeintelCancelToken.mockReset();
  let seq = 0;
  mocks.newCodeintelCancelToken.mockImplementation(() => `tok-${++seq}`);
  mocks.cancelCodeintelQuery.mockResolvedValue(true);
});

afterEach(() => {
  vi.useRealTimers();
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

  it("forwards targetRef into searchSymbols and symbolsForFile during Go-to-Definition", async () => {
    mocks.searchSymbols.mockResolvedValue({
      available: true,
      head_matches: false,
      generation_head_sha: "oldsha",
      items: [
        {
          symbol_name: "renderDiff",
          file_path: "src/diff.ts",
          kind: "function",
          span_start_line: 0,
          span_end_line: 0,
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
          span_start_line: 77,
          span_end_line: 90,
        },
      ],
    });

    const resolved = await resolveSymbolDefinition("/repo", "renderDiff", "src/caller.ts", "deadbeef");
    expect(mocks.searchSymbols).toHaveBeenCalledWith("/repo", "renderDiff", undefined, "deadbeef");
    expect(mocks.symbolsForFile).toHaveBeenCalledWith("/repo", "src/diff.ts", "deadbeef");
    expect(resolved).toEqual({
      symbolName: "renderDiff",
      filePath: "src/diff.ts",
      line: 77,
      kind: "function",
    });
  });

  it("enforces a 250 ms hover dwell delay, caches previews, and cancels superseded queries", async () => {
    vi.useFakeTimers();
    const ctrl = createSymbolHoverController();

    let resolveFirst!: (value: unknown) => void;
    mocks.getSymbolPreview.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveFirst = resolve;
        }),
    );

    ctrl.show({
      repoPath: "/repo",
      symbolName: "alpha",
      currentFilePath: "src/a.ts",
      targetRef: "abc123",
    });

    // Before the 250 ms dwell expires, no IPC call is issued.
    await vi.advanceTimersByTimeAsync(SYMBOL_HOVER_DELAY_MS - 10);
    expect(mocks.getSymbolPreview).not.toHaveBeenCalled();

    // Once dwell expires, preview is requested with a cancel token.
    await vi.advanceTimersByTimeAsync(20);
    expect(mocks.getSymbolPreview).toHaveBeenCalledTimes(1);
    expect(mocks.getSymbolPreview).toHaveBeenCalledWith("/repo", "alpha", {
      currentFilePath: "src/a.ts",
      headSha: "abc123",
      cancelToken: "tok-1",
    });

    // Superseding with a second hover cancels the in-flight query.
    mocks.getSymbolPreview.mockResolvedValueOnce({
      available: true,
      found: true,
      reason: null,
      symbol_name: "beta",
      qualified_name: "beta",
      file_path: "src/b.ts",
      kind: "function",
      span_start_line: 10,
      span_end_line: 14,
      snippet: "export function beta() {}",
      snippet_start_line: 10,
      snippet_truncated: false,
      caller_count: 3,
      callee_count: 1,
      callers_walk_incomplete: false,
      callees_walk_incomplete: false,
      head_matches: true,
      requested_head_sha: "abc123",
      generation_head_sha: "abc123",
    });

    ctrl.show({
      repoPath: "/repo",
      symbolName: "beta",
      currentFilePath: "src/a.ts",
      targetRef: "abc123",
    });
    expect(mocks.cancelCodeintelQuery).toHaveBeenCalledWith("tok-1");

    // Late resolution from the superseded query must be ignored.
    resolveFirst({
      available: true,
      found: true,
      symbol_name: "alpha",
      qualified_name: "alpha",
      file_path: "src/a.ts",
      kind: "function",
      span_start_line: 1,
      span_end_line: 2,
      snippet: "function alpha() {}",
      snippet_start_line: 1,
      snippet_truncated: false,
      caller_count: 0,
      callee_count: 0,
      callers_walk_incomplete: false,
      callees_walk_incomplete: false,
      head_matches: true,
    });

    await vi.advanceTimersByTimeAsync(SYMBOL_HOVER_DELAY_MS + 10);
    expect(mocks.getSymbolPreview).toHaveBeenCalledTimes(2);
    const last = get(ctrl);
    expect(last?.state).toBe("ready");
    if (last?.state === "ready") {
      expect(last.preview.symbol_name).toBe("beta");
      expect(last.preview.caller_count).toBe(3);
    }

    // Re-requesting the cached symbol resolves immediately without another IPC call.
    ctrl.hide();
    ctrl.show({
      repoPath: "/repo",
      symbolName: "beta",
      currentFilePath: "src/a.ts",
      targetRef: "abc123",
    });
    expect(mocks.getSymbolPreview).toHaveBeenCalledTimes(2);
    expect(get(ctrl)?.state).toBe("ready");
    ctrl.reset();
  });
});
