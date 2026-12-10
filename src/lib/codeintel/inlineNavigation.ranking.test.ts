import { beforeEach, describe, expect, it, vi } from "vitest";
import { loadFileSymbolIntelligence, resolveSymbolDefinition } from "./inlineNavigation";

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

const hit = (
  symbol_name: string,
  file_path: string,
  span_start_line: number,
  kind = "function",
) => ({
  symbol_name,
  file_path,
  kind,
  span_start_line,
  span_end_line: span_start_line + 5,
  source_span: "",
  score: 100,
});

beforeEach(() => {
  mocks.searchSymbols.mockReset();
  mocks.symbolsForFile.mockReset();
  mocks.getNeighbors.mockReset();
});

describe("Go-to-Definition ranking", () => {
  it("prefers an exact name over a qualified tail match, and the current file among equals", async () => {
    mocks.searchSymbols.mockResolvedValue({
      available: true,
      items: [
        hit("audit::runAudit", "src/audit.rs", 40),
        hit("RUNAUDIT", "src/shout.ts", 3),
        hit("runAudit", "src/other.ts", 10),
        hit("runAudit", "src/here.ts", 22),
        hit("runAuditLater", "src/later.ts", 5),
      ],
    });
    await expect(resolveSymbolDefinition("/repo", "runAudit", "src/here.ts")).resolves.toEqual({
      symbolName: "runAudit",
      filePath: "src/here.ts",
      line: 22,
      kind: "function",
    });
  });

  it("takes a qualified symbol whose last segment is the name when nothing matches exactly", async () => {
    mocks.searchSymbols.mockResolvedValue({
      available: true,
      items: [
        hit("PolicyEngine.evaluate", "src/policy.ts", 31, "method"),
        hit("Evaluate", "src/x.ts", 2),
      ],
    });
    await expect(resolveSymbolDefinition("/repo", "evaluate")).resolves.toEqual({
      symbolName: "PolicyEngine.evaluate",
      filePath: "src/policy.ts",
      line: 31,
      kind: "method",
    });
  });

  it("answers nothing when the search fails, and line 1 when the file refinement fails", async () => {
    mocks.searchSymbols.mockRejectedValueOnce(new Error("devmap down"));
    await expect(resolveSymbolDefinition("/repo", "runAudit")).resolves.toBeNull();

    mocks.searchSymbols.mockResolvedValue({
      available: true,
      items: [hit("runAudit", "src/audit.ts", 0)],
    });
    mocks.symbolsForFile.mockRejectedValue(new Error("index busy"));
    await expect(resolveSymbolDefinition("/repo", "runAudit")).resolves.toEqual({
      symbolName: "runAudit",
      filePath: "src/audit.ts",
      line: 1,
      kind: "function",
    });
  });
});

describe("file symbol outline", () => {
  it("orders symbols by start line and still answers when the neighbor query fails", async () => {
    mocks.symbolsForFile.mockResolvedValue({
      available: true,
      head_matches: false,
      items: [
        {
          symbol_name: "second",
          qualified_name: "",
          kind: "function",
          span_start_line: 40,
          span_end_line: 50,
        },
        {
          symbol_name: "first",
          qualified_name: "mod::first",
          kind: "function",
          span_start_line: 5,
          span_end_line: 9,
        },
      ],
    });
    mocks.getNeighbors.mockRejectedValue(new Error("timeout"));
    const intel = await loadFileSymbolIntelligence("/repo", "src/a.ts");
    expect(mocks.getNeighbors).toHaveBeenCalledWith("/repo", ["mod::first", "second"]);
    expect(intel.available).toBe(true);
    expect(intel.headMatches).toBe(false);
    expect(intel.entries.map((entry) => entry.symbol.symbol_name)).toEqual(["first", "second"]);
    expect(intel.entries.every((entry) => entry.callerCount === 0 && entry.calleeCount === 0)).toBe(
      true,
    );
    expect(intel.byStartLine.get(40)?.symbol.symbol_name).toBe("second");
  });
});
