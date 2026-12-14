import { afterEach, describe, expect, it, vi } from "vitest";

const clientMock = vi.hoisted(() => ({
  getCodeintelStatus: vi.fn(async () => ({ ok: true })),
  searchSymbols: vi.fn(async () => []),
  symbolsForFile: vi.fn(async () => []),
  getImpactAtRung: vi.fn(async () => ({})),
  getDeadSymbols: vi.fn(async () => []),
  getSuspects: vi.fn(async () => []),
  getNeighbors: vi.fn(async () => ({})),
  getImpactLayeredMany: vi.fn(async () => ({})),
  cancelCodeintelQuery: vi.fn(async () => true),
  buildDevmap: vi.fn(async () => ({})),
  refreshDevmap: vi.fn(async () => ({})),
  maybeRefreshDevmap: vi.fn(async () => ({})),
  getDevmapCliStatus: vi.fn(async () => ({})),
  getDevmapRepoMap: vi.fn(async () => ({})),
  getCodeGraphViz: vi.fn(async () => ({})),
  getMapPreviewViz: vi.fn(async () => ({})),
  previewDevmapEdits: vi.fn(async () => ({})),
  initializeDevcouncil: vi.fn(async () => ({})),
  getDevcouncilSuite: vi.fn(async () => ({})),
  previewDevmapIntegration: vi.fn(async () => ({})),
  surveyDevmapIntegration: vi.fn(async () => ({})),
  applyDevmapIntegration: vi.fn(async () => ({})),
  listWorkspaceRepos: vi.fn(async () => []),
  syncWorkspaceTabs: vi.fn(async () => ({})),
  searchWorkspaceSymbols: vi.fn(async () => []),
  getWorkspaceLinkCandidates: vi.fn(async () => []),
}));

vi.mock("./client", () => clientMock);

import * as facade from "./clientFacade";

describe("codeintel clientFacade", () => {
  afterEach(() => {
    vi.clearAllMocks();
    vi.unstubAllGlobals();
  });

  it("caches the dynamically loaded client module", async () => {
    const first = await facade.loadCodeintelClient();
    const second = await facade.loadCodeintelClient();
    expect(first).toBe(second);
  });

  it("mints cancel tokens using crypto.randomUUID and falls back when unavailable", () => {
    const uuidToken = facade.newCodeintelCancelToken();
    expect(uuidToken.length).toBeGreaterThan(0);

    vi.stubGlobal("crypto", undefined);
    const fallbackToken = facade.newCodeintelCancelToken();
    expect(fallbackToken).toMatch(/^ci-\d+-[a-z0-9]+$/);
  });

  it("delegates every async client method to ./client", async () => {
    const calls: Array<[keyof typeof clientMock, unknown[]]> = [
      ["getCodeintelStatus", ["/repo"]],
      ["searchSymbols", ["/repo", "foo"]],
      ["symbolsForFile", ["/repo", "a.ts"]],
      ["getImpactAtRung", ["/repo", "sym", 1]],
      ["getDeadSymbols", ["/repo"]],
      ["getSuspects", ["/repo", "a.ts"]],
      ["getNeighbors", ["/repo", "sym"]],
      ["getImpactLayeredMany", ["/repo", ["a.ts"]]],
      ["cancelCodeintelQuery", ["tok-1"]],
      ["buildDevmap", ["/repo"]],
      ["refreshDevmap", ["/repo"]],
      ["maybeRefreshDevmap", ["/repo"]],
      ["getDevmapCliStatus", []],
      ["getDevmapRepoMap", ["/repo"]],
      ["getCodeGraphViz", ["/repo"]],
      ["getMapPreviewViz", ["/repo"]],
      ["previewDevmapEdits", ["/repo", ["a.ts"]]],
      ["initializeDevcouncil", ["/repo"]],
      ["getDevcouncilSuite", ["/repo"]],
      ["previewDevmapIntegration", ["/repo"]],
      ["surveyDevmapIntegration", ["/repo"]],
      ["applyDevmapIntegration", ["/repo", []]],
      ["listWorkspaceRepos", []],
      ["syncWorkspaceTabs", [["/repo"]]],
      ["searchWorkspaceSymbols", ["foo"]],
      ["getWorkspaceLinkCandidates", ["/repo"]],
    ];

    for (const [name, args] of calls) {
      const fn = facade[name] as (...params: unknown[]) => Promise<unknown>;
      await fn(...args);
      expect(clientMock[name]).toHaveBeenCalledWith(...args);
    }
  });
});
